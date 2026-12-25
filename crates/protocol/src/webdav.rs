use std::{collections::HashMap, fmt, io, pin::pin, time::Duration};

use futures_util::{StreamExt, TryStreamExt};
use opennas_core::{Credentials, ErrorKind, RemotePath, ServerConfig};
use percent_encoding::percent_decode_str;
use reqwest::{
    Body, Client, Method, RequestBuilder, Response, StatusCode,
    header::{self, HeaderMap, HeaderName},
    redirect, retry,
};
use tokio::{
    io::AsyncBufRead,
    sync::watch,
    time::{sleep, timeout},
};
use tokio_util::io::StreamReader;
use url::Url;

use crate::{
    ByteStream, ListOutcome, MoveOutcome, OwnedRemoteObject, PutCondition, PutOutcome, RemoteEntry,
    Transport, TransportError,
    metadata::{Metadata, parse_etag, parse_length, parse_modified},
    multistatus::{self, Bounds},
    tls, validated_href,
};

const PROP_QUERY: &str = r#"<propfind xmlns="DAV:"><prop><resourcetype/><getcontentlength/><getetag/><getlastmodified/></prop></propfind>"#;

/// How long a request may make no progress, and how much of a listing is read.
#[derive(Debug, Clone, Copy)]
struct Limits {
    /// Without a byte moving in either direction.
    idle: Duration,
    /// From the last uploaded byte to the response. The NAS may still be writing to disk.
    response: Duration,
    listing: Bounds,
}

const LIMITS: Limits = Limits {
    idle: Duration::from_secs(60),
    response: Duration::from_secs(300),
    listing: multistatus::LISTING,
};

#[derive(Clone)]
pub struct WebDavTransport {
    client: Client,
    /// Has no read timeout, because reqwest would apply it to the whole upload.
    upload_client: Client,
    limits: Limits,
    base: Url,
    credentials: Credentials,
}

impl fmt::Debug for WebDavTransport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("WebDavTransport")
            .finish_non_exhaustive()
    }
}

impl WebDavTransport {
    pub fn new(config: ServerConfig, credentials: Credentials) -> Result<Self, TransportError> {
        Self::with_limits(config, credentials, LIMITS)
    }

    fn with_limits(
        mut config: ServerConfig,
        credentials: Credentials,
        limits: Limits,
    ) -> Result<Self, TransportError> {
        config.validate().map_err(|_| {
            TransportError::new(ErrorKind::InvalidInput, "Invalid WebDAV server URL")
        })?;
        let tls = tls::client_config(config.trust)?;
        let builder = || {
            Client::builder()
                .use_preconfigured_tls(tls.clone())
                .https_only(true)
                .no_proxy()
                .redirect(redirect::Policy::none())
                .retry(retry::never())
                .connect_timeout(Duration::from_secs(10))
        };
        let client = builder()
            .read_timeout(limits.idle)
            .build()
            .map_err(TransportError::request)?;
        let upload_client = builder().build().map_err(TransportError::request)?;

        Ok(Self {
            client,
            upload_client,
            limits,
            base: config.base_url,
            credentials,
        })
    }

    fn request(&self, method: Method, url: Url) -> RequestBuilder {
        self.authorize(self.client.request(method, url))
    }

    fn authorize(&self, request: RequestBuilder) -> RequestBuilder {
        request.basic_auth(
            &self.credentials.username,
            Some(self.credentials.password.expose()),
        )
    }

    /// Sends an upload for as long as its body keeps moving, then waits a
    /// bounded time for the answer.
    async fn send_upload(
        &self,
        request: RequestBuilder,
        body: ByteStream,
    ) -> Result<Response, TransportError> {
        // The sender lives in the body, so the channel closes when the client
        // has taken the last chunk or given up on the rest.
        let (moved, mut progress) = watch::channel(());
        let body = body.inspect(move |_| {
            moved.send_replace(());
        });
        let mut response = pin!(send(request.body(Body::wrap_stream(body))));
        loop {
            tokio::select! {
                biased;
                result = &mut response => return result,
                moved = progress.changed() => if moved.is_err() { break },
                () = sleep(self.limits.idle) => return Err(TransportError::upload_stalled()),
            }
        }
        timeout(self.limits.response, response)
            .await
            .unwrap_or_else(|_| Err(TransportError::upload_stalled()))
    }

    fn extension(&self, method: &[u8], url: Url) -> Result<RequestBuilder, TransportError> {
        let method = Method::from_bytes(method).map_err(|_| {
            TransportError::new(ErrorKind::InvalidInput, "Invalid WebDAV request method")
        })?;
        Ok(self.request(method, url))
    }

    fn entry_url(&self, entry: &RemoteEntry) -> Result<Url, TransportError> {
        let (path, url) = validated_href(&self.base, entry.raw_href())?;
        if path.as_ref() == Some(&entry.path) {
            Ok(url)
        } else {
            Err(TransportError::invalid_href())
        }
    }

    async fn propfind(&self, url: &Url, depth: &'static str) -> Result<Response, TransportError> {
        send(
            self.extension(b"PROPFIND", url.clone())?
                .header("Depth", depth)
                .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
                .body(PROP_QUERY),
        )
        .await
    }

    async fn stat_at(&self, url: Url) -> Result<Option<(String, Metadata)>, TransportError> {
        let response = self.propfind(&url, "0").await?;
        match response.status() {
            StatusCode::NOT_FOUND => return Ok(None),
            StatusCode::MULTI_STATUS => {}
            status => return Err(TransportError::status(status)),
        };

        let mut found = None;
        let body = metadata_body(response);
        let complete = multistatus::parse(body, multistatus::STAT, |response| {
            let Some(raw_href) = response.href else {
                return Ok(());
            };
            let Ok((_, href_url)) = validated_href(&self.base, &raw_href) else {
                return Ok(());
            };
            if same_path(href_url.path(), url.path()) {
                if found.is_some() {
                    return Err(TransportError::malformed());
                }
                found = Some((raw_href, response.metadata, response.status));
            }
            Ok(())
        })
        .await?;
        if !complete {
            return Err(multistatus::limit_error());
        }

        match found {
            Some((_, _, Some(StatusCode::NOT_FOUND))) => Ok(None),
            Some((_, _, Some(status))) if !status.is_success() => {
                Err(TransportError::status(status))
            }
            Some((href, metadata, _)) => Ok(Some((href, metadata))),
            None => Err(TransportError::malformed()),
        }
    }

    async fn list_at(&self, url: Url, limit: usize) -> Result<ListOutcome, TransportError> {
        let response = self.propfind(&url, "1").await?;
        if response.status() != StatusCode::MULTI_STATUS {
            return Err(TransportError::status(response.status()));
        }
        let body = metadata_body(response);
        let outcome = parse_listing(&self.base, &url, limit, self.limits.listing, body).await?;
        if outcome.skipped_invalid != 0 {
            tracing::warn!(
                skipped_invalid = outcome.skipped_invalid,
                "Skipped invalid WebDAV listing entries"
            );
        }
        Ok(outcome)
    }

    async fn get_at(
        &self,
        path: RemotePath,
        raw_href: String,
        url: Url,
    ) -> Result<(RemoteEntry, ByteStream), TransportError> {
        let response = send(self.request(Method::GET, url)).await?;
        if response.status() != StatusCode::OK {
            return Err(TransportError::status(response.status()));
        }
        let headers = response.headers();
        let metadata = Metadata {
            is_dir: Some(false),
            len: header_text(headers, header::CONTENT_LENGTH).and_then(parse_length),
            etag: header_text(headers, header::ETAG).and_then(parse_etag),
            modified: header_text(headers, header::LAST_MODIFIED).and_then(parse_modified),
        };
        let body = response.bytes_stream().map_err(TransportError::request);
        Ok((metadata.into_entry(path, raw_href), Box::pin(body)))
    }

    async fn ensure_dir(&self, url: Url) -> Result<(), TransportError> {
        let response = send(self.extension(b"MKCOL", url.clone())?).await?;
        match response.status() {
            StatusCode::CREATED => Ok(()),
            status @ (StatusCode::METHOD_NOT_ALLOWED | StatusCode::FORBIDDEN) => {
                // Apache can return 403 (EEXIST) when two MKCOLs race.
                // A failed probe on a forbidden write preserves that error.
                match self.stat_at(url).await {
                    Ok(Some((_, metadata))) if metadata.is_dir == Some(true) => Ok(()),
                    Err(error) if status == StatusCode::METHOD_NOT_ALLOWED => Err(error),
                    _ => Err(TransportError::status(status)),
                }
            }
            status => Err(TransportError::status(status)),
        }
    }

    async fn move_at(
        &self,
        from: Url,
        to: &RemotePath,
        etag: Option<&str>,
    ) -> Result<MoveOutcome, TransportError> {
        let mut request = self
            .extension(b"MOVE", from)?
            .header("Destination", to.to_url(&self.base).as_str())
            .header("Overwrite", "F");
        if let Some(etag) = etag {
            request = request.header(header::IF_MATCH, etag);
        }
        let response = send(request).await?;
        match response.status() {
            StatusCode::CREATED | StatusCode::NO_CONTENT => Ok(MoveOutcome::Moved),
            StatusCode::PRECONDITION_FAILED => Ok(MoveOutcome::DestinationExists),
            status => Err(TransportError::status(status)),
        }
    }
}

impl Transport for WebDavTransport {
    fn base_url(&self) -> &Url {
        &self.base
    }

    async fn stat(&self, path: &RemotePath) -> Result<Option<RemoteEntry>, TransportError> {
        Ok(self
            .stat_at(path.to_url(&self.base))
            .await?
            .map(|(href, metadata)| metadata.into_entry(path.clone(), href)))
    }

    async fn stat_entry(&self, entry: &RemoteEntry) -> Result<Option<RemoteEntry>, TransportError> {
        Ok(self
            .stat_at(self.entry_url(entry)?)
            .await?
            .map(|(href, metadata)| metadata.into_entry(entry.path.clone(), href)))
    }

    async fn list(&self, dir: &RemotePath, limit: usize) -> Result<ListOutcome, TransportError> {
        self.list_at(collection_url(dir.to_url(&self.base)), limit)
            .await
    }

    async fn list_base(&self, limit: usize) -> Result<ListOutcome, TransportError> {
        self.list_at(self.base.clone(), limit).await
    }

    async fn list_entry(
        &self,
        entry: &RemoteEntry,
        limit: usize,
    ) -> Result<ListOutcome, TransportError> {
        self.list_at(self.entry_url(entry)?, limit).await
    }

    async fn ensure_dir_all(&self, dir: &RemotePath) -> Result<(), TransportError> {
        let mut dirs = vec![dir.clone()];
        let mut parent = dir.parent();
        while let Some(path) = parent {
            parent = path.parent();
            dirs.push(path);
        }
        for dir in dirs.iter().rev() {
            self.ensure_dir(collection_url(dir.to_url(&self.base)))
                .await?;
        }
        Ok(())
    }

    async fn put_stream(
        &self,
        path: &RemotePath,
        body: ByteStream,
        len: u64,
        PutCondition::IfNoneMatch: PutCondition,
    ) -> Result<PutOutcome, TransportError> {
        let request = self
            .authorize(
                self.upload_client
                    .request(Method::PUT, path.to_url(&self.base)),
            )
            .header(header::CONTENT_LENGTH, len)
            .header(header::IF_NONE_MATCH, "*");
        let response = self.send_upload(request, body).await?;
        match response.status() {
            StatusCode::OK | StatusCode::CREATED | StatusCode::NO_CONTENT => Ok(PutOutcome {
                etag: header_text(response.headers(), header::ETAG).and_then(parse_etag),
            }),
            status => Err(TransportError::status(status)),
        }
    }

    async fn get_stream(
        &self,
        path: &RemotePath,
    ) -> Result<(RemoteEntry, ByteStream), TransportError> {
        let url = path.to_url(&self.base);
        let raw_href = url.path().to_owned();
        self.get_at(path.clone(), raw_href, url).await
    }

    async fn get_entry_stream(
        &self,
        entry: &RemoteEntry,
    ) -> Result<(RemoteEntry, ByteStream), TransportError> {
        self.get_at(
            entry.path.clone(),
            entry.raw_href().to_owned(),
            self.entry_url(entry)?,
        )
        .await
    }

    async fn move_no_overwrite(
        &self,
        from: &RemotePath,
        to: &RemotePath,
    ) -> Result<MoveOutcome, TransportError> {
        self.move_at(from.to_url(&self.base), to, None).await
    }

    async fn quarantine_owned(
        &self,
        object: OwnedRemoteObject,
        entry: &RemoteEntry,
        final_etag: &str,
        to: &RemotePath,
    ) -> Result<MoveOutcome, TransportError> {
        let dest = to.segments();
        if entry.is_dir
            || object.path() != &entry.path
            || dest.len() != 3
            || dest[0].as_str() != ".opennas"
            || dest[1].as_str() != "quarantine"
        {
            return Err(TransportError::new(
                ErrorKind::InvalidInput,
                "Invalid quarantine move",
            ));
        }
        let etag = parse_etag(final_etag)
            .filter(|etag| !etag.starts_with("W/"))
            .ok_or_else(|| {
                TransportError::new(
                    ErrorKind::InvalidInput,
                    "Quarantine requires a strong write validator",
                )
            })?;
        self.move_at(self.entry_url(entry)?, to, Some(&etag)).await
    }

    async fn delete_owned(&self, object: OwnedRemoteObject) -> Result<(), TransportError> {
        if !object.is_transfer_temp() {
            return Err(TransportError::new(
                ErrorKind::InvalidInput,
                "Only this transfer's temporary file can be deleted",
            ));
        }

        let url = object.path().to_url(&self.base);
        let Some((_, metadata)) = self.stat_at(url.clone()).await? else {
            return Ok(());
        };
        if metadata.is_dir != Some(false) {
            return Err(TransportError::new(
                ErrorKind::InvalidInput,
                "WebDAV temporary object is not a file",
            ));
        }

        let mut request = self.request(Method::DELETE, url);
        if let Some(etag) = object.temp_etag().or_else(|| {
            metadata
                .etag
                .as_deref()
                .filter(|etag| !etag.starts_with("W/"))
        }) {
            request = request.header(header::IF_MATCH, etag);
        }
        let response = send(request).await?;
        match response.status() {
            StatusCode::OK | StatusCode::NO_CONTENT | StatusCode::NOT_FOUND => Ok(()),
            status => Err(TransportError::status(status)),
        }
    }
}

async fn send(request: RequestBuilder) -> Result<Response, TransportError> {
    request.send().await.map_err(TransportError::request)
}

fn collection_url(mut url: Url) -> Url {
    let path = format!("{}/", url.path());
    url.set_path(&path);
    url
}

fn header_text(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

fn metadata_body(response: Response) -> impl AsyncBufRead + Unpin + Send {
    StreamReader::new(Box::pin(
        response
            .bytes_stream()
            .map_err(|error| io::Error::other(TransportError::request(error))),
    ))
}

fn same_path(first: &str, second: &str) -> bool {
    percent_decode_str(first.trim_end_matches('/'))
        .eq(percent_decode_str(second.trim_end_matches('/')))
}

async fn parse_listing(
    base: &Url,
    dir: &Url,
    limit: usize,
    bounds: Bounds,
    body: impl AsyncBufRead + Unpin,
) -> Result<ListOutcome, TransportError> {
    let mut outcome = ListOutcome::default();
    let mut first_by_href = HashMap::new();
    let complete = multistatus::parse(body, bounds, |response| {
        let Some(raw_href) = response.href else {
            outcome.skipped_invalid += 1;
            return Ok(());
        };
        let Ok((path, url)) = validated_href(base, &raw_href) else {
            outcome.skipped_invalid += 1;
            return Ok(());
        };

        if same_path(url.path(), dir.path()) {
            if let Some(status) = response.status.filter(|status| !status.is_success()) {
                return Err(TransportError::status(status));
            }
            return Ok(());
        }

        let Some((parent, _)) = url.path().trim_end_matches('/').rsplit_once('/') else {
            return Err(TransportError::malformed());
        };
        if !same_path(parent, dir.path()) {
            outcome.skipped_invalid += 1;
        } else if let Some(path) = path
            && response.status.is_none_or(|status| status.is_success())
        {
            let entry = response.metadata.into_entry(path, raw_href);
            match first_by_href.entry(entry.raw_href().to_owned()) {
                std::collections::hash_map::Entry::Occupied(first) => {
                    outcome.duplicates += usize::from(outcome.entries[*first.get()] != entry);
                }
                std::collections::hash_map::Entry::Vacant(first) => {
                    first.insert(outcome.entries.len());
                    outcome.entries.push(entry);
                }
            }
        }
        Ok(())
    })
    .await?;
    // The XML parser bounds the total response count. Apply the caller's limit
    // after deduplication so repeated hrefs cannot displace distinct entries.
    let over_limit = outcome.entries.len() > limit;
    outcome.truncated = !complete || over_limit;
    if over_limit {
        // Without its subfolders, everything below them would be out of reach.
        outcome.entries.sort_by_key(|entry| !entry.is_dir);
        outcome.entries.truncate(limit);
    }
    Ok(outcome)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod upload_tests;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod listing_tests;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod test_server;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use futures_util::FutureExt;

    use super::*;

    fn parse_listing(
        base: &Url,
        dir: &Url,
        limit: usize,
        body: &[u8],
    ) -> Result<ListOutcome, TransportError> {
        super::parse_listing(base, dir, limit, multistatus::LISTING, body)
            .now_or_never()
            .unwrap()
    }

    #[test]
    fn f8_listing_indicates_that_valid_children_exceed_the_limit() {
        let body = br#"<multistatus xmlns="DAV:">
          <response><href>/dav/first</href></response>
          <response><href>/dav/second</href></response>
        </multistatus>"#;
        let base = Url::parse("https://nas.test/dav/").unwrap();
        assert!(parse_listing(&base, &base, 1, body).unwrap().truncated);
        assert!(!parse_listing(&base, &base, 2, body).unwrap().truncated);
    }

    #[test]
    fn duplicate_hrefs_keep_first_metadata_and_leave_room_for_distinct_entries() {
        let body = br#"<multistatus xmlns="DAV:">
          <response><href>/dav/first</href><propstat><prop><getcontentlength>12</getcontentlength></prop><status>HTTP/1.1 200 OK</status></propstat></response>
          <response><href>/dav/first</href><propstat><prop><getcontentlength>12</getcontentlength></prop><status>HTTP/1.1 200 OK</status></propstat></response>
          <response><href>/dav/first</href><propstat><prop><getcontentlength>34</getcontentlength></prop><status>HTTP/1.1 200 OK</status></propstat></response>
          <response><href>/dav/second</href></response>
          <response><href>/dav/second</href><propstat><prop><resourcetype><collection/></resourcetype></prop><status>HTTP/1.1 200 OK</status></propstat></response>
        </multistatus>"#;
        let base = Url::parse("https://nas.test/dav/").unwrap();
        let listed = parse_listing(&base, &base, 2, body).unwrap();
        assert_eq!(listed.entries.len(), 2);
        assert_eq!(listed.entries[0].len, Some(12));
        assert_eq!(listed.entries[1].raw_href(), "/dav/second");
        assert!(!listed.entries[1].is_dir);
        assert_eq!(listed.duplicates, 2);
        assert!(!listed.truncated);
        let limited = parse_listing(&base, &base, 1, body).unwrap();
        assert_eq!(limited.duplicates, 2);
        assert!(limited.truncated);
    }

    #[test]
    fn listing_keeps_exact_hrefs_and_counts_invalid_entries_even_after_limit() {
        let body = br#"<multistatus xmlns="DAV:">
          <response><href>/dav/test/dir/</href></response>
          <response><href>https://nas.test/dav/test/dir/Cafe%CC%81.txt</href></response>
          <response><href>/dav/test/dir/Caf%C3%A9.txt</href></response>
          <response><href>/dav/test/dir/trailing.</href></response>
          <response><href>/dav/test/dir/%2e%2e/foreign</href></response>
          <response><href>/dav/test/dir/slash%2fencoded</href></response>
          <response><href>/dav/test2/foreign</href></response>
          <response><href>https://other.test/dav/test/dir/foreign</href></response>
          <response><href>/dav/test/dir/child/grandchild</href></response>
          <response><href>/dav/test/sibling/foreign</href></response>
          <response/>
        </multistatus>"#;
        let base = Url::parse("https://nas.test/dav/test/").unwrap();
        let dir = base.join("dir/").unwrap();
        let listed = parse_listing(&base, &dir, 1, body).unwrap();
        assert_eq!(listed.skipped_invalid, 8);
        assert_eq!(listed.entries.len(), 1);
        let entry = &listed.entries[0];
        assert_eq!(entry.path.to_string(), "dir/Café.txt");
        assert_eq!(
            entry.raw_href(),
            "https://nas.test/dav/test/dir/Cafe%CC%81.txt"
        );
        let (_, exact_url) = validated_href(&base, entry.raw_href()).unwrap();
        assert!(!same_path(
            exact_url.path(),
            entry.path.to_url(&base).path()
        ));

        let listed = parse_listing(&base, &dir, 2, body).unwrap();
        assert_eq!(listed.entries.len(), 2);
        assert_eq!(listed.entries[0].path, listed.entries[1].path);
        assert_ne!(listed.entries[0].raw_href(), listed.entries[1].raw_href());
    }

    #[test]
    fn validates_immediate_children_when_browsing_a_foreign_directory() {
        let body = br#"<multistatus xmlns="DAV:">
          <response><href>/Cafe%CC%81/</href></response>
          <response><href>/%43afe%cc%81/child</href></response>
          <response><href>/Caf%C3%A9/foreign</href></response>
        </multistatus>"#;
        let base = Url::parse("https://nas.test/").unwrap();
        let dir = base.join("Cafe%CC%81/").unwrap();
        let outcome = parse_listing(&base, &dir, 10, body).unwrap();
        assert_eq!(outcome.skipped_invalid, 1);
        assert_eq!(outcome.entries.len(), 1);
        assert_eq!(outcome.entries[0].path.to_string(), "Café/child");
    }
}

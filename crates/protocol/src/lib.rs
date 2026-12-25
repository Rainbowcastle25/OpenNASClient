//! WebDAV and companion pairing over HTTPS. Backup policy and durable
//! ownership records live in the engine.

#![forbid(unsafe_code)]

mod error;
mod metadata;
mod multistatus;
pub mod pair;
mod tls;
mod webdav;

use std::{future::Future, pin::Pin};

use bytes::Bytes;
use futures_util::Stream;
use opennas_core::RemotePath;
use url::Url;
use uuid::Uuid;

pub use error::{CertificateChange, SanitizedString, TransportError};
pub use metadata::{RemoteEntry, parse_etag};
pub use webdav::WebDavTransport;

#[cfg(feature = "test-util")]
pub mod test_util {
    /// Apply the protocol's production TLS verifier to fixture-only HTTPS requests.
    pub fn tls_config(
        trust: opennas_core::TrustConfig,
    ) -> Result<rustls::ClientConfig, super::TransportError> {
        super::tls::client_config(trust)
    }
}

/// The most entries to ask a listing for. Of a folder with more, files are left out
/// before subfolders, and the listing says it is incomplete.
pub const MAX_LISTED_ENTRIES: usize = 50_000;

/// An upload source or download body, polled a chunk at a time.
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, TransportError>> + Send>>;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListOutcome {
    pub entries: Vec<RemoteEntry>,
    pub skipped_invalid: usize,
    /// Repeated exact hrefs whose metadata differs from the first entry.
    pub duplicates: usize,
    /// Some children are missing, because of the caller's limit or the size of the response.
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutCondition {
    /// Create a new object. This condition also applies to fresh temporary objects.
    IfNoneMatch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PutOutcome {
    pub etag: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveOutcome {
    Moved,
    DestinationExists,
}

/// Proof from the engine that this transfer owns the given object.
#[derive(Debug, PartialEq, Eq)]
pub struct OwnedRemoteObject {
    path: RemotePath,
    device_id: Option<Uuid>,
    transfer_id: Uuid,
    temp_etag: Option<String>,
}

impl OwnedRemoteObject {
    #[allow(clippy::expect_used)]
    pub fn temp(device_id: Uuid, transfer_id: Uuid) -> Self {
        // The fixed prefix and hyphenated UUID contain only valid path characters.
        let path = RemotePath::parse(&format!(".opennas/tmp/{device_id}/{transfer_id}.part"))
            .expect("the canonical transfer temp path is valid");
        Self {
            path,
            device_id: Some(device_id),
            transfer_id,
            temp_etag: None,
        }
    }

    pub fn from_owned_record(path: RemotePath, transfer_id: Uuid, owned: bool) -> Option<Self> {
        owned.then_some(Self {
            path,
            device_id: None,
            transfer_id,
            temp_etag: None,
        })
    }

    pub fn with_temp_etag(mut self, etag: Option<&str>) -> Self {
        self.temp_etag = etag
            .and_then(parse_etag)
            .filter(|tag| !tag.starts_with("W/"));
        self
    }

    pub fn temp_etag(&self) -> Option<&str> {
        self.temp_etag.as_deref()
    }

    pub fn path(&self) -> &RemotePath {
        &self.path
    }

    fn is_transfer_temp(&self) -> bool {
        self.device_id
            .is_some_and(|device_id| self.path == Self::temp(device_id, self.transfer_id).path)
    }
}

/// The asynchronous transport seam. Futures can run on the engine's Tokio worker pool.
pub trait Transport: Send + Sync {
    /// The validated HTTPS base used for credential-free external plans.
    fn base_url(&self) -> &Url;

    fn stat(
        &self,
        path: &RemotePath,
    ) -> impl Future<Output = Result<Option<RemoteEntry>, TransportError>> + Send;

    /// Re-stat a listed object using its server href, including its original Unicode spelling.
    fn stat_entry(
        &self,
        entry: &RemoteEntry,
    ) -> impl Future<Output = Result<Option<RemoteEntry>, TransportError>> + Send;

    /// Return up to `limit` immediate children and count invalid hrefs in the response.
    /// If there are more, `truncated` is set and folders are kept before files. That
    /// can't include folders after the point where a size bound ended the response.
    fn list(
        &self,
        dir: &RemotePath,
        limit: usize,
    ) -> impl Future<Output = Result<ListOutcome, TransportError>> + Send;

    /// List the configured base collection, which has no relative RemotePath.
    fn list_base(
        &self,
        limit: usize,
    ) -> impl Future<Output = Result<ListOutcome, TransportError>> + Send;

    /// Browse a listed collection using its original server href.
    fn list_entry(
        &self,
        entry: &RemoteEntry,
        limit: usize,
    ) -> impl Future<Output = Result<ListOutcome, TransportError>> + Send;

    fn ensure_dir_all(
        &self,
        dir: &RemotePath,
    ) -> impl Future<Output = Result<(), TransportError>> + Send;

    /// Create a file from a stream that yields exactly `len` bytes.
    fn put_stream(
        &self,
        path: &RemotePath,
        body: ByteStream,
        len: u64,
        condition: PutCondition,
    ) -> impl Future<Output = Result<PutOutcome, TransportError>> + Send;

    fn get_stream(
        &self,
        path: &RemotePath,
    ) -> impl Future<Output = Result<(RemoteEntry, ByteStream), TransportError>> + Send;

    /// Retrieve a listed object using its original server href.
    fn get_entry_stream(
        &self,
        entry: &RemoteEntry,
    ) -> impl Future<Output = Result<(RemoteEntry, ByteStream), TransportError>> + Send;

    fn move_no_overwrite(
        &self,
        from: &RemotePath,
        to: &RemotePath,
    ) -> impl Future<Output = Result<MoveOutcome, TransportError>> + Send;

    /// Moves a final object with durable ownership proof by its exact href.
    /// The source precondition is the strong ETag captured after the final write.
    fn quarantine_owned(
        &self,
        object: OwnedRemoteObject,
        entry: &RemoteEntry,
        final_etag: &str,
        to: &RemotePath,
    ) -> impl Future<Output = Result<MoveOutcome, TransportError>> + Send;

    /// Delete the transfer's temporary file. An absent file is already cleaned up.
    fn delete_owned(
        &self,
        object: OwnedRemoteObject,
    ) -> impl Future<Output = Result<(), TransportError>> + Send;
}

fn validated_href(base: &Url, href: &str) -> Result<(Option<RemotePath>, Url), TransportError> {
    // Validate the original spelling before the URL parser can normalize dot segments.
    let path = RemotePath::from_href(base, href).map_err(|_| TransportError::invalid_href())?;
    let url = base
        .join(href)
        .map_err(|_| TransportError::invalid_href())?;
    if url.origin() != base.origin()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || RemotePath::from_href(base, url.as_str()).ok().as_ref() != Some(&path)
    {
        return Err(TransportError::invalid_href());
    }
    Ok((path, url))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_uuid_temp_path_is_eligible_for_delete() {
        let id = Uuid::from_u128(1);
        let temp = OwnedRemoteObject::temp(Uuid::nil(), id);
        assert_eq!(
            temp.path().to_string(),
            ".opennas/tmp/00000000-0000-0000-0000-000000000000/00000000-0000-0000-0000-000000000001.part"
        );
        assert!(temp.is_transfer_temp());
        assert!(OwnedRemoteObject::from_owned_record(temp.path().clone(), id, false).is_none());
        for (path, record_id) in [
            (temp.path().clone(), Uuid::from_u128(2)),
            (RemotePath::parse(".opennas/tmp").unwrap(), id),
            (RemotePath::parse(".opennas/tmp/foreign.part").unwrap(), id),
            (RemotePath::parse("Photos/image.jpg").unwrap(), id),
        ] {
            let record = OwnedRemoteObject::from_owned_record(path, record_id, true).unwrap();
            assert!(!record.is_transfer_temp());
        }
    }
}

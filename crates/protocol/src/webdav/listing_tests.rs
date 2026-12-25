//! What a listing returns when the folder is bigger than a limit.

use bytes::Bytes;

use super::{
    test_server::{Server, respond},
    *,
};

/// A listing the way Apache writes it: files, then one folder at the very end.
fn listing(files: usize) -> String {
    let mut body = String::from(
        r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:"><D:response><D:href>/dav/</D:href></D:response>"#,
    );
    for index in 0..files {
        body.push_str(&format!(
            r#"<D:response xmlns:lp1="DAV:"><D:href>/dav/IMG_{index}.JPG</D:href><D:propstat><D:prop><lp1:resourcetype/><lp1:getcontentlength>{index}</lp1:getcontentlength></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>"#
        ));
    }
    body.push_str(
        r#"<D:response xmlns:lp1="DAV:"><D:href>/dav/Album/</D:href><D:propstat><D:prop><lp1:resourcetype><D:collection/></lp1:resourcetype></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#,
    );
    body
}

async fn serve(limits: Limits, body: impl Into<Bytes>) -> Server {
    let body = body.into();
    Server::start(limits, move |_| {
        let body = body.clone();
        async move { Ok(respond(207, body)) }
    })
    .await
}

#[tokio::test]
async fn a_folder_with_over_ten_thousand_files_is_listed_in_full() {
    let server = serve(LIMITS, listing(12_000)).await;
    let listed = server
        .transport
        .list_base(crate::MAX_LISTED_ENTRIES)
        .await
        .unwrap();
    assert_eq!(listed.entries.len(), 12_001);
    assert!(!listed.truncated);
}

#[tokio::test]
async fn a_callers_limit_keeps_folders_and_says_the_list_is_incomplete() {
    let server = serve(LIMITS, listing(30)).await;
    let listed = server.transport.list_base(5).await.unwrap();
    assert_eq!(listed.entries.len(), 5);
    assert!(listed.truncated);
    assert_eq!(listed.entries[0].path.to_string(), "Album");
}

#[tokio::test]
async fn a_listing_over_a_bound_returns_what_was_read() {
    let body = listing(200);
    let half = body.len() as u64 / 2;
    let bounds = |bytes, responses| Limits {
        listing: Bounds { bytes, responses },
        ..LIMITS
    };
    for (limits, expected) in [(bounds(half, 1000), 90..110), (bounds(1 << 20, 51), 50..51)] {
        let server = serve(limits, body.clone()).await;
        let listed = server.transport.list_base(1000).await.unwrap();
        assert!(expected.contains(&listed.entries.len()), "{expected:?}");
        assert!(listed.truncated);
        assert_eq!(listed.entries[0].path.to_string(), "IMG_0.JPG");
    }
}

#[tokio::test]
async fn a_folder_after_the_bound_is_missing_and_the_list_says_it_is_incomplete() {
    let body = listing(200);
    let limits = Limits {
        listing: Bounds {
            bytes: body.len() as u64 / 2,
            responses: 1000,
        },
        ..LIMITS
    };
    let server = serve(limits, body).await;
    let listed = server.transport.list_base(1000).await.unwrap();
    assert!(listed.truncated);
    assert!(listed.entries.iter().all(|entry| !entry.is_dir));
}

#[tokio::test]
async fn a_lookup_refuses_an_answer_over_a_bound_even_if_it_starts_with_the_object() {
    let object = r#"<D:response><D:href>/dav/photo.jpg</D:href></D:response>"#;
    let answer =
        |rest: String| format!(r#"<D:multistatus xmlns:D="DAV:">{object}{rest}</D:multistatus>"#);
    let path = RemotePath::parse("photo.jpg").unwrap();
    let fits = answer("<D:response/>".repeat(multistatus::STAT.responses - 1));
    let server = serve(LIMITS, fits).await;
    assert!(server.transport.stat(&path).await.unwrap().is_some());

    for rest in [
        "<D:response/>".repeat(multistatus::STAT.responses),
        " ".repeat(multistatus::STAT.bytes as usize),
    ] {
        let server = serve(LIMITS, answer(rest)).await;
        let error = server.transport.stat(&path).await.unwrap_err();
        assert_eq!(error, multistatus::limit_error());
        assert_eq!((error.kind, error.status), (ErrorKind::Permanent, None));
    }
}

#[tokio::test]
async fn a_connection_lost_during_a_listing_is_an_error_not_a_short_list() {
    use futures_util::stream;
    let body = listing(50);
    let half = Bytes::from(body[..body.len() / 2].to_owned());
    let lost = io::Error::other(TransportError::upload_stalled());
    let body = StreamReader::new(stream::iter([Ok(half), Err(lost)]));
    let base = Url::parse("https://nas.test/dav/").unwrap();
    let error = parse_listing(&base, &base, 1000, multistatus::LISTING, body)
        .await
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Transient);

    let body = listing(50);
    let ended = parse_listing(
        &base,
        &base,
        1000,
        multistatus::LISTING,
        &body.as_bytes()[..body.len() / 2],
    );
    assert_eq!(ended.await.unwrap_err().kind, ErrorKind::Permanent);
}

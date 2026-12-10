#![allow(clippy::unwrap_used)]

use std::{env, fs, process, time::Duration};

use reqwest::{
    Certificate, Client, Method, RequestBuilder, Response, StatusCode, Url, header, redirect,
};

const PAYLOAD: &[u8] = b"OpenNAS WebDAV smoke test\n";
const OTHER_PAYLOAD: &[u8] = b"Different synthetic bytes\n";

struct Endpoint {
    url: Url,
    user: String,
    password: String,
}

impl Endpoint {
    fn test() -> Self {
        Self::from_env(
            "OPENNAS_TEST_WEBDAV_URL",
            "OPENNAS_TEST_WEBDAV_USER",
            "OPENNAS_TEST_WEBDAV_PASSWORD",
            "https://127.0.0.1:8443/dav/test/",
        )
    }

    fn other() -> Self {
        Self::from_env(
            "OPENNAS_TEST_WEBDAV_OTHER_URL",
            "OPENNAS_TEST_WEBDAV_OTHER_USER",
            "OPENNAS_TEST_WEBDAV_OTHER_PASSWORD",
            "https://127.0.0.1:8443/dav/other/",
        )
    }

    fn from_env(url_var: &str, user_var: &str, password_var: &str, fixture_url: &str) -> Self {
        assert!(
            required_env(url_var) == fixture_url,
            "{url_var} must point to the loopback fixture at {fixture_url}"
        );
        Self {
            url: Url::parse(fixture_url).unwrap(),
            user: required_env(user_var),
            password: required_env(password_var),
        }
    }

    fn authenticate(&self, request: RequestBuilder) -> RequestBuilder {
        request.basic_auth(&self.user, Some(&self.password))
    }

    fn object_url(&self, name: &str) -> Url {
        self.url
            .join(&format!("smoke-{}-{name}.txt", process::id()))
            .unwrap()
    }
}

fn required_env(name: &str) -> String {
    env::var(name).unwrap_or_else(|_| {
        panic!("{name} is missing or invalid. Run scripts/webdav-test-env.sh test")
    })
}

fn client(trust_fixture: bool) -> Client {
    let builder = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .tls_built_in_root_certs(false);
    if trust_fixture {
        let ca = fs::read(required_env("OPENNAS_TEST_CA")).unwrap();
        builder
            .add_root_certificate(Certificate::from_pem(&ca).unwrap())
            .build()
            .unwrap()
    } else {
        builder.build().unwrap()
    }
}

fn propfind(client: &Client, url: &Url) -> RequestBuilder {
    client
        .request(Method::from_bytes(b"PROPFIND").unwrap(), url.clone())
        .header("Depth", "0")
}

async fn bounded_body(mut response: Response, max_bytes: usize) -> Vec<u8> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.unwrap() {
        assert!(chunk.len() <= max_bytes - body.len(), "response too large");
        body.extend_from_slice(&chunk);
    }
    body
}

async fn create_object(client: &Client, endpoint: &Endpoint, url: &Url, bytes: &'static [u8]) {
    let response = endpoint
        .authenticate(client.put(url.clone()))
        .header(header::IF_NONE_MATCH, "*")
        .body(bytes)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
}

async fn assert_object_bytes(client: &Client, endpoint: &Endpoint, url: &Url, expected: &[u8]) {
    let response = endpoint
        .authenticate(client.get(url.clone()))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(bounded_body(response, expected.len()).await, expected);
}

async fn delete_object(client: &Client, endpoint: &Endpoint, url: Url) {
    let response = endpoint
        .authenticate(client.delete(url))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn propfind_returns_multistatus() {
    let endpoint = Endpoint::test();
    let response = endpoint
        .authenticate(propfind(&client(true), &endpoint.url))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::MULTI_STATUS);
    let xml = String::from_utf8(bounded_body(response, 16 * 1024).await).unwrap();
    assert!(xml.contains("multistatus"));
}

#[tokio::test]
async fn rejects_anonymous_requests() {
    let endpoint = Endpoint::test();
    let response = propfind(&client(true), &endpoint.url).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn rejects_wrong_password() {
    let endpoint = Endpoint::test();
    let response = propfind(&client(true), &endpoint.url)
        .basic_auth(&endpoint.user, Some("wrong-fixture-password"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn users_have_separate_dav_roots() {
    let test = Endpoint::test();
    let other = Endpoint::other();
    let client = client(true);

    let allowed = other
        .authenticate(propfind(&client, &other.url))
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::MULTI_STATUS);

    let denied = test
        .authenticate(propfind(&client, &other.url))
        .send()
        .await
        .unwrap();
    assert!(matches!(
        denied.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ));
}

#[tokio::test]
async fn rejects_untrusted_tls_certificate() {
    let endpoint = Endpoint::test();
    let error = propfind(&client(false), &endpoint.url)
        .send()
        .await
        .unwrap_err();
    assert!(error.is_connect(), "{error:?}");
    assert_eq!(error.status(), None);
}

#[tokio::test]
async fn puts_gets_and_deletes_a_file() {
    let endpoint = Endpoint::test();
    let client = client(true);
    let url = endpoint.object_url("round-trip");

    create_object(&client, &endpoint, &url, PAYLOAD).await;
    assert_object_bytes(&client, &endpoint, &url, PAYLOAD).await;
    delete_object(&client, &endpoint, url).await;
}

#[tokio::test]
async fn move_overwrite_f_rejects_existing_destination() {
    let endpoint = Endpoint::test();
    let client = client(true);
    let source = endpoint.object_url("move-source");
    let destination = endpoint.object_url("move-destination");
    create_object(&client, &endpoint, &source, OTHER_PAYLOAD).await;
    create_object(&client, &endpoint, &destination, PAYLOAD).await;

    let response = endpoint
        .authenticate(client.request(Method::from_bytes(b"MOVE").unwrap(), source.clone()))
        .header("Destination", destination.as_str())
        .header("Overwrite", "F")
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
    assert_object_bytes(&client, &endpoint, &source, OTHER_PAYLOAD).await;
    assert_object_bytes(&client, &endpoint, &destination, PAYLOAD).await;
    delete_object(&client, &endpoint, source).await;
    delete_object(&client, &endpoint, destination).await;
}

#[tokio::test]
async fn put_if_none_match_rejects_existing_file() {
    let endpoint = Endpoint::test();
    let client = client(true);
    let url = endpoint.object_url("conditional-put");
    create_object(&client, &endpoint, &url, PAYLOAD).await;

    let response = endpoint
        .authenticate(client.put(url.clone()))
        .header(header::IF_NONE_MATCH, "*")
        .body(OTHER_PAYLOAD)
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
    assert_object_bytes(&client, &endpoint, &url, PAYLOAD).await;
    delete_object(&client, &endpoint, url).await;
}

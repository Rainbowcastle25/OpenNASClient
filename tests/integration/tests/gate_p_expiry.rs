#![allow(clippy::unwrap_used)]

use opennas_integration_tests::companion::{Admin, claim_request};
use opennas_protocol::pair::{self, PairError};
use reqwest::StatusCode;

#[tokio::test]
async fn an_expired_unclaimed_token_is_rejected() {
    let admin = Admin::connected().await;
    let (link, seconds) = admin.issue_link().await;
    assert_eq!(seconds, 0);
    pair::fetch_info(&link).await.unwrap();
    let request = claim_request(&link, "Gate P expired token", 1);
    assert_eq!(
        pair::claim(&link, &request).await.unwrap_err(),
        PairError::LinkRejected
    );
    let response = admin
        .without_session()
        .post(admin.url("/pair/v1/claim"))
        .json(&request)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

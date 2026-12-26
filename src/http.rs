//! Common transport policy for credential-bearing vendor requests.
use crate::{AppError, Result};
use reqwest::{Client, Response, StatusCode, redirect};

pub const USER_AGENT: &str = concat!("ai-usagebar/", env!("CARGO_PKG_VERSION"));
const MAX_RESPONSE: usize = 1024 * 1024;

pub fn client() -> reqwest::Result<Client> {
    client_builder().https_only(true).build()
}

fn client_builder() -> reqwest::ClientBuilder {
    // A 307/308 can forward a refresh token in the POST body even if the
    // Authorization header is stripped by the HTTP library.
    Client::builder()
        .user_agent(USER_AGENT)
        .redirect(redirect::Policy::none())
        .timeout(crate::vendor::HTTP_CLIENT_TIMEOUT)
}

pub(crate) async fn usage_body(resp: Response) -> Result<Vec<u8>> {
    let status = resp.status();
    if status == StatusCode::TOO_MANY_REQUESTS {
        return Err(AppError::rate_limited(&resp));
    }
    if !status.is_success() {
        return Err(AppError::Http {
            status: status.as_u16(),
            body: crate::cache::status_message(status.as_u16()).into(),
        });
    }
    read_body(resp).await
}

pub(crate) async fn read_body(mut resp: Response) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if chunk.len() > MAX_RESPONSE - data.len() {
            return Err(AppError::Schema("response exceeds size limit".into()));
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn production_transport_requires_tls() {
        let result = client().unwrap().get("http://127.0.0.1:1/").send().await;
        assert!(result.unwrap_err().is_builder());
    }

    #[tokio::test]
    async fn refresh_redirect_is_never_followed() {
        let mut server = mockito::Server::new_async().await;
        let redirect = server
            .mock("POST", "/refresh")
            .with_status(307)
            .with_header("Location", "/other")
            .create_async()
            .await;
        let other = server.mock("POST", "/other").expect(0).create_async().await;
        let resp = client_builder()
            .build()
            .unwrap()
            .post(format!("{}/refresh", server.url()))
            .body("synthetic")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT);
        redirect.assert_async().await;
        other.assert_async().await;
    }

    #[tokio::test]
    async fn caps_body_and_discards_error_details() {
        let mut server = mockito::Server::new_async().await;
        let client = client_builder().build().unwrap();
        let _big = server
            .mock("GET", "/big")
            .with_body(vec![b'x'; MAX_RESPONSE + 1])
            .create_async()
            .await;
        let resp = client
            .get(format!("{}/big", server.url()))
            .send()
            .await
            .unwrap();
        assert!(matches!(read_body(resp).await, Err(AppError::Schema(_))));
        let _fail = server
            .mock("GET", "/err")
            .with_status(401)
            .with_body("synthetic-secret")
            .create_async()
            .await;
        let resp = client
            .get(format!("{}/err", server.url()))
            .send()
            .await
            .unwrap();
        let err = usage_body(resp).await.unwrap_err();
        assert!(!format!("{err:?}").contains("synthetic-secret"));
    }
}

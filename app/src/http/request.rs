//! Reading what a route accepts. `json` reads the body as the route's input with brain's own
//! errors (`invalid_json`, `unsupported_media_type`, `payload_too_large`, `invalid_body`); it is
//! called by the handler, not an extractor, because some routes count a request against a limit
//! before the body is read.
use axum::{
    extract::{FromRequest, Request},
    Json,
};
use serde::de::DeserializeOwned;

use super::reply::{rejected, Reply};

/// The body of `request` as `T`, or the answer to send for a body that is not one.
pub async fn json<T: DeserializeOwned>(request: Request) -> Result<T, Reply> {
    match Json::<T>::from_request(request, &()).await {
        Ok(Json(body)) => Ok(body),
        Err(r) => Err(rejected(&r)),
    }
}

#[cfg(test)]
mod tests {
    use axum::{body::Body, http::StatusCode};
    use serde::Deserialize;

    use super::*;

    #[derive(Deserialize)]
    struct Input {
        name: String,
    }

    fn request(content_type: Option<&str>, body: &str) -> Request {
        let mut builder = Request::builder().method("POST").uri("/");
        if let Some(content_type) = content_type {
            builder = builder.header("content-type", content_type);
        }
        builder.body(Body::from(body.to_owned())).expect("request")
    }

    fn code((status, Json(body)): Reply) -> (StatusCode, String) {
        (
            status,
            body["error"].as_str().unwrap_or_default().to_owned(),
        )
    }

    #[tokio::test]
    async fn a_good_body_is_read() {
        let input: Input = json(request(Some("application/json"), r#"{"name":"a"}"#))
            .await
            .map_err(|_| ())
            .expect("a body");
        assert_eq!(input.name, "a");
    }

    #[tokio::test]
    async fn bad_bodies_get_brains_codes() {
        let bad = |r| async { code(json::<Input>(r).await.err().expect("rejected")) };
        assert_eq!(
            bad(request(Some("application/json"), "{")).await,
            (StatusCode::BAD_REQUEST, "invalid_json".into())
        );
        assert_eq!(
            bad(request(None, r#"{"name":"a"}"#)).await,
            (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_media_type".into()
            )
        );
        assert_eq!(
            bad(request(Some("application/json"), r#"{"nom":"a"}"#)).await,
            (StatusCode::UNPROCESSABLE_ENTITY, "invalid_body".into())
        );
    }
}

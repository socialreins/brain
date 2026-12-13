//! The shape of brain's JSON errors: `{"error": code}` with a status, for every route.
use axum::{extract::rejection::JsonRejection, http::StatusCode, Json};

/// A status and a JSON body: what most handlers answer.
pub type Reply = (StatusCode, Json<serde_json::Value>);

/// `status` with `{"error": code}`.
pub fn error(status: StatusCode, code: &str) -> Reply {
    (status, Json(serde_json::json!({"error": code})))
}

/// A body axum could not read as the route's input, as a JSON error instead of axum's plain text.
pub fn rejected(r: &JsonRejection) -> Reply {
    let code = match r {
        JsonRejection::JsonSyntaxError(_) => "invalid_json",
        JsonRejection::MissingJsonContentType(_) => "unsupported_media_type",
        _ if r.status() == StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
        _ => "invalid_body",
    };
    error(r.status(), code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_is_a_status_and_a_code() {
        let (status, Json(body)) = error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_email");
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(body, serde_json::json!({"error": "invalid_email"}));
    }
}

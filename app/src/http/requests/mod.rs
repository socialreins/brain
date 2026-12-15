//! What each route accepts and checks, one file per area.
use axum::{http::StatusCode, response::IntoResponse, response::Response, Json};

/// A rule the input broke, as a form request reports it: `422 {"error": code}` and, when the code
/// names one, `"field"` (or the `"reason"` the rule gives). The codes are the API's own and stay
/// as they are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invalid {
    pub code: &'static str,
    pub field: Option<&'static str>,
    /// A field named by its position, such as `links.2.label`.
    pub at: Option<String>,
    pub reason: Option<&'static str>,
}

impl Invalid {
    /// A broken rule that names no field.
    pub const fn code(code: &'static str) -> Self {
        Self {
            code,
            field: None,
            at: None,
            reason: None,
        }
    }

    /// A broken rule of one field.
    pub const fn field(code: &'static str, field: &'static str) -> Self {
        Self {
            code,
            field: Some(field),
            at: None,
            reason: None,
        }
    }

    /// A broken rule of a field that is named by its position in a list.
    pub fn at(code: &'static str, at: String) -> Self {
        Self {
            code,
            field: None,
            at: Some(at),
            reason: None,
        }
    }

    /// A broken rule with the reason it gives.
    pub const fn reason(code: &'static str, reason: &'static str) -> Self {
        Self {
            code,
            field: None,
            at: None,
            reason: Some(reason),
        }
    }
}

impl IntoResponse for Invalid {
    fn into_response(self) -> Response {
        let mut body = serde_json::json!({"error": self.code});
        if let Some(field) = self.field.map(str::to_owned).or(self.at) {
            body["field"] = field.into();
        }
        if let Some(reason) = self.reason {
            body["reason"] = reason.into();
        }
        (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_rule_answers_422_with_its_code_and_field() {
        let res = Invalid::field("invalid_task", "title").into_response();
        assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let res = Invalid::code("invalid_name").into_response();
        assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    async fn body_of(i: Invalid) -> serde_json::Value {
        let bytes = axum::body::to_bytes(i.into_response().into_body(), 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn the_body_carries_the_code_and_what_names_the_rule() {
        assert_eq!(
            body_of(Invalid::code("a")).await,
            serde_json::json!({"error": "a"})
        );
        assert_eq!(
            body_of(Invalid::field("a", "f")).await,
            serde_json::json!({"error": "a", "field": "f"})
        );
        assert_eq!(
            body_of(Invalid::at("a", "links.2.label".into())).await,
            serde_json::json!({"error": "a", "field": "links.2.label"})
        );
        assert_eq!(
            body_of(Invalid::reason("a", "blocked")).await,
            serde_json::json!({"error": "a", "reason": "blocked"})
        );
    }
}

pub mod account;
pub mod admin;
pub mod ai_compose;
pub mod ai_key;
pub mod ai_settings;
pub mod analytics;
pub mod api_tokens;
pub mod auth;
pub mod automations;
pub mod bio;
pub mod broadcasts;
pub mod chat_channels;
pub mod connections;
pub mod contact;
pub mod contacts;
pub mod feeds;
pub mod google;
pub mod image;
pub mod inbox;
pub mod inbox_actions;
pub mod labels;
pub mod library;
pub mod lists;
pub mod mastodon;
pub mod mcp_oauth;
pub mod meta;
pub mod newsletters;
pub mod pages;
pub mod passkeys;
pub mod pinterest;
pub mod posts;
pub mod queue;
pub mod reply_learning;
pub mod reply_setup;
pub mod review;
pub mod social_sets;
pub mod stripe;
pub mod subscribers;
pub mod tasks;
pub mod team_drive;
pub mod team_slugs;
pub mod teams;
pub mod telegram;
pub mod testimonials;
pub mod views;
pub mod waitlist;
pub mod webhooks;
pub mod x;
pub mod x_inbox;
pub mod youtube_inbox;

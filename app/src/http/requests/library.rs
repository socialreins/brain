//! What `library` accepts: the bodies and queries its handlers read.
use schemars::JsonSchema;
use serde::Deserialize;
use socialreins_core::team::name_up_to;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::Invalid;

const MAX_SNIPPET_NAME: usize = 80;
const MAX_SNIPPET_BODY: usize = 5000;

#[derive(Deserialize, IntoParams, JsonSchema)]
#[into_params(parameter_in = Query)]
pub struct MediaQuery {
    /// Case-insensitive search in the name and the URL; blank means none. At most 2048
    /// characters.
    pub q: Option<String>,
    /// `next_cursor` of the previous page.
    pub cursor: Option<Uuid>,
    /// 1 to 100, default 50.
    pub limit: Option<u64>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct MediaInput {
    /// A public `https://` URL, at most 2048 bytes, with no user or password in it.
    #[serde(default)]
    pub url: String,
    /// Trimmed, at most 100 characters; absent or blank: the URL's last path segment, decoded
    /// (the host when the path is empty), cut to 100 characters.
    pub name: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct MediaName {
    /// Trimmed, 1 to 100 characters.
    #[serde(default)]
    pub name: String,
}

#[derive(Deserialize, IntoParams, JsonSchema)]
#[into_params(parameter_in = Query)]
pub struct SnippetQuery {
    /// `caption`, `hashtags` or `reply`; all when absent.
    pub kind: Option<String>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct SnippetInput {
    /// Required: `caption`, `hashtags` or `reply` (a saved inbox reply).
    #[serde(default)]
    pub kind: String,
    /// Required: trimmed, 1 to 80 characters, unique per team and kind ignoring case.
    #[serde(default)]
    pub name: String,
    /// Required: 1 to 5000 characters, not blank, kept as sent.
    #[serde(default)]
    pub body: String,
}

/// Whether `kind` is one a snippet can have.
pub fn kind_ok(kind: &str) -> bool {
    matches!(kind, "caption" | "hashtags" | "reply")
}

impl SnippetInput {
    /// `(kind, name, body)` once checked, or the field to name in `422 invalid_snippet`.
    pub fn validated(self) -> Result<(String, String, String), Invalid> {
        let bad = |field| Invalid::field("invalid_snippet", field);
        if !kind_ok(&self.kind) {
            return Err(bad("kind"));
        }
        let name = name_up_to(&self.name, MAX_SNIPPET_NAME).ok_or(bad("name"))?;
        if self.body.trim().is_empty() || self.body.chars().count() > MAX_SNIPPET_BODY {
            return Err(bad("body"));
        }
        Ok((self.kind, name, self.body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snippet(kind: &str, name: &str, body: &str) -> SnippetInput {
        SnippetInput {
            kind: kind.into(),
            name: name.into(),
            body: body.into(),
        }
    }

    #[test]
    fn a_snippet_keeps_its_body_as_sent_and_trims_its_name() {
        let ok = snippet("caption", " Hello ", " body\n")
            .validated()
            .unwrap();
        assert_eq!(ok, ("caption".into(), "Hello".into(), " body\n".into()));
    }

    #[test]
    fn each_broken_rule_names_its_field() {
        let field = |s: SnippetInput| s.validated().err().and_then(|i| i.field);
        assert_eq!(field(snippet("note", "a", "b")), Some("kind"));
        assert_eq!(field(snippet("reply", "", "b")), Some("name"));
        assert_eq!(field(snippet("reply", &"x".repeat(81), "b")), Some("name"));
        assert_eq!(field(snippet("reply", "a", "  ")), Some("body"));
        assert_eq!(
            field(snippet("reply", "a", &"x".repeat(5001))),
            Some("body")
        );
        assert_eq!(field(snippet("hashtags", "a", &"x".repeat(5000))), None);
    }
}

//! What `views` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

use super::Invalid;

/// The pages a view can belong to.
pub const SCOPES: [&str; 2] = ["comments", "inbox"];
const MAX_KEYS: usize = 24;
const MAX_VALUE: usize = 600;
const INVALID: Invalid = Invalid::code("invalid_view");

#[derive(Deserialize, IntoParams)]
pub struct ViewQuery {
    /// `comments` or `inbox`.
    pub scope: String,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewInput {
    /// `comments` or `inbox`.
    pub scope: String,
    /// 1 to 60 characters after trimming; unique per page ignoring case.
    pub name: String,
    #[serde(default = "no_filters")]
    #[schema(value_type = Object)]
    pub filters: serde_json::Value,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewChange {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    #[schema(value_type = Option<Object>)]
    pub filters: Option<serde_json::Value>,
    /// `true` makes it the default (any other default stops being one); `false` leaves the page
    /// with no default.
    #[serde(default)]
    pub is_default: Option<bool>,
}

fn no_filters() -> serde_json::Value {
    serde_json::json!({})
}

fn name_ok(name: &str) -> Option<String> {
    let name = name.trim();
    (1..=60)
        .contains(&name.chars().count())
        .then(|| name.to_owned())
}

/// `filters` as an object of at most 24 keys (lower case letters and `_`) holding strings of at
/// most 600 characters.
fn filters_ok(v: &serde_json::Value) -> bool {
    let Some(map) = v.as_object() else {
        return false;
    };
    map.len() <= MAX_KEYS
        && map.iter().all(|(k, v)| {
            (1..=32).contains(&k.len())
                && k.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
                && v.as_str().is_some_and(|s| s.chars().count() <= MAX_VALUE)
        })
}

impl ViewInput {
    /// The trimmed name, once the scope, the name and the filters are all right.
    pub fn validated(&self) -> Result<String, Invalid> {
        match (
            name_ok(&self.name),
            SCOPES.contains(&self.scope.as_str()),
            filters_ok(&self.filters),
        ) {
            (Some(name), true, true) => Ok(name),
            _ => Err(INVALID),
        }
    }
}

impl ViewChange {
    /// The trimmed new name (`None`: not sent), once what is sent is right.
    pub fn validated(&self) -> Result<Option<String>, Invalid> {
        let name = self.name.as_deref().map(name_ok);
        if name == Some(None) || self.filters.as_ref().is_some_and(|f| !filters_ok(f)) {
            return Err(INVALID);
        }
        Ok(name.flatten())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input(scope: &str, name: &str, filters: serde_json::Value) -> ViewInput {
        ViewInput {
            scope: scope.into(),
            name: name.into(),
            filters,
            is_default: false,
        }
    }

    #[test]
    fn a_view_needs_a_known_scope_a_name_and_plain_filters() {
        let ok = input("inbox", "  Open  ", json!({"status": "open"}));
        assert_eq!(ok.validated(), Ok("Open".to_owned()));
        assert_eq!(input("posts", "a", json!({})).validated(), Err(INVALID));
        assert_eq!(input("inbox", " ", json!({})).validated(), Err(INVALID));
        assert_eq!(
            input("inbox", &"x".repeat(61), json!({})).validated(),
            Err(INVALID)
        );
    }

    #[test]
    fn filters_are_an_object_of_short_strings_under_plain_keys() {
        for bad in [
            json!([]),
            json!({"Status": "x"}),
            json!({"a-b": "x"}),
            json!({"a": 1}),
            json!({"a": "x".repeat(601)}),
            json!({"": "x"}),
        ] {
            assert_eq!(input("inbox", "a", bad).validated(), Err(INVALID));
        }
        let ok: serde_json::Map<String, serde_json::Value> =
            (0..24).map(|i| ("k".repeat(i + 1), json!("v"))).collect();
        assert!(input("inbox", "a", ok.into()).validated().is_ok());
        let over: serde_json::Map<String, serde_json::Value> =
            (0..25).map(|i| ("k".repeat(i + 1), json!("v"))).collect();
        assert_eq!(input("inbox", "a", over.into()).validated(), Err(INVALID));
    }

    #[test]
    fn a_change_checks_only_what_it_sends() {
        let nothing = ViewChange {
            name: None,
            filters: None,
            is_default: Some(true),
        };
        assert_eq!(nothing.validated(), Ok(None));
        let renamed = ViewChange {
            name: Some(" New ".into()),
            filters: Some(json!({})),
            is_default: None,
        };
        assert_eq!(renamed.validated(), Ok(Some("New".to_owned())));
        let blank = ViewChange {
            name: Some(" ".into()),
            filters: None,
            is_default: None,
        };
        assert_eq!(blank.validated(), Err(INVALID));
        let bad_filters = ViewChange {
            name: None,
            filters: Some(json!("x")),
            is_default: None,
        };
        assert_eq!(bad_filters.validated(), Err(INVALID));
    }
}

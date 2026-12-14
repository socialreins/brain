//! What `contacts` accepts: the bodies and queries its handlers read.
use crate::http::requests::teams::present;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};

use super::Invalid;
use crate::services::inbox::{self, MAX_TAGS};

const MAX_NOTES: usize = 2000;
const MAX_HANDLE_CHARS: usize = 100;

#[derive(Deserialize, IntoParams)]
pub struct ContactQuery {
    /// Case-insensitive search in the handle and display name, 1 to 100 characters after
    /// trimming.
    pub q: Option<String>,
    /// Only contacts with this tag.
    pub tag: Option<String>,
    /// e.g. `bluesky`.
    pub platform: Option<String>,
    /// `next_cursor` of the previous page.
    pub cursor: Option<String>,
    /// Only contacts who wrote to any of these accounts (the picked set's), up to 100 account
    /// ids, comma separated. A contact counts when it has an inbox item on one of them.
    pub account_ids: Option<String>,
    /// 1 to 100, default 50.
    pub limit: Option<u64>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContactChange {
    /// At most 2000 characters; `null` or blank clears them. Absent: unchanged.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub notes: Option<Option<String>>,
    /// Replaces the set: at most 20, each 1 to 30 characters after trimming and lowercasing,
    /// no commas or control characters. Absent: unchanged.
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    /// Keeps the contact out of every broadcast. Every member sets it; only owners and admins
    /// clear it. Absent: unchanged.
    #[serde(default)]
    pub opted_out: Option<bool>,
}

/// One row of a contacts CSV: a person without a network, so its handle is the identity.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportRow {
    /// Required. Trimmed, without a leading `@`, 1 to 100 characters and no spaces: it is
    /// matched to an existing contact's handle in any case. A row without one is `invalid`.
    #[serde(default)]
    pub handle: String,
    /// Absent or blank: the contact keeps the name it has, and a new one has none.
    pub display_name: Option<String>,
    /// Kept on the contact; no inbox item sets it.
    pub email: Option<String>,
    /// Created if the team has them not: each 1 to 30 characters after trimming and
    /// lowercasing, no commas, at most 20 with the ones the contact already has.
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContactImport {
    /// 1 to 2000 rows, in the file's order.
    pub rows: Vec<ImportRow>,
}

/// The tags of a change, checked: trimmed, lowercased, each once, at most 20.
pub fn checked_tags(raw: &[String]) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for t in raw {
        let t = inbox::tag(t)?;
        if !out.contains(&t) {
            out.push(t);
        }
    }
    (out.len() <= MAX_TAGS).then_some(out)
}

/// `handle` trimmed and without its leading `@`, for matching; `None` when it cannot be one.
pub fn import_handle(raw: &str) -> Option<String> {
    let handle = raw.trim().strip_prefix('@').unwrap_or(raw.trim()).trim();
    let ok = (1..=MAX_HANDLE_CHARS).contains(&handle.chars().count())
        && !handle.chars().any(|c| c.is_control() || c.is_whitespace());
    ok.then(|| handle.to_owned())
}

/// A row's tags, checked with `inbox::tag` and each once. `Err` is the row's reason.
pub fn import_tags(raw: &[String]) -> Result<Vec<String>, &'static str> {
    let mut tags: Vec<String> = Vec::new();
    for raw in raw {
        let tag = inbox::tag(raw).ok_or("invalid_tag")?;
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    if tags.len() > MAX_TAGS {
        return Err("too_many_tags");
    }
    Ok(tags)
}

impl ContactChange {
    /// The notes (`Some(None)`: cleared) and the tags that were sent, cleaned, or the `field`
    /// `422 invalid_contact` names.
    #[allow(clippy::type_complexity)]
    pub fn validated(&self) -> Result<(Option<Option<String>>, Option<Vec<String>>), Invalid> {
        let notes = self
            .notes
            .clone()
            .map(|n| n.filter(|n| !n.trim().is_empty()));
        if matches!(&notes, Some(Some(n)) if n.chars().count() > MAX_NOTES) {
            return Err(Invalid::field("invalid_contact", "notes"));
        }
        let tags = self
            .tags
            .as_deref()
            .map(|t| checked_tags(t).ok_or(Invalid::field("invalid_contact", "tags")))
            .transpose()?;
        Ok((notes, tags))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(t: &[&str]) -> Vec<String> {
        t.iter().map(|t| (*t).to_owned()).collect()
    }

    #[test]
    fn tag_sets_are_checked() {
        assert_eq!(
            checked_tags(&raw(&[" VIP ", "vip", "lead"])),
            Some(raw(&["vip", "lead"]))
        );
        assert_eq!(checked_tags(&raw(&["a,b"])), None);
        let many: Vec<String> = (0..21).map(|n| format!("t{n}")).collect();
        assert_eq!(checked_tags(&many), None);
        assert_eq!(checked_tags(&many[..20]).map(|t| t.len()), Some(20));
    }

    #[test]
    fn an_import_handle_loses_its_at_sign_and_has_no_spaces() {
        assert_eq!(import_handle(" @ann "), Some("ann".into()));
        assert_eq!(import_handle("a b"), None);
        assert_eq!(import_handle("@"), None);
        assert_eq!(import_handle(&"x".repeat(101)), None);
        assert!(import_handle(&"x".repeat(100)).is_some());
    }

    #[test]
    fn an_import_row_names_why_its_tags_are_refused() {
        assert_eq!(import_tags(&raw(&["A", "a", "b"])), Ok(raw(&["a", "b"])));
        assert_eq!(import_tags(&raw(&["a,b"])), Err("invalid_tag"));
        let many: Vec<String> = (0..21).map(|n| format!("t{n}")).collect();
        assert_eq!(import_tags(&many), Err("too_many_tags"));
    }

    fn change(notes: Option<Option<&str>>, tags: Option<&[&str]>) -> ContactChange {
        ContactChange {
            notes: notes.map(|n| n.map(str::to_owned)),
            tags: tags.map(raw),
            opted_out: None,
        }
    }

    #[test]
    fn a_change_cleans_notes_and_tags_and_names_the_bad_field() {
        assert_eq!(change(None, None).validated(), Ok((None, None)));
        assert_eq!(
            change(Some(Some("  ")), Some(&["VIP"])).validated(),
            Ok((Some(None), Some(raw(&["vip"]))))
        );
        let long = "n".repeat(2001);
        assert_eq!(
            change(Some(Some(&long)), None).validated(),
            Err(Invalid::field("invalid_contact", "notes"))
        );
        assert_eq!(
            change(None, Some(&["a,b"])).validated(),
            Err(Invalid::field("invalid_contact", "tags"))
        );
    }
}

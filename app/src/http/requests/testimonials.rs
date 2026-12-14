//! What `testimonials` accepts: the bodies and queries its handlers read.
use schemars::JsonSchema;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::Invalid;

/// Longest quote kept, in characters.
const MAX_TEXT: usize = 5000;
/// Longest note kept, in characters.
const MAX_NOTE: usize = 1000;
/// What a person may have said about reusing the words.
pub const PERMISSIONS: [&str; 3] = ["not_asked", "granted", "declined"];

#[derive(Deserialize, IntoParams, JsonSchema)]
#[into_params(parameter_in = Query)]
pub struct TestimonialQuery {
    /// `next_cursor` of the previous page.
    pub cursor: Option<Uuid>,
    /// 1 to 100, default 50.
    pub limit: Option<u64>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct TestimonialInput {
    /// The comment or mention to keep. A DM or quiet activity is `422 not_a_comment`, and one
    /// already saved is `409 already_testimonial`.
    pub inbox_item_id: Uuid,
    /// The quote; absent or blank: the item's own text. Trimmed, 1 to 5000 characters.
    pub text: Option<String>,
    /// Trimmed, at most 1000 characters; blank is none.
    pub note: Option<String>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestimonialChange {
    /// Trimmed, 1 to 5000 characters.
    pub text: Option<String>,
    /// Trimmed, at most 1000 characters; blank clears it.
    pub note: Option<String>,
    /// `not_asked`, `granted` or `declined`.
    pub permission: Option<String>,
    /// On the team's public wall. `true` needs `granted` (this request's permission or the one it
    /// already has), else `422 not_granted`. Moving the permission away from `granted` takes it
    /// off the wall.
    pub published: Option<bool>,
}

const fn bad(field: &'static str) -> Invalid {
    Invalid::field("invalid_testimonial", field)
}

/// A quote, trimmed, within the limit and not blank.
pub fn quote(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() || text.chars().count() > MAX_TEXT {
        return None;
    }
    Some(text.to_owned())
}

/// A note, trimmed; blank is none.
pub fn note(raw: &str) -> Option<String> {
    let note = raw.trim();
    (!note.is_empty() && note.chars().count() <= MAX_NOTE).then(|| note.to_owned())
}

impl TestimonialInput {
    /// Checks the quote and the note that were sent. The quote that is kept is this one, or the
    /// item's own text when none was sent.
    pub fn validated(&self) -> Result<(), Invalid> {
        if self.text.as_deref().is_some_and(|t| quote(t).is_none()) {
            return Err(bad("text"));
        }
        if self.note.as_deref().is_some_and(|n| note(n).is_none()) {
            return Err(bad("note"));
        }
        Ok(())
    }
}

/// What a change sets, cleaned.
pub struct Changed {
    pub text: Option<String>,
    /// `Some(None)` clears the note.
    pub note: Option<Option<String>>,
    pub permission: Option<String>,
}

impl TestimonialChange {
    /// What the change sets, cleaned, or the field that is wrong.
    pub fn validated(&self) -> Result<Changed, Invalid> {
        let text = self
            .text
            .as_deref()
            .map(|t| quote(t).ok_or(bad("text")))
            .transpose()?;
        let note = match self.note.as_deref() {
            None => None,
            Some(raw) => match note(raw) {
                Some(n) => Some(Some(n)),
                None if raw.trim().is_empty() => Some(None),
                None => return Err(bad("note")),
            },
        };
        let permission = match self.permission.as_deref() {
            Some(p) if !PERMISSIONS.contains(&p) => return Err(bad("permission")),
            p => p.map(str::to_owned),
        };
        Ok(Changed {
            text,
            note,
            permission,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(text: Option<&str>, note: Option<&str>) -> TestimonialInput {
        TestimonialInput {
            inbox_item_id: Uuid::nil(),
            text: text.map(str::to_owned),
            note: note.map(str::to_owned),
        }
    }

    fn change(
        text: Option<&str>,
        note: Option<&str>,
        permission: Option<&str>,
    ) -> TestimonialChange {
        TestimonialChange {
            text: text.map(str::to_owned),
            note: note.map(str::to_owned),
            permission: permission.map(str::to_owned),
            published: None,
        }
    }

    #[test]
    fn a_quote_is_trimmed_not_blank_and_up_to_5000_characters() {
        assert_eq!(quote("  hi "), Some("hi".into()));
        assert_eq!(quote("  "), None);
        assert!(quote(&"x".repeat(5000)).is_some());
        assert_eq!(quote(&"x".repeat(5001)), None);
    }

    #[test]
    fn a_new_testimonial_names_the_field_that_is_wrong() {
        assert!(input(None, None).validated().is_ok());
        assert_eq!(input(Some(" "), None).validated(), Err(bad("text")));
        assert_eq!(input(Some("a"), Some(" ")).validated(), Err(bad("note")));
        assert_eq!(
            input(None, Some(&"n".repeat(1001))).validated(),
            Err(bad("note"))
        );
    }

    #[test]
    fn a_change_cleans_what_it_sets_and_a_blank_note_clears_it() {
        let ok = change(Some(" q "), Some("  "), Some("granted"))
            .validated()
            .unwrap();
        assert_eq!(ok.text.as_deref(), Some("q"));
        assert_eq!(ok.note, Some(None));
        assert_eq!(ok.permission.as_deref(), Some("granted"));
        let kept = change(None, Some(" n "), None).validated().unwrap();
        assert_eq!(kept.note, Some(Some("n".into())));
        assert!(change(None, None, None).validated().unwrap().note.is_none());
    }

    #[test]
    fn a_change_refuses_a_bad_quote_note_or_permission() {
        assert_eq!(
            change(Some(""), None, None).validated().err(),
            Some(bad("text"))
        );
        assert_eq!(
            change(None, Some(&"n".repeat(1001)), None)
                .validated()
                .err(),
            Some(bad("note"))
        );
        assert_eq!(
            change(None, None, Some("maybe")).validated().err(),
            Some(bad("permission"))
        );
    }
}

//! What `tasks` accepts: the bodies and queries its handlers read.
use chrono::{DateTime, FixedOffset};
use schemars::JsonSchema;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::teams::present;
use super::Invalid;

const MAX_TITLE: usize = 200;
const MAX_NOTES: usize = 5000;
/// The statuses a task can be set to.
pub const STATUSES: [&str; 2] = ["open", "done"];

#[derive(Deserialize, IntoParams, JsonSchema)]
#[into_params(parameter_in = Query)]
pub struct CountsQuery {
    /// The IANA zone today is counted in, for example `Europe/Berlin`. UTC without it.
    pub tz: Option<String>,
}

#[derive(Deserialize, IntoParams, JsonSchema)]
#[into_params(parameter_in = Query)]
pub struct TaskQuery {
    /// `open` (default), `done` or `all`.
    pub status: Option<String>,
    /// A member's id, or `me`.
    pub assignee: Option<String>,
    /// `overdue` (past its due time), `today`, `week` (the next 7 days) or `none` (no due date).
    /// Today and week are the days of `tz`, UTC without it.
    pub due: Option<String>,
    /// `due` (default: due first, the undated last) or `newest`.
    pub order: Option<String>,
    /// The IANA zone the due filters count days in, for example `Europe/Berlin`.
    pub tz: Option<String>,
    /// `next_cursor` of the previous page.
    pub cursor: Option<Uuid>,
    /// 1 to 100, default 50.
    pub limit: Option<u64>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskInput {
    /// Trimmed, 1 to 200 characters.
    pub title: String,
    /// Trimmed, at most 5000 characters; blank is none.
    pub notes: Option<String>,
    /// A member of the team, else `422 invalid_assignee`.
    pub assignee_id: Option<Uuid>,
    /// When it is due, an RFC 3339 time. Sent by the web app as the end of the chosen day.
    pub due_at: Option<DateTime<FixedOffset>>,
    /// The comment or message it came from; one of another team's is `404 not_found`.
    pub inbox_item_id: Option<Uuid>,
    /// The post it came from; one of another team's is `404 not_found`.
    pub post_id: Option<Uuid>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskChange {
    /// Trimmed, 1 to 200 characters.
    pub title: Option<String>,
    /// Trimmed, at most 5000 characters; blank or `null` clears it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    #[schemars(with = "Option<String>")]
    pub notes: Option<Option<String>>,
    /// A member of the team, else `422 invalid_assignee`; `null` unassigns it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<Uuid>)]
    #[schemars(with = "Option<Uuid>")]
    pub assignee_id: Option<Option<Uuid>>,
    /// An RFC 3339 time, or `null` to take the due date away.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<DateTime<FixedOffset>>)]
    #[schemars(with = "Option<DateTime<FixedOffset>>")]
    pub due_at: Option<Option<DateTime<FixedOffset>>>,
    /// `open` or `done`. `done` sets `completed_at`; `open` clears it.
    pub status: Option<String>,
}

/// A title, trimmed, 1 to 200 characters.
fn title(raw: &str) -> Option<String> {
    let title = raw.trim();
    (!title.is_empty() && title.chars().count() <= MAX_TITLE).then(|| title.to_owned())
}

/// A note, trimmed; blank is none, and anything over the limit is refused.
fn notes(raw: &str) -> Option<Option<String>> {
    let note = raw.trim();
    if note.is_empty() {
        return Some(None);
    }
    (note.chars().count() <= MAX_NOTES).then(|| Some(note.to_owned()))
}

impl TaskInput {
    /// The title and notes, cleaned, or the field that broke its rule.
    pub fn validated(&self) -> Result<(String, Option<String>), Invalid> {
        let title = title(&self.title).ok_or(Invalid::field("invalid_task", "title"))?;
        let notes = self
            .notes
            .as_deref()
            .map_or(Some(None), notes)
            .ok_or(Invalid::field("invalid_task", "notes"))?;
        Ok((title, notes))
    }
}

/// What a task change sets, cleaned.
pub struct Changed<'a> {
    pub title: Option<String>,
    /// `Some(None)` clears the notes.
    pub notes: Option<Option<String>>,
    pub status: Option<&'a str>,
}

impl TaskChange {
    /// The title, notes and status the change sets, cleaned, or the field that broke its rule.
    pub fn validated(&self) -> Result<Changed<'_>, Invalid> {
        let title = match self.title.as_deref() {
            Some(raw) => Some(title(raw).ok_or(Invalid::field("invalid_task", "title"))?),
            None => None,
        };
        let notes = match self.notes.as_ref() {
            Some(raw) => Some(
                raw.as_deref()
                    .map_or(Some(None), notes)
                    .ok_or(Invalid::field("invalid_task", "notes"))?,
            ),
            None => None,
        };
        let status = match self.status.as_deref() {
            Some(s) if STATUSES.contains(&s) => Some(s),
            Some(_) => return Err(Invalid::field("invalid_task", "status")),
            None => None,
        };
        Ok(Changed {
            title,
            notes,
            status,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(title: &str, notes: Option<&str>) -> TaskInput {
        TaskInput {
            title: title.into(),
            notes: notes.map(str::to_owned),
            assignee_id: None,
            due_at: None,
            inbox_item_id: None,
            post_id: None,
        }
    }

    #[test]
    fn a_title_is_trimmed_and_needs_one_to_200_characters() {
        let (title, _) = input("  Reply to Ann ", None).validated().unwrap();
        assert_eq!(title, "Reply to Ann");
        assert_eq!(
            input("   ", None).validated().unwrap_err(),
            Invalid::field("invalid_task", "title")
        );
        assert!(input(&"a".repeat(200), None).validated().is_ok());
        assert!(input(&"a".repeat(201), None).validated().is_err());
    }

    #[test]
    fn notes_are_trimmed_blank_is_none_and_over_5000_is_refused() {
        assert_eq!(input("t", Some("  ")).validated().unwrap().1, None);
        assert_eq!(
            input("t", Some(" hi ")).validated().unwrap().1,
            Some("hi".into())
        );
        assert_eq!(
            input("t", Some(&"n".repeat(5001))).validated().unwrap_err(),
            Invalid::field("invalid_task", "notes")
        );
    }

    fn change(
        title: Option<&str>,
        notes: Option<Option<&str>>,
        status: Option<&str>,
    ) -> TaskChange {
        TaskChange {
            title: title.map(str::to_owned),
            notes: notes.map(|n| n.map(str::to_owned)),
            assignee_id: None,
            due_at: None,
            status: status.map(str::to_owned),
        }
    }

    #[test]
    fn a_field_sent_as_null_is_told_apart_from_one_left_out() {
        let c: TaskChange =
            serde_json::from_str(r#"{"notes": null, "assignee_id": null, "due_at": null}"#)
                .unwrap();
        assert_eq!(c.notes, Some(None));
        assert_eq!(c.assignee_id, Some(None));
        assert_eq!(c.due_at, Some(None));
        let c: TaskChange = serde_json::from_str("{}").unwrap();
        assert!(c.notes.is_none() && c.assignee_id.is_none() && c.due_at.is_none());
    }

    #[test]
    fn a_change_checks_only_what_it_sets() {
        let c = change(None, None, None);
        let ok = c.validated().unwrap();
        assert!(ok.title.is_none() && ok.notes.is_none() && ok.status.is_none());
        let c = change(Some(" x "), Some(None), Some("done"));
        let ok = c.validated().unwrap();
        assert_eq!(ok.title.as_deref(), Some("x"));
        assert_eq!(ok.notes, Some(None));
        assert_eq!(ok.status, Some("done"));
        assert_eq!(
            change(Some(""), None, None).validated().err(),
            Some(Invalid::field("invalid_task", "title"))
        );
        assert_eq!(
            change(None, None, Some("later")).validated().err(),
            Some(Invalid::field("invalid_task", "status"))
        );
    }
}

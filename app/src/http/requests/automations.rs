//! What `automations` accepts: the bodies and queries its handlers read.
use crate::services::automations::{Action, Conditions, Step};
use crate::services::dry_run::Sample;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AutomationInput {
    /// 1 to 60 characters after trimming.
    pub name: String,
    /// `button_clicked`, `comment_received`, `dm_received`, `like_received`,
    /// `mention_received`, `new_follower`, `repost_received`, `story_mention` (Instagram only, no keywords) or `story_reply` (see `Conditions`
    /// for the conditions each takes). `reply_publicly`, a fallback reply and `{page}` are for
    /// `comment_received` and `mention_received` only. `like_received` and `repost_received` (a
    /// like or repost of one of the account's posts, Bluesky only) take the scope and
    /// `post_remote_ids`, and only the actions that are no message and no tag: `follow_back`,
    /// `notify_team`, `assign` and `stop_automations`. `like_comment` (Facebook, Bluesky) and
    /// `repost_comment` (Bluesky) are for `comment_received` and `mention_received`.
    pub trigger: String,
    #[serde(default)]
    pub conditions: Conditions,
    /// 1 or 2 sends (`send_dm` or `ai_send_dm`, `reply_publicly` or `ai_reply_publicly`), at
    /// most one DM and one public reply, and beside them
    /// up to 3 `tag_contact`, each tag once, and once each `notify_team` (mails the owners and
    /// admins, 20 a day), `assign` (a member of the team), `hide_comment` (`comment_received`
    /// only; Facebook and Instagram), `like_comment` (Facebook, and Bluesky; on a comment or
    /// mention), `repost_comment` (Bluesky; on a comment or mention), `follow_back` (Bluesky) and
    /// `stop_automations` (the newer automations do not run on the item). A send or one of
    /// the others but a stop is needed. `like_received` and `repost_received` take no send and
    /// no tag. Either this or `steps`: both is `422 actions_and_steps`.
    #[serde(default)]
    pub actions: Option<Vec<Action>>,
    /// A flow instead of `actions`: 1 to 10 steps run in order, each a `send_dm` (with up to 3
    /// `buttons`), a `reply_publicly` (where the trigger takes one), an `ai_send_dm` or
    /// `ai_reply_publicly` (text written by AI from a `prompt`), a `wait` or a
    /// `tag_contact`, `notify_team`, `assign`, `hide_comment`, `like_comment`, `repost_comment`,
    /// `follow_back` or `stop_automations` as in `actions`. Never a wait first or last, and at least one send,
    /// mail or moderation step (`422 invalid_steps`).
    /// A send that does not go out ends the run.
    #[serde(default)]
    pub steps: Option<Vec<Step>>,
    /// Default `true`.
    #[serde(default = "yes")]
    pub active: bool,
    /// Needs a `send_dm` action; at most 300 graphemes; may hold `{name}` and
    /// `{page}` (set off by spaces; the automation does not run when the post has no live page).
    /// Not with `steps` (`422 invalid_fallback`).
    #[serde(default)]
    pub fallback_public_reply: Option<String>,
    /// Minutes, 1 to 10080: it does not answer the same person again within this time (the
    /// run is stored `skipped: cooldown`). 0 or null: no cool-down. Absent: 10 minutes on a new
    /// automation (`POST`), the stored value kept on `PUT`.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<u32>)]
    pub cooldown_minutes: Option<Option<u32>>,
    /// 1 to 500: most runs of this automation in 24 hours (a run past it is stored `skipped:
    /// automation_cap`). Absent: only the team's daily cap.
    #[serde(default)]
    pub daily_cap: Option<u32>,
}

#[derive(Deserialize, IntoParams)]
pub struct RunQuery {
    /// `next_cursor` of the previous page.
    pub cursor: Option<Uuid>,
    /// Only runs with this status (`sent`, `skipped`, `failed`, `waiting` or `running`).
    pub status: Option<String>,
    /// Only runs with this reason (see `Run.reason`).
    pub reason: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TestInput {
    /// The automation to try, in the shape `POST /automations` takes (checked the same way,
    /// saved nowhere), so an edit can be tried before it is saved. `active` is ignored.
    pub automation: AutomationInput,
    pub sample: Sample,
}

/// Tells `null` from a missing field: absent stays `None`, `null` becomes `Some(None)`.
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<u32>>, D::Error> {
    <Option<u32> as Deserialize>::deserialize(d).map(Some)
}

fn yes() -> bool {
    true
}

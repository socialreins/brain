use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A reaction (a love, a like) to a message of theirs or a reply of ours, one row each per person (`services::meta_inbox`).
#[model]
pub struct InboxReaction {
    pub id: Uuid,
    pub team_id: Uuid,
    /// The message it is on, when it is theirs.
    pub inbox_item_id: Option<Uuid>,
    /// The reply it is on, when it is ours. Exactly one of the two is set.
    pub inbox_reply_id: Option<Uuid>,
    pub platform: String,
    /// The platform's id of the person who reacted, one row each per message.
    pub author_id: String,
    pub author_name: Option<String>,
    pub author_handle: Option<String>,
    /// Meta's word for the reaction (`love`, `like`); empty when it sent none.
    pub reaction: String,
    /// The character Meta sent, when it sent one.
    pub emoji: String,
    pub reacted_at: Timestamp,
}

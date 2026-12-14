use laravel::model::model;
use laravel::str::Uuid;
use laravel::time::Timestamp;

/// A reaction (a love, a like) to a message, one row each per person (`services::meta_inbox`).
#[model]
pub struct InboxReaction {
    pub id: Uuid,
    pub team_id: Uuid,
    pub inbox_item_id: Uuid,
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

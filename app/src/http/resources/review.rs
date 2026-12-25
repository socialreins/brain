//! What `review` answers: the shapes its handlers serialise.
use crate::http::requests::posts::ThreadPart;
use chrono::{DateTime, FixedOffset};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

/// The team's view of a link.
#[derive(Serialize, ToSchema)]
pub struct ReviewLink {
    pub id: Uuid,
    pub name: String,
    pub created_by: Option<Uuid>,
    pub created_at: DateTime<FixedOffset>,
    pub expires_at: DateTime<FixedOffset>,
    pub revoked_at: Option<DateTime<FixedOffset>>,
    /// `open`, `expired` or `revoked`.
    pub status: String,
    /// Posts the link names.
    pub posts: i64,
    /// Posts the client approved as they stand now.
    pub approved: i64,
    /// Posts the client asked changes for, as they stand now.
    pub changes: i64,
    /// Whether the client must enter a password before seeing the posts.
    pub password_protected: bool,
}

/// A link just made: the one time its token is given.
#[derive(Serialize, ToSchema)]
pub struct NewReviewLink {
    pub link: ReviewLink,
    /// 64 hex characters. The link is `<web app>/r/<token>`. Shown once; only its hash is kept.
    pub token: String,
}

/// One line of the conversation on a post of a link: an answer of the client, or a comment.
#[derive(Serialize, ToSchema)]
pub struct ReviewMessage {
    /// `client` or `team`.
    pub from: String,
    /// Who wrote for the team. Only the team sees it; the client's page never gets it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// `approved` or `changes` when this line is an answer, also one to an earlier version.
    pub decision: Option<String>,
    pub text: Option<String>,
    pub at: DateTime<FixedOffset>,
}

/// One post of a link, with the client's answer as the post stands now.
#[derive(Serialize, ToSchema)]
pub struct ReviewPost {
    pub post_id: Uuid,
    pub number: i64,
    pub platform: String,
    /// The first 200 characters of the post.
    pub body: String,
    pub status: String,
    pub scheduled_at: Option<DateTime<FixedOffset>>,
    /// `approved` or `changes`; `null` while the client has not answered, or answered an earlier
    /// version of the post.
    pub decision: Option<String>,
    pub comment: Option<String>,
    pub decided_at: Option<DateTime<FixedOffset>>,
    /// The client answered, but the post was edited since.
    pub stale: bool,
    /// What the client and the team said about it, oldest first.
    pub messages: Vec<ReviewMessage>,
}

#[derive(Serialize, ToSchema)]
pub struct ReviewLinkDetail {
    #[serde(flatten)]
    pub link: ReviewLink,
    pub items: Vec<ReviewPost>,
}

/// The client's answer on a post, when it still matches the post. On every `Post`.
#[derive(Clone, Serialize, ToSchema)]
pub struct ClientReview {
    /// `approved` or `changes`.
    pub decision: String,
    pub comment: Option<String>,
    pub at: DateTime<FixedOffset>,
}

/// What the client sees of one post. Nothing else of the post, its team or its accounts leaves.
#[derive(Serialize, ToSchema)]
pub struct PublicReviewPost {
    /// This link's own id for the post, not the post's.
    pub id: Uuid,
    /// `false` once the post was published, taken down or deleted: nothing else is sent for it.
    pub open: bool,
    pub platform: Option<String>,
    pub body: Option<String>,
    pub media: Vec<String>,
    pub media_alt: Vec<String>,
    pub thread: Vec<ThreadPart>,
    pub first_comment: Option<String>,
    pub scheduled_at: Option<DateTime<FixedOffset>>,
    /// Which version of the post this is: sent back with an answer.
    pub version: Option<String>,
    /// `approved` or `changes`, when the client answered this version.
    pub decision: Option<String>,
    pub comment: Option<String>,
    pub decided_at: Option<DateTime<FixedOffset>>,
    /// The client answered an earlier version, which was edited since.
    pub changed: bool,
    /// What the client and the team said about it, oldest first.
    pub messages: Vec<ReviewMessage>,
}

#[derive(Serialize, ToSchema)]
pub struct PublicReview {
    pub name: String,
    pub expires_at: DateTime<FixedOffset>,
    pub posts: Vec<PublicReviewPost>,
}

/// A short-lived token a password-protected link gives after the right password. Send it as
/// `X-Review-Unlock` to read the posts and to answer them.
#[derive(Serialize, ToSchema)]
pub struct Unlocked {
    pub unlock: String,
}

#[derive(Serialize, ToSchema)]
pub struct Decided {
    pub decision: String,
    pub comment: Option<String>,
    pub decided_at: DateTime<FixedOffset>,
}

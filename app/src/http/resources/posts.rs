//! What `posts` answers: the shapes its handlers serialise.
use crate::http::requests::posts::ThreadPart;
use crate::http::resources::labels::Label;
use crate::http::resources::lists::ListRef;
use crate::services::connectors::{meta, pinterest, tiktok, youtube};
use crate::services::repeat::Repeat;
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use socialreins_core::post;
use utoipa::ToSchema;
use uuid::Uuid;

#[derive(Serialize, ToSchema)]
pub struct Post {
    pub id: Uuid,
    /// The post's number, unique over every team: the address web pages use. Every `{id}` of a
    /// post route takes it as well as `id`.
    pub number: i64,
    /// The post's page in the web app, with the team's own code: `{WEB_URL}/t/{code}/posts/{number}`.
    pub url: String,
    pub social_set_id: Uuid,
    /// `bluesky`.
    pub platform: String,
    pub body: String,
    /// Public `https://` image URLs; Google Drive and Dropbox share links work when the file is
    /// shared with anyone with the link. Downloaded when the post publishes (JPEG, PNG, WebP or GIF; a
    /// still image over 1 MB is shrunk to fit Bluesky, an animated one is not) and deleted once it settles.
    pub media: Vec<String>,
    /// Alt text of each image, in the order of `media`; empty when none has one, else as long as
    /// `media` (an empty string for an image without).
    pub media_alt: Vec<String>,
    /// Follow-up posts, each a reply to the one before.
    pub thread: Vec<ThreadPart>,
    /// Text the same account comments on the post right after it is published (Facebook,
    /// Instagram, LinkedIn, YouTube); each target says how it went (`comment_status`).
    pub first_comment: Option<String>,
    /// Cover image URL for the post's one video.
    pub cover: Option<String>,
    /// TikTok settings of a TikTok post, when it has any.
    pub tiktok: Option<tiktok::Options>,
    /// YouTube settings of a YouTube post, when it has any; none (or no `privacy`) is private.
    pub youtube: Option<youtube::Options>,
    /// Pinterest settings of a Pinterest post, when it has any.
    pub pinterest: Option<pinterest::Options>,
    /// Instagram settings of an Instagram post, when it has any (`trial_reel`).
    pub instagram: Option<meta::InstagramOptions>,
    /// The post's own UTM template over its team's (`utm` of `GET /team`), or `null`.
    pub utm: Option<crate::services::utm::Template>,
    /// Whether the post's links go out as short links with click counts (`short_links` of
    /// `POST /posts`), as settled when the post was saved.
    pub short_links: bool,
    /// Clicks on the post's short links, all days together; `null` for a post that has none
    /// (short links off, not published yet, or no link in it). A post is one network's, so the
    /// posts of a group give the clicks per network. `GET /posts/{id}/short-links` has each link.
    pub clicks: Option<i64>,
    /// `draft`, `scheduled`, `queued`, `published`, `failed` or `deleted`.
    pub status: String,
    pub scheduled_at: Option<DateTime<FixedOffset>>,
    pub published_at: Option<DateTime<FixedOffset>>,
    /// Why it failed, naming each account that failed.
    pub error: Option<String>,
    pub created_by: Option<Uuid>,
    /// Ties the posts of one `POST /post-groups` call; `null` for a single post.
    pub group_id: Option<Uuid>,
    /// `pending`, `approved` or `rejected` for a `scheduled` post saved while its team required
    /// approval, else `null`. A `rejected` post is never published; a `pending` one is held back
    /// while the team requires approval.
    pub approval: Option<String>,
    /// The note of the last approval or rejection.
    pub approval_note: Option<String>,
    /// The user who approved or rejected it; `null` for an API token.
    pub approval_by: Option<Uuid>,
    pub approval_at: Option<DateTime<FixedOffset>>,
    /// How the post repeats (`PUT /posts/{id}/repeat`), else `null`. When the post is taken
    /// to publish, the next copy is scheduled with the rule and this post's becomes `null`.
    pub repeat: Option<Repeat>,
    /// The accounts chosen for the post; `null` for every account of its platform in its set.
    pub account_ids: Option<Vec<Uuid>>,
    pub created_at: DateTime<FixedOffset>,
    pub updated_at: DateTime<FixedOffset>,
    pub targets: Vec<Target>,
    /// The accounts the post goes to, each with its target's status. Targets are created when
    /// the post publishes, so until then a `draft`, `scheduled` or `queued` post lists the
    /// accounts of its platform in its set today, with `target_id` null and status `pending`.
    pub accounts: Vec<PostAccount>,
    /// The lists the post is in, with its position (its "Part N") in each.
    pub lists: Vec<ListRef>,
    /// The team's labels on the post, by name (`GET /labels`).
    pub labels: Vec<Label>,
    /// What the client said on a review link, while it still matches the post:
    /// `null` when no link was answered or the post was edited since. Advice, not an approval.
    pub client_review: Option<crate::http::resources::review::ClientReview>,
    /// Why a `draft`, `scheduled` or `queued` post would fail to send its video from Google
    /// Drive, said before its time: the team's connection was removed or is another account's
    /// (`source_disconnected`), or Google refused it (`source_broken`). Empty when none, and for
    /// a post that is over.
    pub media_warnings: Vec<crate::services::team_drive::MediaWarning>,
}

/// One account a post goes (or went) to.
#[derive(Serialize, ToSchema)]
pub struct PostAccount {
    /// The connection (`GET /connections`); `null` once a target's account was disconnected.
    pub social_account_id: Option<Uuid>,
    /// The account's platform, e.g. `facebook`.
    pub provider: String,
    pub handle: Option<String>,
    pub display_name: Option<String>,
    /// The post's target on this account; `null` until the post publishes.
    pub target_id: Option<Uuid>,
    /// The target's status (see `Target`); `pending` before it has one.
    pub status: String,
}

/// One account a post went (or is going) to.
#[derive(Serialize, ToSchema)]
pub struct Target {
    pub id: Uuid,
    /// `null` once the account was disconnected.
    pub social_account_id: Option<Uuid>,
    /// `pending`, `publishing`, `published`, `failed` or `deleted`.
    pub status: String,
    /// The platform's id, e.g. a Bluesky `at://` URI.
    pub remote_id: Option<String>,
    /// The public link to the post.
    pub remote_url: Option<String>,
    pub error: Option<String>,
    pub published_at: Option<DateTime<FixedOffset>>,
    /// The thread posts published so far, in order; a failed target names the one that did
    /// not go out.
    pub parts: Vec<TargetPart>,
    /// The first comment: `null` when not tried (or the post has none), `posting`, `posted`
    /// or `failed`. A failed comment never fails the post and is not retried.
    pub comment_status: Option<String>,
    /// The platform's id of the comment once `posted`.
    pub comment_id: Option<String>,
    /// Why the comment failed.
    pub comment_error: Option<String>,
    /// Why the cover could not be set on the published video; a warning, the post is up.
    pub cover_error: Option<String>,
    /// Why the images' alt text was not sent to this account's network; the post went out
    /// without it.
    pub alt_error: Option<String>,
    /// The network kept the published post more private than the post asked (YouTube private,
    /// TikTok only me), and why.
    pub visibility_note: Option<String>,
    /// How this account shared the post the text mentions (`{{post:<number>}}`): `quote` beside
    /// its own words or media, `repost` alone (`remote_url` is then the reposted post's, and a
    /// take down undoes the repost only). A LinkedIn reshare is `quote`, with or without words.
    /// `null` when it mentions none, it was left out, or its link was added to the text
    /// (Facebook, Telegram).
    pub share: Option<String>,
    /// The target was sent again by itself after an error that certainly posted nothing (a rate
    /// limit, or the platform out of reach): up to four times, 5, 15, 60 and 180 minutes after
    /// the try before. A waiting retry is `pending` with that error.
    pub retried: bool,
    /// When the waiting retry is due: set only while the target is `pending` for it, `null`
    /// once the retry has run (or there is none).
    pub retry_at: Option<DateTime<FixedOffset>>,
    /// The post's counts on the platform, read every hour for two days and twice a day up to
    /// 30 days; `null` before the first read and on platforms that give none (`GET /analytics`).
    pub metrics: Option<Metrics>,
    /// Why the last read of the counts was refused: `denied` when the account was connected
    /// without the permission for them, `reconnect` when its access ended. `null` when it was not.
    pub stats_error: Option<String>,
}

/// What the platform counts on a published post (the root post of a thread). A number the
/// platform does not give, or hides, is `null`.
#[derive(Serialize, ToSchema)]
pub struct Metrics {
    pub likes: Option<i64>,
    pub comments: Option<i64>,
    pub shares: Option<i64>,
    pub views: Option<i64>,
    /// When the platform was last asked; a failed read keeps the numbers of the one before.
    pub fetched_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct DecidedPosts {
    /// The group's posts the call approved or rejected.
    pub posts: Vec<Post>,
}

/// One platform's post in a validate-only report, or a platform `on_invalid: "skip"` left out.
#[derive(Serialize, ToSchema)]
pub struct PlatformReport {
    pub platform: String,
    /// The accounts of the platform in the set, which the post would go to. None is not a
    /// problem here, as a create does not refuse it either: the post would fail when it publishes.
    pub account_ids: Vec<Uuid>,
    pub ok: bool,
    /// Everything wrong with this platform's post, in the order a create checks: the first is
    /// the one a create answers.
    pub problems: Vec<Problem>,
}

/// The answer of a create with `?validate_only=true`: what the create would refuse, with
/// nothing created.
#[derive(Serialize, ToSchema)]
pub struct Validation {
    /// Whether the same request without `validate_only` would create every post.
    pub ok: bool,
    /// One entry per platform of the group (one for `POST /posts`), in order.
    pub platforms: Vec<PlatformReport>,
    /// Problems of the request as a whole (`invalid_set`, `no_accounts`, `invalid_override`,
    /// `too_many_posts`, a list's `not_found`, `invalid_position` or `invalid_set`). An
    /// `invalid_set` or `no_accounts` leaves `platforms` empty: there is nothing to check
    /// against.
    pub problems: Vec<Problem>,
}

/// `201` of `POST /post-groups`.
#[derive(Serialize, ToSchema)]
pub struct CreatedGroup {
    #[serde(flatten)]
    pub group: PostGroup,
    /// The platforms `on_invalid: "skip"` left out, each with its problems; empty otherwise.
    pub skipped: Vec<PlatformReport>,
}

/// A failed target a retry left alone because it may already have posted.
#[derive(Clone, Serialize, ToSchema)]
pub struct SkippedTarget {
    pub target_id: Uuid,
    pub post_id: Uuid,
    pub social_account_id: Option<Uuid>,
    /// Always `outcome_unknown`.
    pub reason: String,
    /// What the target failed with, e.g. `Timed out; it may have posted, check the account.`
    pub error: Option<String>,
}

/// `POST /posts/{id}/retry`: the post, queued, and the failed targets left alone.
#[derive(Serialize, ToSchema)]
pub struct PostRetry {
    #[serde(flatten)]
    pub post: Post,
    /// Failed targets that may already have posted (a timeout, a run cut off, a platform that
    /// never said it was done). They were not re-queued: check the account on the platform.
    pub skipped_targets: Vec<SkippedTarget>,
}

/// `POST /post-groups/{group_id}/retry`: the group, queued, and the failed targets left alone.
#[derive(Serialize, ToSchema)]
pub struct GroupRetry {
    #[serde(flatten)]
    pub group: PostGroup,
    /// As in `PostRetry`.
    pub skipped_targets: Vec<SkippedTarget>,
}

#[derive(Serialize, ToSchema)]
pub struct PostGroup {
    pub group_id: Uuid,
    /// One post per platform, in the order they were given.
    pub posts: Vec<Post>,
    /// How many targets the group will have once everything has gone out: one per account of
    /// each post's platform in its set. A post that already has targets counts those, one that
    /// has none yet counts the accounts it will fan out to now. Every target has reported when
    /// that many targets (across `posts`) are `published`, `failed` or `deleted`.
    pub expected_targets: u64,
}

/// What `POST /post-groups/{group_id}/takedown` did to one post of the group.
#[derive(Serialize, ToSchema)]
pub struct TakedownResult {
    pub post_id: Uuid,
    pub platform: String,
    /// `taken_down` (now gone from every account), `already_gone` (taken down before; nothing
    /// was called), `failed` (see `message`) or `not_published` (a draft, scheduled, queued or
    /// failed post has nothing to take down and is left alone: a scheduled or queued one still
    /// goes out unless it is deleted or edited).
    pub state: String,
    /// For `failed`: what stayed up and what to do, e.g. TikTok has no delete call.
    pub message: Option<String>,
}

/// `POST /post-groups/{group_id}/takedown`: the group, and one `results` entry per post.
#[derive(Serialize, ToSchema)]
pub struct GroupTakedown {
    #[serde(flatten)]
    pub group: PostGroup,
    pub results: Vec<TakedownResult>,
}

/// One line of a post's timeline (`GET /posts/{id}/events`).
#[derive(Serialize, ToSchema)]
pub struct PostEvent {
    pub id: Uuid,
    /// One of the kinds `AGENTS.md` lists, e.g. `target_claimed` or `published`.
    pub kind: String,
    /// Our own words or a code, never post text, a URL with a query or a token.
    pub detail: Option<String>,
    /// The target it is about; `null` for an event about the post itself.
    pub target_id: Option<Uuid>,
    pub created_at: DateTime<FixedOffset>,
}

/// A page of a post's timeline, newest first.
#[derive(Serialize, ToSchema)]
pub struct PostEventPage {
    pub events: Vec<PostEvent>,
    /// Pass as `cursor` for the next page, as it is; `null` on the last.
    pub next_cursor: Option<String>,
}

/// A thread post published on one account.
#[derive(Serialize, Deserialize, ToSchema)]
pub struct TargetPart {
    pub remote_id: String,
    pub remote_url: Option<String>,
    pub published_at: Option<DateTime<FixedOffset>>,
}

/// One thing wrong with a post: an entry of a validate-only report or of `skipped`, and (with
/// `code` named `error`, next to `platform`) the `422` of a create. A field the check does not
/// know is left out.
#[derive(Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Problem {
    /// The error code, the one a create's `422` carries as `error`.
    #[serde(alias = "error")]
    pub code: String,
    /// The request field it is in: `platform`, `body`, `media`, `thread`, `first_comment`,
    /// `cover`, `tiktok` or `youtube`. A problem of the request as a whole has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    /// The 1-based thread part it is in; absent for the post itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part: Option<usize>,
    /// The most the platform takes, in the platform's own unit, which `detail` names:
    /// `too_long` (Bluesky graphemes or bytes, X weighted characters, TikTok and Telegram UTF-16 code units,
    /// YouTube title characters or description bytes, else characters), `too_many_images`
    /// (media items), `too_many_parts` (thread parts), `first_comment_too_long` (characters),
    /// `media_too_large` and `cover_too_large` (bytes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
    /// What the post has, in the same unit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual: Option<u64>,
    /// A sentence for a person.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// `tiktok_privacy_not_offered`: the account that is not offered the level.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub social_account_id: Option<Uuid>,
    /// `tiktok_privacy_not_offered`: the levels that account is offered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub privacy_level_options: Option<Vec<String>>,
}

impl From<post::Problem> for Problem {
    fn from(p: post::Problem) -> Self {
        Self {
            code: p.invalid.code().into(),
            field: Some(p.invalid.field().into()),
            part: p.part,
            limit: p.limit,
            actual: p.actual,
            detail: p.detail,
            ..Default::default()
        }
    }
}

//! Posts of the current team: every member writes them. One post per platform (Bluesky,
//! Threads, LinkedIn, Facebook, Instagram, YouTube, X and TikTok today); a post goes to every account of its platform in its social set. Only `draft` and
//! `scheduled` posts change; saving with `scheduled_at` makes one `scheduled`, else `draft`.
//! Posts of a deleted set are hidden (and held back) until the set is restored. Every route
//! takes an API token too (`Actor`); a set token only sees and writes its set's posts. Token
//! writes take an optional `Idempotency-Key` header (see `idempotency`). `POST /post-groups`
//! creates one post per platform in one go, tied by a `group_id`; `POST /posts/{id}/retry` and
//! `POST /post-groups/{group_id}/retry` publish the targets that failed again, and
//! `POST /post-groups/{group_id}/takedown` takes the whole group down.
use std::collections::{BTreeMap, HashMap, HashSet};

use axum::{
    body::{to_bytes, Bytes},
    extract::{rejection::QueryRejection, FromRequestParts, Path, Query, State},
    http::{request::Parts, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, FixedOffset, SecondsFormat, Utc};
use schemars::JsonSchema;
use sea_orm::{
    sea_query::Query as Select, ActiveValue::Set, ColumnTrait, Condition, ConnectionTrait,
    DatabaseConnection, DatabaseTransaction, DbBackend, DbErr, EntityTrait, PaginatorTrait,
    QueryFilter, QueryOrder, QuerySelect, Statement, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use socialreins_core::post;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    api_tokens::{validate_only, Actor, ValidateOnly},
    auth::{internal, Body},
    connections::live_sets,
    idempotency::IDEMPOTENCY,
    library,
    waitlist::{error, Error},
};
use crate::{
    connectors::{meta, pinterest, tiktok, youtube},
    http::handlers::{
        labels::{self, labels_of, Label},
        lists::{self, lists_of, ListRef},
        queue,
    },
    media::Probed,
    metrics,
    models::{
        post_metrics, post_targets, posts, social_account_social_set as membership,
        social_accounts, social_sets, teams,
    },
    publish,
    repeat::Repeat,
    state::AppState,
};

/// The `{id}` of a post route: the post's `id` (a UUID) or its `number` (plain digits). A
/// number that names no post becomes the nil UUID, so the handler answers its usual `404`; the
/// handler also looks the post up in the caller's team, so another team's number is a `404`.
pub struct PostId(pub Uuid);

pub(crate) const ID_PARAM: &str = "The post's `id` (UUID) or its `number`.";

impl FromRequestParts<AppState> for PostId {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, app: &AppState) -> Result<Self, Response> {
        let Path(raw) = Path::<String>::from_request_parts(parts, app)
            .await
            .map_err(IntoResponse::into_response)?;
        let r = if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
            PostRef::Number(raw.parse().unwrap_or(0))
        } else {
            PostRef::Id(Uuid::parse_str(&raw).map_err(|_| not_found())?)
        };
        r.resolve(&app.db)
            .await
            .map(Self)
            .map_err(|e| internal(e, "post number lookup"))
    }
}

/// A post named by its `id` (a UUID string) or its `number` (an integer), as the MCP tools take it.
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum PostRef {
    Id(Uuid),
    Number(i64),
    /// A number sent as text, which some MCP clients do.
    Text(String),
}

impl PostRef {
    /// The post's id; the nil UUID for a number that names no post (the caller's team check
    /// then answers `404`).
    pub async fn resolve(self, db: &impl ConnectionTrait) -> Result<Uuid, DbErr> {
        let n = match self {
            Self::Id(id) => return Ok(id),
            Self::Number(n) => n,
            Self::Text(t) => t.trim().parse().unwrap_or(0),
        };
        Ok(posts::Entity::find()
            .select_only()
            .column(posts::Column::Id)
            .filter(posts::Column::Number.eq(n))
            .into_tuple::<Uuid>()
            .one(db)
            .await?
            .unwrap_or_default())
    }
}

/// Most posts a team has that still need something done (a draft, a scheduled or queued post, a
/// failed one a person can retry or delete), counted once per post: a post group of five
/// platforms is one. Published and taken-down posts are history and do not count (what a team
/// publishes in a day is limited by `PUBLISHES_PER_DAY`, so history grows slowly). At the cap a
/// repeat rule makes no copy. Also the most posts one list call returns.
pub(crate) const MAX_POSTS: u64 = 2000;

/// The statuses of a post that count against `MAX_POSTS`.
const LIVE_STATUSES: &str = "'draft', 'scheduled', 'queued', 'failed'";

/// How many posts of `team` count against `MAX_POSTS`, a group counting once; `besides` is a
/// group to leave out (the one being created, whose other posts are already stored).
pub(crate) async fn live_posts(
    db: &impl ConnectionTrait,
    team: Uuid,
    besides: Option<Uuid>,
) -> Result<u64, DbErr> {
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        format!(
            "SELECT count(DISTINCT COALESCE(group_id, id)) AS n FROM posts WHERE team_id = $1 \
             AND status IN ({LIVE_STATUSES}) \
             AND COALESCE(group_id, id) <> COALESCE($2::uuid, '00000000-0000-0000-0000-000000000000')"
        ),
        [team.into(), besides.into()],
    );
    let n: i64 = match db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "n")?,
        None => 0,
    };
    Ok(n as u64)
}

/// Most posts of a team that carry a repeat rule.
const MAX_REPEATS: u64 = 200;
const APPROVALS: [&str; 3] = ["pending", "approved", "rejected"];
const MAX_NOTE_CHARS: usize = 500;
const STATUSES: [&str; 6] = [
    "draft",
    "scheduled",
    "queued",
    "published",
    "failed",
    "deleted",
];

#[derive(Serialize, ToSchema)]
pub struct Post {
    pub id: Uuid,
    /// The post's number, unique over every team: the address web pages use. Every `{id}` of a
    /// post route takes it as well as `id`.
    pub number: i64,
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
    pub utm: Option<crate::utm::Template>,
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
    /// What the client said on a review link (decision 0032), while it still matches the post:
    /// `null` when no link was answered or the post was edited since. Advice, not an approval.
    pub client_review: Option<crate::http::handlers::review::ClientReview>,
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
    /// The target was sent again once by itself, about 5 minutes after an error that certainly
    /// posted nothing (a rate limit, or the platform out of reach). A waiting retry is `pending`
    /// with that error.
    pub retried: bool,
    /// When the waiting retry is due: set only while the target is `pending` for it, `null`
    /// once the retry has run (or there is none).
    pub retry_at: Option<DateTime<FixedOffset>>,
    /// The post's counts on the platform, read every hour for two days and twice a day up to
    /// 30 days; `null` before the first read and on platforms that give none (`GET /analytics`).
    pub metrics: Option<Metrics>,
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

/// One follow-up post of a thread.
#[derive(Clone, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct ThreadPart {
    /// The same limits as a post's body.
    #[serde(default)]
    pub body: String,
    /// The same limits as a post's media.
    #[serde(default)]
    pub media: Vec<String>,
    /// The same as a post's `media_alt`. Empty (or absent) on an update keeps the alt texts the
    /// post has for the same links; send a list of empty strings to clear them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub media_alt: Vec<String>,
}

/// A thread post published on one account.
#[derive(Serialize, Deserialize, ToSchema)]
pub struct TargetPart {
    pub remote_id: String,
    pub remote_url: Option<String>,
    pub published_at: Option<DateTime<FixedOffset>>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct PostInput {
    /// A live set of the current team. Required, except with a set token, where absent means
    /// the token's set and any other set is `invalid_set`.
    pub social_set_id: Option<Uuid>,
    /// `bluesky`, `threads`, `linkedin`, `facebook`, `instagram`, `youtube`, `x`, `tiktok`, `pinterest`, `telegram` or `mastodon` (the platforms that publish today).
    /// A post goes to every account of its platform in its set (one target each), unless
    /// `account_ids` picks some.
    pub platform: String,
    /// The accounts to post to: ids of the team's accounts of `platform` in the set
    /// (`GET /connections`). `null` or `[]`: every one, including an account added to the set
    /// later. Absent: every one on a create, and unchanged on an update (not checked again, so
    /// an account gone since stays and fails at publish). An id that is not such
    /// an account is `422 invalid_accounts` (`field: "account_ids"`, `social_account_id` the
    /// first bad one). An account that leaves the set or is disconnected before the post goes
    /// out gets a `failed` target saying so.
    #[serde(default, deserialize_with = "super::teams::present")]
    #[schema(value_type = Option<Vec<Uuid>>)]
    #[schemars(with = "Option<Vec<Uuid>>")]
    pub account_ids: Option<Option<Vec<Uuid>>>,
    /// At most 300 graphemes on Bluesky, 500 characters on Threads (an emoji counts its UTF-8 bytes, 4 for most), 3000 on LinkedIn, 63206 on Facebook, 2200 on
    /// Instagram, 280 on X as X counts them (a link is 23, a CJK character or emoji 2; 25,000 when every X account of the set has a paid X plan, its connection's `long_posts`). On YouTube the first line is the video's title (required, at most 100 characters)
    /// and the rest its description (at most 5000 bytes); neither may hold `<` or `>`
    /// (`invalid_text`). On TikTok at most 2200 characters, the video's caption.
    /// On Telegram (`telegram`, a channel or group through the team's bot) at most 4096
    /// characters as UTF-16 code units, sent as plain text; with media it is the caption, and
    /// one over 1024 goes out as a message of its own, a reply to the media.
    #[serde(default)]
    pub body: String,
    /// A PDF is a LinkedIn document: it must be the post's only media item, and the file's bytes
    /// decide (not the URL's extension). LinkedIn shows it as a swipeable document titled by the
    /// body's first non-empty line (at most 100 characters, else `Document`), and refuses files
    /// over 300 pages with its own reason on the target. Any other platform fails the target
    /// (`Image N is a PDF...`) before posting, and a PDF next to other media fails it too. At most
    /// 100 MB.
    ///
    /// Public `https://` media URLs: on Bluesky at most 4 images (JPEG, PNG, WebP or GIF; a
    /// GIF at most 1 MB), on Threads at most 20 JPEG or PNG images or MP4 or MOV videos, on LinkedIn at most 20 JPEG, PNG or GIF images or one MP4 video, on Facebook at most
    /// 10 JPEG, PNG or GIF images or one MP4 or MOV video (a Reel), on Instagram 1 to 20 JPEG
    /// images or MP4 or MOV videos (`media_required` without one), on YouTube exactly one MP4 or
    /// MOV video (`media_required` without one), on X at most 4 JPEG, PNG or WebP images, or one
    /// GIF, or one MP4 or MOV video, on TikTok one MP4 or MOV video or 1 to 35 JPEG or WebP
    /// photos (`media_required` without one), on Telegram at most 10 JPEG, PNG or WebP photos
    /// and MP4 videos together (one alone, or an album of 2 to 10), a photo at most 10 MB (a
    /// larger still one is re-encoded to fit) and a video at most 50 MB.
    ///
    /// Each file is probed when the post is saved (its first bytes and size): a type the
    /// platform does not take is `media_type_not_supported`, a video (or PDF, or GIF on X) next
    /// to other media where the platform takes it alone `mixed_media`, a file over a limit
    /// `media_too_large`, each `422 {"error", "platform", "detail"}`. A JPEG, PNG or WebP over
    /// Bluesky's 1 MB or X's 5 MB is not refused: publishing re-encodes it as a JPEG that fits (upright, its colour profile kept). An animated WebP or PNG over that limit is refused like a GIF, since it would lose its animation. A file no probe could
    /// answer for is not refused; publishing checks it.
    #[serde(default)]
    pub media: Vec<String>,
    /// Alt text for each image, in the order of `media`: at most 1000 characters each (trimmed,
    /// no control characters; `invalid_alt_text`, `alt_text_too_long` on `media_alt`) and no more
    /// items than `media` (a shorter list leaves the last images without). Sent to Bluesky, X,
    /// Threads, Instagram and LinkedIn with the images; Facebook, TikTok, YouTube and Telegram have none,
    /// and a video's is ignored. A network that refuses it still gets the post, and the target's
    /// `alt_error` says so. Absent on `PUT /posts/{id}`: the alt texts stored for the same links
    /// stay; `[]` clears them.
    pub media_alt: Option<Vec<String>>,
    /// Follow-up posts of a thread (at most 25), each a reply to the one before and checked
    /// like `body` and `media`. Platforms that cannot post threads yet answer
    /// `thread_not_supported`; a bad part answers its 1-based `part` with the error.
    #[serde(default)]
    pub thread: Vec<ThreadPart>,
    /// A comment the account posts on the post right after it is published, e.g. for sources.
    /// Only on Facebook (at most 8000 characters), Instagram (2200), LinkedIn (1250) and
    /// YouTube (10000); other platforms answer `first_comment_not_supported`, and a longer one
    /// `first_comment_too_long`. Blank counts as absent. It is posted once and never retried: a
    /// failed comment leaves the post `published` and shows as the target's `comment_error`.
    /// Taking the post down removes it with the comment.
    pub first_comment: Option<String>,
    /// A cover image for the post's one video (a public https link to a JPEG or PNG, Google
    /// Drive share links included, fetched at publish time like `media`). Only on Instagram
    /// (JPEG, at most 8 MB), Facebook (JPEG or PNG, 10 MB) and YouTube (JPEG or PNG, 2 MB);
    /// other platforms answer `cover_not_supported` (TikTok can only pick a frame), a post
    /// without exactly one media item `cover_needs_one_video`, and a bad link `invalid_cover`.
    /// Blank counts as absent. A cover that cannot be downloaded or is not the right type, or
    /// a media item that is not a video, fails the target before anything is posted. On
    /// Facebook and YouTube the cover is set after the video is live: a refusal (YouTube needs
    /// a verified channel) leaves the post `published` and shows as the target's `cover_error`.
    pub cover: Option<String>,
    /// TikTok's per-post settings, as its Content Sharing Guidelines ask the user to choose
    /// them: the visibility (required, one of the account's `privacy_level_options` from
    /// `GET /connections/{id}/tiktok`, checked live on save: `tiktok_privacy_not_offered`
    /// names the account and carries its options), comments, duets and stitches (all off unless turned on),
    /// the commercial content disclosure and the AI-generated flag. Branded content cannot be
    /// `SELF_ONLY`. Other platforms answer `tiktok_not_supported`; invalid settings answer
    /// `tiktok_privacy_required`, `invalid_tiktok_privacy`, `invalid_tiktok_disclosure`,
    /// `tiktok_disclosure_incomplete` or `tiktok_branded_content_private`. A TikTok post saved
    /// without them (`POST /posts`, `PUT /posts/{id}` or `POST /post-groups`) is `422
    /// tiktok_settings_required`, so an update cannot remove them either. Posts saved before
    /// this rule without settings stay readable and still go out with the most public level
    /// the account is offered and every interaction off.
    pub tiktok: Option<tiktok::Options>,
    /// YouTube's per-post settings: `privacy` is the video's visibility, `private` (the
    /// default, also without `youtube`), `unlisted` or `public`. Other platforms answer
    /// `youtube_not_supported`, another value `invalid_youtube_privacy`. Until Google audits the
    /// API project, YouTube keeps every upload private whatever is chosen.
    pub youtube: Option<youtube::Options>,
    /// Pinterest's per-post settings: `board_id` (one of the account's boards, else its default
    /// board), `title` (at most 100 characters) and `link` (an http or https address of at most
    /// 2048). The post's `body` is the pin's description (at most 800 characters) and its first
    /// image's alt text the pin's (at most 500, cut beyond). Other platforms answer
    /// `pinterest_not_supported`; invalid settings answer `invalid_pinterest_board`,
    /// `pinterest_title_too_long` or `invalid_pinterest_link`; a post with no board anywhere
    /// (none named, and an account of the set without a default board) answers
    /// `pinterest_board_required` with that `social_account_id`.
    pub pinterest: Option<pinterest::Options>,
    /// Instagram's per-post settings: `trial_reel` publishes the Reel as a trial reel, shown
    /// first only to non-followers, with Meta's `graduation_strategy`: `SS_PERFORMANCE`
    /// (Instagram shares it to followers if it performs well) or `MANUAL` (it stays a trial until
    /// shared to followers in the Instagram app; the API cannot do that). Absent or `null` is a
    /// normal post. A trial reel is one video: other media answer `trial_reel_needs_one_video`
    /// (several items on save, an image at publish, before anything goes out). Other platforms
    /// answer `instagram_not_supported`, another value `invalid_trial_reel`.
    pub instagram: Option<meta::InstagramOptions>,
    /// UTM tags for this post's links over its team's template (`utm` of `PATCH /team`): `on`
    /// turns them on or off for this post, and a `source`, `medium` or `campaign` replaces the
    /// team's. When the post publishes, each `http(s)` link in its text, thread and first
    /// comment gets `utm_source` (the network's name unless set), `utm_medium` (`social`) and
    /// `utm_campaign` (else the post's list name), per network. A link that already has a
    /// `utm_` parameter, a shortener's link and anything that is not an http or https link are
    /// left as written, the fragment stays, and text the tags would push over the network's
    /// limit goes out without them. A value no tag can carry is `422 invalid_utm`. Absent or
    /// `null` on an update clears the post's own template.
    pub utm: Option<crate::utm::Template>,
    /// Publish the post's links as short links (`<site>/l/<code>`, 7 characters) that count
    /// clicks: when the post publishes, after any UTM tags, each `http` or `https` link in the
    /// body, the thread parts and the first comment is replaced, one code per post and link (a
    /// post is one network's, so clicks are counted per network). A link that is already a
    /// short link (ours or a known shortener's) and anything that is not an http or https link
    /// are left as written, and the stored text never changes. The length checks count the
    /// short links when the text only fits with them; text that fits as written but not with
    /// short links goes out as written. Absent on a new post: the team's `short_links` (`PATCH
    /// /team`); absent on an edit: the post keeps the setting it has.
    pub short_links: Option<bool>,
    /// When to publish. Set: `scheduled`; absent or `null`: `draft`.
    pub scheduled_at: Option<DateTime<FixedOffset>>,
    /// `true` on a create: schedule the post at the earliest free slot of its set's queue
    /// (`GET /social-sets/{id}/queue`) instead of `scheduled_at`. With `scheduled_at` it is `422
    /// queue_with_scheduled_at`, with no slot `422 queue_empty`, on an update `422
    /// queue_not_supported`.
    #[serde(default)]
    pub queue: bool,
    /// With `queue: true`: take the earliest free slot of this kind, `primary` or `secondary`
    /// (`GET /social-sets/{id}/queue`); absent takes the earliest of either. `422 queue_empty`
    /// when the set has no slot of that kind.
    pub queue_slot: Option<queue::SlotKind>,
    /// A list to put the post in (moving it there when it already is).
    pub list_id: Option<Uuid>,
    /// With `list_id`: the 1-based position; absent appends.
    pub position: Option<i32>,
    /// The labels of the post (`GET /labels`): up to 10 of the team's, each once. `[]` or
    /// absent on a create: none. Absent on an update keeps the post's labels; `[]` takes them
    /// off. Not a rule of any network: a label never changes how the post publishes. Another
    /// team's label, or one that does not exist, is `422 invalid_labels`.
    pub label_ids: Option<Vec<Uuid>>,
}

#[derive(Deserialize, IntoParams, JsonSchema)]
pub struct PostQuery {
    /// The posts of one set; the default set, which holds every account, gives every set's.
    pub social_set_id: Option<Uuid>,
    /// One of the post statuses.
    pub status: Option<String>,
    /// `scheduled_at` at or after this time (drafts without a time drop out).
    pub from: Option<DateTime<FixedOffset>>,
    /// `scheduled_at` before this time.
    pub to: Option<DateTime<FixedOffset>>,
    /// The posts of one post group.
    pub group_id: Option<Uuid>,
    /// `pending`, `approved` or `rejected`.
    pub approval: Option<String>,
    /// `true`: only posts with a repeat rule; `false`: only posts without one.
    pub repeat: Option<bool>,
    /// Only the posts that carry this label (`GET /labels`).
    pub label_id: Option<Uuid>,
    /// At most this many posts, 1 to 2000 (the default).
    pub limit: Option<u64>,
    /// `asc` (default): by `scheduled_at`, soonest first, unscheduled last. `desc`: the reverse, so
    /// the newest come first and `limit` keeps them.
    pub order: Option<String>,
}

/// The body of an approve or reject call; the body itself is optional.
#[derive(Default, Deserialize, ToSchema, JsonSchema)]
pub struct Decision {
    /// A note for the author: trimmed, at most 500 characters, blank is none.
    pub note: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct DecidedPosts {
    /// The group's posts the call approved or rejected.
    pub posts: Vec<Post>,
}

#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct PostGroupInput {
    /// As in `POST /posts`.
    pub social_set_id: Option<Uuid>,
    /// The platforms to post to, one post each, each going to every account of that platform
    /// in the set (one target per account). Absent: every platform brain publishes to with a
    /// connected account in the set (`422 no_accounts` when there is none), which includes
    /// TikTok, so then `tiktok` is required too.
    pub platforms: Option<Vec<String>>,
    /// The accounts to post to, of any platform: each post gets those of its platform, and a post
    /// of a platform none of them is on goes to every account of it (`account_ids: null`).
    /// Absent, `null` or `[]`: every account of each platform. With it and no `platforms`, the
    /// platforms are those of these accounts. An id that is not the team's account in the set is
    /// `422 invalid_accounts`.
    pub account_ids: Option<Vec<Uuid>>,
    /// Each post's body, unless its override has one.
    #[serde(default)]
    pub body: String,
    /// Each post's media, unless its override has some.
    #[serde(default)]
    pub media: Vec<String>,
    /// Each post's alt texts, as in `POST /posts`, unless its override has media or alt texts.
    pub media_alt: Option<Vec<String>>,
    /// Each post's thread, unless its override has one.
    #[serde(default)]
    pub thread: Vec<ThreadPart>,
    /// Each post's first comment, unless its override has one (`""` for none). Platforms that
    /// cannot post one answer `first_comment_not_supported` unless they override it with `""`.
    /// Without `platforms` the group covers every connected platform, so a group with a
    /// `first_comment` fails with `first_comment_not_supported` naming the first platform that
    /// cannot take it (Bluesky, Threads, TikTok, X): pass `platforms`.
    pub first_comment: Option<String>,
    /// Each post's cover, unless its override has one (`""` for none). Platforms without a
    /// cover answer `cover_not_supported` unless they override it with `""`, so pass
    /// `platforms` or override.
    pub cover: Option<String>,
    /// The TikTok post's settings, unless its override has some. Other platforms get none. A
    /// group with a TikTok post and no `tiktok.privacy_level` (here or in the override) is
    /// `422 {"error":"tiktok_settings_required","platform":"tiktok"}`: the visibility has no
    /// default, and brain never picks the most public one for you.
    pub tiktok: Option<tiktok::Options>,
    /// The YouTube post's settings, unless its override has some. Other platforms get none.
    /// Without them the video is private.
    pub youtube: Option<youtube::Options>,
    /// The Pinterest post's settings, unless its override has some. Other platforms get none.
    pub pinterest: Option<pinterest::Options>,
    /// The Instagram post's settings, unless its override has some. Other platforms get none.
    pub instagram: Option<meta::InstagramOptions>,
    /// As in `POST /posts`, for every post unless its override has one.
    pub utm: Option<crate::utm::Template>,
    /// As in `POST /posts`, for every post unless its override has one.
    pub short_links: Option<bool>,
    /// As in `POST /posts`, for every post.
    pub label_ids: Option<Vec<Uuid>>,
    /// As in `POST /posts`, for every post.
    pub scheduled_at: Option<DateTime<FixedOffset>>,
    /// As in `POST /posts`: the group takes one slot, every post its time.
    #[serde(default)]
    pub queue: bool,
    /// As in `POST /posts`: the kind of slot the group takes.
    pub queue_slot: Option<queue::SlotKind>,
    /// A list to put every post in, in platform order.
    pub list_id: Option<Uuid>,
    /// With `list_id`: the first post's 1-based position, the others right after; absent
    /// appends.
    pub position: Option<i32>,
    /// Per-platform body or media; a platform outside the group is `422 invalid_override`.
    #[serde(default)]
    pub overrides: BTreeMap<String, Override>,
    /// What an invalid post does to the group: `refuse` (the default) creates nothing, `skip`
    /// leaves that platform out, creates the rest and lists it in `skipped`. When every
    /// platform is invalid, and for a problem of the group itself (`invalid_set`,
    /// `no_accounts`, `invalid_override`, the list, the post cap), `skip` refuses like `refuse`.
    #[serde(default)]
    pub on_invalid: OnInvalid,
}

/// `PostGroupInput.on_invalid`.
#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, ToSchema, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum OnInvalid {
    #[default]
    Refuse,
    Skip,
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

/// One platform's own body, media, thread or first comment in a post group.
#[derive(Deserialize, ToSchema, JsonSchema)]
pub struct Override {
    pub body: Option<String>,
    pub media: Option<Vec<String>>,
    /// With `media`, that media's alt texts; without them, none.
    pub media_alt: Option<Vec<String>>,
    pub thread: Option<Vec<ThreadPart>>,
    pub first_comment: Option<String>,
    pub cover: Option<String>,
    pub tiktok: Option<tiktok::Options>,
    pub youtube: Option<youtube::Options>,
    pub pinterest: Option<pinterest::Options>,
    pub instagram: Option<meta::InstagramOptions>,
    pub utm: Option<crate::utm::Template>,
    pub short_links: Option<bool>,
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

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn not_found() -> Response {
    reply(StatusCode::NOT_FOUND, "not_found")
}

fn editable(status: &str) -> bool {
    status == "draft" || status == "scheduled"
}

async fn targets_of(
    db: &impl ConnectionTrait,
    posts: &[Uuid],
) -> Result<HashMap<Uuid, Vec<Target>>, DbErr> {
    let rows = post_targets::Entity::find()
        .filter(post_targets::Column::PostId.is_in(posts.iter().copied()))
        .order_by_asc(post_targets::Column::CreatedAt)
        .order_by_asc(post_targets::Column::Id)
        .all(db)
        .await?;
    let mut metrics: HashMap<Uuid, post_metrics::Model> = post_metrics::Entity::find()
        .filter(post_metrics::Column::PostId.is_in(posts.iter().copied()))
        .all(db)
        .await?
        .into_iter()
        .map(|m| (m.target_id, m))
        .collect();
    let mut map: HashMap<Uuid, Vec<Target>> = HashMap::new();
    for t in rows {
        let read = metrics.remove(&t.id).filter(|m| {
            [m.likes, m.comments, m.shares, m.views]
                .iter()
                .any(Option::is_some)
        });
        map.entry(t.post_id).or_default().push(Target {
            id: t.id,
            social_account_id: t.social_account_id,
            retry_at: t.retry_at.filter(|_| t.status == "pending"),
            status: t.status,
            remote_id: t.remote_id,
            remote_url: t.remote_url,
            error: t.error,
            published_at: t.published_at,
            parts: serde_json::from_value(t.parts).unwrap_or_default(),
            comment_status: t.comment_status,
            comment_id: t.comment_id,
            comment_error: t.comment_error,
            cover_error: t.cover_error,
            alt_error: t.alt_error,
            visibility_note: t.visibility_note,
            retried: t.retried,
            metrics: read.map(|m| Metrics {
                likes: m.likes,
                comments: m.comments,
                shares: m.shares,
                views: m.views,
                fetched_at: m.fetched_at,
            }),
        });
    }
    Ok(map)
}

fn post_json(
    p: posts::Model,
    targets: Vec<Target>,
    accounts: Vec<PostAccount>,
    lists: Vec<ListRef>,
    labels: Vec<Label>,
    client_review: Option<crate::http::handlers::review::ClientReview>,
    clicks: Option<i64>,
) -> Post {
    Post {
        id: p.id,
        number: p.number,
        social_set_id: p.social_set_id,
        platform: p.platform,
        body: p.body,
        media: serde_json::from_value(p.media).unwrap_or_default(),
        media_alt: p
            .media_alt
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default(),
        thread: serde_json::from_value(p.thread).unwrap_or_default(),
        first_comment: p.first_comment,
        cover: p.cover,
        tiktok: p.tiktok.and_then(|v| serde_json::from_value(v).ok()),
        youtube: p.youtube.and_then(|v| serde_json::from_value(v).ok()),
        pinterest: p.pinterest.and_then(|v| serde_json::from_value(v).ok()),
        instagram: p.instagram.and_then(|v| serde_json::from_value(v).ok()),
        utm: crate::utm::Template::stored(p.utm.as_ref()),
        short_links: p.short_links.unwrap_or(false),
        clicks,
        status: p.status,
        scheduled_at: p.scheduled_at,
        published_at: p.published_at,
        error: p.error,
        created_by: p.created_by,
        group_id: p.group_id,
        approval: p.approval,
        approval_note: p.approval_note,
        approval_by: p.approval_by,
        approval_at: p.approval_at,
        repeat: p.repeat.and_then(|v| serde_json::from_value(v).ok()),
        account_ids: p.account_ids.and_then(|v| serde_json::from_value(v).ok()),
        created_at: p.created_at,
        updated_at: p.updated_at,
        targets,
        accounts,
        lists,
        labels,
        client_review,
    }
}

/// The accounts of each post in `rows`: its targets' once fanned out, else the accounts of its
/// platform in its set, as `publish` would fan it out now (none for a post that ended without).
async fn accounts_of(
    db: &impl ConnectionTrait,
    team: Uuid,
    rows: &[posts::Model],
    targets: &HashMap<Uuid, Vec<Target>>,
) -> Result<HashMap<Uuid, Vec<PostAccount>>, DbErr> {
    let planned = |p: &posts::Model| {
        !p.fanned_out && matches!(p.status.as_str(), "draft" | "scheduled" | "queued")
    };
    let sets: HashSet<Uuid> = rows
        .iter()
        .filter(|p| planned(p))
        .map(|p| p.social_set_id)
        .collect();
    let mut members = if sets.is_empty() {
        Vec::new()
    } else {
        membership::Entity::find()
            .filter(membership::Column::SocialSetId.is_in(sets))
            .all(db)
            .await?
    };
    members.sort_by_key(|m| m.social_account_id);
    let ids: HashSet<Uuid> = members
        .iter()
        .map(|m| m.social_account_id)
        .chain(
            targets
                .values()
                .flatten()
                .filter_map(|t| t.social_account_id),
        )
        .collect();
    let found = if ids.is_empty() {
        Vec::new()
    } else {
        social_accounts::Entity::find()
            .filter(social_accounts::Column::Id.is_in(ids))
            .filter(social_accounts::Column::TeamId.eq(team))
            .all(db)
            .await?
    };
    let by_id: HashMap<Uuid, social_accounts::Model> =
        found.into_iter().map(|s| (s.id, s)).collect();
    let entry = |platform: &str, id: Option<Uuid>, target_id, status: &str| {
        let s = id.and_then(|i| by_id.get(&i));
        PostAccount {
            social_account_id: id,
            provider: s.map_or(platform, |s| s.provider.as_str()).to_owned(),
            handle: s.and_then(|s| s.handle.clone()),
            display_name: s.and_then(|s| s.display_name.clone()),
            target_id,
            status: status.to_owned(),
        }
    };
    let mut map = HashMap::new();
    for p in rows {
        let list: Vec<PostAccount> = if p.fanned_out {
            targets
                .get(&p.id)
                .into_iter()
                .flatten()
                .map(|t| entry(&p.platform, t.social_account_id, Some(t.id), &t.status))
                .collect()
        } else if planned(p) {
            let chosen: Option<Vec<Uuid>> = p
                .account_ids
                .clone()
                .and_then(|v| serde_json::from_value(v).ok());
            members
                .iter()
                .filter(|m| m.social_set_id == p.social_set_id)
                .filter(|m| {
                    chosen
                        .as_ref()
                        .is_none_or(|c| c.contains(&m.social_account_id))
                })
                .filter(|m| {
                    by_id
                        .get(&m.social_account_id)
                        .is_some_and(|s| s.provider == p.platform)
                })
                .map(|m| entry(&p.platform, Some(m.social_account_id), None, "pending"))
                .collect()
        } else {
            Vec::new()
        };
        map.insert(p.id, list);
    }
    Ok(map)
}

/// The JSON of `rows`, in order, with their targets and lists batched.
pub(crate) async fn posts_json(
    db: &impl ConnectionTrait,
    a: &Actor,
    rows: Vec<posts::Model>,
) -> Result<Vec<Post>, DbErr> {
    let ids: Vec<Uuid> = rows.iter().map(|p| p.id).collect();
    let mut targets = targets_of(db, &ids).await?;
    let mut accounts = accounts_of(db, a.team.id, &rows, &targets).await?;
    let mut in_lists = lists_of(db, a, &ids).await?;
    let mut labelled = labels_of(db, &ids).await?;
    let mut reviewed = crate::http::handlers::review::reviews_of(db, &ids).await?;
    let clicked = crate::short_links::clicks_of(db, &ids).await?;
    Ok(rows
        .into_iter()
        .map(|p| {
            let t = targets.remove(&p.id).unwrap_or_default();
            let c = accounts.remove(&p.id).unwrap_or_default();
            let l = in_lists.remove(&p.id).unwrap_or_default();
            let b = labelled.remove(&p.id).unwrap_or_default();
            let r = reviewed.remove(&p.id);
            let n = clicked.get(&p.id).copied();
            post_json(p, t, c, l, b, r, n)
        })
        .collect())
}

pub(crate) async fn one_json(
    db: &impl ConnectionTrait,
    a: &Actor,
    p: posts::Model,
) -> Result<Post, DbErr> {
    let mut one = posts_json(db, a, vec![p]).await?;
    Ok(one.remove(0))
}

/// Posts a set token may touch: its set's. Re-checked in writes, so a concurrent move of the
/// post to another set cannot widen the token's reach.
fn in_scope(a: &Actor) -> Condition {
    match a.set_id() {
        Some(set) => Condition::all().add(posts::Column::SocialSetId.eq(set)),
        None => Condition::all(),
    }
}

/// The caller's post `id`, unless its set is deleted or outside a set token's set.
pub(crate) async fn find(
    db: &impl ConnectionTrait,
    a: &Actor,
    id: Uuid,
) -> Result<Option<posts::Model>, DbErr> {
    let sel = posts::Entity::find_by_id(id)
        .filter(posts::Column::TeamId.eq(a.team.id))
        .filter(posts::Column::SocialSetId.in_subquery(live_sets()));
    sel.filter(in_scope(a)).one(db).await
}

/// The `422` of a problem: `{"error", "platform"}` and what the check knew of `field`, `part`,
/// `limit`, `actual` and `detail`.
fn refusal(platform: &str, p: &Problem) -> Response {
    let mut v = serde_json::json!(p);
    if let Some(o) = v.as_object_mut() {
        if let Some(code) = o.remove("code") {
            o.insert("error".into(), code);
        }
        o.insert("platform".into(), platform.into());
    }
    (StatusCode::UNPROCESSABLE_ENTITY, Json(v)).into_response()
}

/// A refusal as a problem: its `error` as the `code`, with what else it says.
async fn as_problem(res: Response) -> Problem {
    let body = to_bytes(res.into_body(), usize::MAX).await.ok();
    body.and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| Problem {
            code: "internal".into(),
            ..Default::default()
        })
}

/// Every problem of a post that its own rules find (`socialreins_core::post`, no calls), in the
/// order a save checks them: the first is what a save answers.
///
/// `base` is where short links live (`AppState::short_link_base`): a post saved with
/// `short_links` on is measured with them wherever its text only fits that way
/// (`short_links::measured`), since that is the text that goes out.
fn rule_problems(input: &PostInput, base: &str) -> Vec<Problem> {
    let platform = input.platform.as_str();
    let base = (input.short_links == Some(true)).then_some(base);
    let body = crate::short_links::measured(platform, &input.body, base);
    let mut found = post::check(platform, &body, &input.media);
    let unknown = |p: &post::Problem| p.invalid == post::Invalid::UnsupportedPlatform;
    if !found.first().is_some_and(unknown) {
        let bodies: Vec<_> = input
            .thread
            .iter()
            .map(|p| crate::short_links::measured(platform, &p.body, base))
            .collect();
        let parts: Vec<(&str, &[String])> = bodies
            .iter()
            .zip(&input.thread)
            .map(|(b, p)| (b.as_ref(), p.media.as_slice()))
            .collect();
        found.extend(post::check_thread(platform, &parts));
        found.extend(post::check_alt(&input.media, alt_of(input)));
        for (i, p) in input.thread.iter().enumerate() {
            let part = post::check_alt(&p.media, &p.media_alt);
            found.extend(part.into_iter().map(|x| post::Problem {
                part: Some(i + 1),
                ..x
            }));
        }
        let comment = post::first_comment(input.first_comment.as_deref())
            .map(|c| crate::short_links::measured_comment(platform, c, base));
        found.extend(post::check_first_comment(platform, comment.as_deref()));
        let cover = post::cover(input.cover.as_deref());
        let covered = post::validate_cover(platform, cover, &input.media);
        found.extend(covered.err().map(post::Problem::from));
        let choice = input.tiktok.as_ref().map(|t| post::TikTokChoice {
            privacy_level: t.privacy_level.as_deref(),
            commercial_content: t.commercial_content,
            your_brand: t.your_brand,
            branded_content: t.branded_content,
        });
        let tiktok = post::validate_tiktok(platform, choice);
        found.extend(tiktok.err().map(post::Problem::from));
        let privacy = input.youtube.as_ref().map(|y| y.privacy.as_deref());
        let youtube = post::validate_youtube(platform, privacy);
        found.extend(youtube.err().map(post::Problem::from));
        let trial = input.instagram.as_ref().map(|i| i.trial_reel.as_deref());
        let instagram = post::validate_instagram(platform, trial, &input.media);
        found.extend(instagram.err().map(post::Problem::from));
        let choice = input.pinterest.as_ref().map(|p| post::PinterestChoice {
            board_id: p.board_id.as_deref(),
            title: p.title.as_deref(),
            link: p.link.as_deref(),
        });
        found.extend(post::check_pinterest(platform, choice));
    }
    let mut found: Vec<Problem> = found.into_iter().map(Problem::from).collect();
    if let Some(Err(field)) = input.utm.as_ref().map(crate::utm::Template::normal) {
        found.push(Problem {
            code: "invalid_utm".into(),
            field: Some(format!("utm.{field}")),
            ..Default::default()
        });
    }
    // The visibility has no default: brain never posts at the most public level unasked. (Rows
    // saved before this still publish with the auto-picked level, and stay readable.)
    if platform == "tiktok" && input.tiktok.is_none() {
        found.push(Problem {
            code: "tiktok_settings_required".into(),
            field: Some("tiktok".into()),
            ..Default::default()
        });
    }
    found
}

/// Checks a post body for saving: platform rules, then a live set of the team the caller may
/// write to. Answers that set's id.
async fn checked(
    db: &impl ConnectionTrait,
    a: &Actor,
    input: &PostInput,
    base: &str,
) -> Result<Result<Uuid, Response>, DbErr> {
    if let Some(p) = rule_problems(input, base).first() {
        return Ok(Err(refusal(&input.platform, p)));
    }
    let set = match set_for(db, a, input.social_set_id).await? {
        Ok(set) => set,
        Err(res) => return Ok(Err(res)),
    };
    Ok(match account_problem(db, a.team.id, set, input).await? {
        Some(p) => Err(refusal(&input.platform, &p)),
        None => Ok(set),
    })
}

/// What `preflight` looks at of a post, from a request or a saved row.
struct Draft<'a> {
    platform: &'a str,
    body: &'a str,
    media: &'a [String],
    thread: &'a [ThreadPart],
    cover: Option<&'a str>,
    tiktok: Option<&'a tiktok::Options>,
    pinterest: Option<&'a pinterest::Options>,
}

impl<'a> From<&'a PostInput> for Draft<'a> {
    fn from(i: &'a PostInput) -> Self {
        Self {
            platform: &i.platform,
            body: &i.body,
            media: &i.media,
            thread: &i.thread,
            cover: post::cover(i.cover.as_deref()),
            tiktok: i.tiktok.as_ref(),
            pinterest: i.pinterest.as_ref(),
        }
    }
}

/// Longest the TikTok creator info call may take when a post is saved.
const CREATOR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Every URL `preflight` probes for a post: its media, its thread's and its cover.
fn draft_urls(d: &Draft<'_>) -> Vec<String> {
    d.media
        .iter()
        .chain(d.thread.iter().flat_map(|p| &p.media))
        .cloned()
        .chain(d.cover.map(str::to_owned))
        .collect()
}

/// `Media::probe_all` of `urls`, none when there are none.
async fn probe(app: &AppState, urls: &[String]) -> HashMap<String, Probed> {
    if urls.is_empty() {
        HashMap::new()
    } else {
        app.media.probe_all(urls).await
    }
}

/// Every problem in what the probes found of the post's media and cover, by its platform's
/// rules: the post's media, each thread part's, then the cover. `cap` is the configured
/// video cap (`Media::max_bytes`), so a video over it is refused here, not at publish.
fn media_problems(d: &Draft<'_>, probed: &HashMap<String, Probed>, cap: u64) -> Vec<Problem> {
    let fact = |u: &str| {
        probed.get(u).map(|p| post::MediaFact {
            content_type: p.content_type,
            size: p.size,
            animated: p.animated,
        })
    };
    let facts = |m: &[String]| m.iter().map(|u| fact(u)).collect::<Vec<_>>();
    let mut found = post::check_media_facts_within(d.platform, &facts(d.media), cap);
    for (i, p) in d.thread.iter().enumerate() {
        let part = post::check_media_facts_within(d.platform, &facts(&p.media), cap);
        found.extend(part.into_iter().map(|x| post::Problem {
            part: Some(i + 1),
            ..x
        }));
    }
    if let Some(cover) = d.cover {
        let video = d.media.first().and_then(|u| fact(u));
        found.extend(post::check_cover_facts(d.platform, fact(cover), video));
    }
    found.into_iter().map(Problem::from).collect()
}

/// The TikTok level `preflight` checks: a TikTok post's chosen one.
fn tiktok_level<'a>(d: &Draft<'a>) -> Option<&'a str> {
    d.tiktok
        .and_then(|t| t.privacy_level.as_deref())
        .filter(|_| d.platform == "tiktok")
}

/// The checks that need a call out, so they run outside any transaction, after the request's
/// own rules passed: each media file and the cover, probed for type and size
/// (`Media::probe_all`), and a TikTok post's privacy level against what the TikTok accounts of
/// `set` are offered now (only the accounts in `only` when given: a retry's failed ones). Only a
/// definite violation answers (`refusal`); a probe or TikTok call that gets no answer passes,
/// and publishing checks again.
async fn preflight(
    app: &AppState,
    a: &Actor,
    set: Uuid,
    d: Draft<'_>,
    only: Option<&[Uuid]>,
) -> Result<Option<Response>, DbErr> {
    let probed = probe(app, &draft_urls(&d)).await;
    if let Some(p) = media_problems(&d, &probed, app.media.max_bytes as u64).first() {
        return Ok(Some(refusal(d.platform, p)));
    }
    if let Some(p) = x_short(app, a, set, &d, only).await? {
        return Ok(Some(refusal("x", &p)));
    }
    if let Some(p) = pinterest_board(app, a, set, &d, only).await? {
        return Ok(Some(refusal("pinterest", &p)));
    }
    Ok(match tiktok_level(&d) {
        Some(level) => tiktok_offered(app, a, set, level, only)
            .await?
            .map(|p| refusal("tiktok", &p)),
        None => None,
    })
}

/// The problem when a TikTok account of `set` (of `only`, when given) is not offered `level` right
/// now, naming the first. One level goes to every account of the set and the editor offers only
/// the levels all of them have, so one account without it already makes the post fail there.
/// An account that cannot post at all (a daily limit), or whose creator info does not come in
/// time, passes. The calls run at once, each detached, so a token renewal cut off by the time
/// limit still saves the new refresh token.
async fn tiktok_offered(
    app: &AppState,
    a: &Actor,
    set: Uuid,
    level: &str,
    only: Option<&[Uuid]>,
) -> Result<Option<Problem>, DbErr> {
    let accounts = set_accounts(app, a, set, "tiktok", only).await?;
    let asked: Vec<_> = accounts
        .iter()
        .map(|account| {
            let (app, account) = (app.clone(), account.clone());
            tokio::spawn(async move {
                let token = crate::http::handlers::tiktok::fresh_token(&app, &account).await?;
                app.tiktok.creator_info(&token).await
            })
        })
        .collect();
    let until = tokio::time::Instant::now() + CREATOR_TIMEOUT;
    for (account, call) in accounts.iter().zip(asked) {
        let Ok(Ok(Ok(creator))) = tokio::time::timeout_at(until, call).await else {
            continue;
        };
        let offered = &creator.privacy_level_options;
        if creator.can_post && !offered.iter().any(|o| o == level) {
            let name = account
                .handle
                .as_deref()
                .map(|h| format!("@{h}"))
                .or_else(|| account.display_name.clone())
                .unwrap_or_else(|| "the TikTok account".into());
            let detail = format!(
                "TikTok does not offer {level} to {name}. It offers {}.",
                offered.join(", ")
            );
            return Ok(Some(Problem {
                detail: Some(detail),
                social_account_id: Some(account.id),
                privacy_level_options: Some(offered.clone()),
                ..post::Problem::from(post::Invalid::TikTokPrivacyNotOffered).into()
            }));
        }
    }
    Ok(None)
}

/// The team's `provider` accounts in `set` (of `only`, when given), by id.
async fn set_accounts(
    app: &AppState,
    a: &Actor,
    set: Uuid,
    provider: &str,
    only: Option<&[Uuid]>,
) -> Result<Vec<social_accounts::Model>, DbErr> {
    let in_set = Select::select()
        .column(membership::Column::SocialAccountId)
        .from(membership::Entity)
        .and_where(membership::Column::SocialSetId.eq(set))
        .to_owned();
    let mut sel = social_accounts::Entity::find()
        .filter(social_accounts::Column::TeamId.eq(a.team.id))
        .filter(social_accounts::Column::Provider.eq(provider))
        .filter(social_accounts::Column::Id.in_subquery(in_set));
    if let Some(ids) = only {
        sel = sel.filter(social_accounts::Column::Id.is_in(ids.iter().copied()));
    }
    sel.order_by_asc(social_accounts::Column::Id)
        .all(&app.db)
        .await
}

/// The problem when an X post's text, or a thread part's, is over `X_MAX_WEIGHT` and an X account
/// of `set` (of `only`, when given) has no long posts (`x::x_long_posts`: the user's plan setting, else what X
/// reported at connect or at the next token renewal), naming the first such account; or `set` has none.
async fn x_short(
    app: &AppState,
    a: &Actor,
    set: Uuid,
    d: &Draft<'_>,
    only: Option<&[Uuid]>,
) -> Result<Option<Problem>, DbErr> {
    if d.platform != "x" {
        return Ok(None);
    }
    let bodies = std::iter::once(d.body).chain(d.thread.iter().map(|p| p.body.as_str()));
    let Some(over) = post::check_x_short(bodies) else {
        return Ok(None);
    };
    let accounts = set_accounts(app, a, set, "x", only).await?;
    // Without an X account nothing says long posts are allowed, so 280 holds.
    if accounts.is_empty() {
        return Ok(Some(over.into()));
    }
    let short = accounts
        .iter()
        .find(|acc| !crate::http::handlers::x::x_long_posts(&acc.meta));
    Ok(short.map(|acc| {
        let name = acc
            .handle
            .as_deref()
            .map_or("the X account".into(), |h| format!("@{h}"));
        let detail = over
            .detail
            .clone()
            .map(|d| format!("{d} {name} has no X Premium, which allows long posts."));
        Problem {
            detail,
            social_account_id: Some(acc.id),
            ..over.into()
        }
    }))
}

/// The problem when a Pinterest post names no board and a Pinterest account of `set` (of `only`,
/// when given) has no default board, naming the first such account. No call: the default is kept
/// on the account.
async fn pinterest_board(
    app: &AppState,
    a: &Actor,
    set: Uuid,
    d: &Draft<'_>,
    only: Option<&[Uuid]>,
) -> Result<Option<Problem>, DbErr> {
    let named = d
        .pinterest
        .and_then(|p| p.board_id.as_deref())
        .is_some_and(|b| !b.trim().is_empty());
    if d.platform != "pinterest" || named {
        return Ok(None);
    }
    let accounts = set_accounts(app, a, set, "pinterest", only).await?;
    let missing = accounts
        .iter()
        .find(|acc| acc.meta["default_board_id"].as_str().is_none());
    Ok(missing.map(|acc| {
        let name = acc
            .handle
            .as_deref()
            .map_or("the Pinterest account".into(), |h| format!("@{h}"));
        Problem {
            detail: Some(format!(
                "Choose a board for this pin, or set a default board for {name} under Connections."
            )),
            social_account_id: Some(acc.id),
            ..post::Problem::from(post::Invalid::PinterestBoardRequired).into()
        }
    }))
}

/// `checked`, then `preflight`: the full check of a post before a write.
async fn checked_fully(
    app: &AppState,
    a: &Actor,
    input: &PostInput,
) -> Result<Result<Uuid, Response>, DbErr> {
    let set = match checked(&app.db, a, input, &app.short_link_base).await? {
        Ok(set) => set,
        Err(res) => return Ok(Err(res)),
    };
    if let Some(p) = upload_problem(app, &app.db, a, input).await? {
        return Ok(Err(refusal(&input.platform, &p)));
    }
    let only = input.chosen();
    Ok(match preflight(app, a, set, input.into(), only).await? {
        Some(res) => Err(res),
        None => Ok(set),
    })
}

/// The live set of the team a write names (a set token's own when absent), if the caller may
/// write to it.
async fn set_for(
    db: &impl ConnectionTrait,
    a: &Actor,
    social_set_id: Option<Uuid>,
) -> Result<Result<Uuid, Response>, DbErr> {
    let invalid_set = || reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_set");
    // Another set than a set token's own answers like a missing one.
    let id = match (a.set_id(), social_set_id) {
        (Some(own), None) => own,
        (Some(own), Some(id)) if id == own => own,
        (None, Some(id)) => id,
        _ => return Ok(Err(invalid_set())),
    };
    let set = social_sets::Entity::find_by_id(id)
        .filter(social_sets::Column::TeamId.eq(a.team.id))
        .filter(social_sets::Column::DeletedAt.is_null())
        .one(db)
        .await?;
    Ok(match set {
        Some(_) => Ok(id),
        None => Err(invalid_set()),
    })
}

/// `scheduled_at`, with a past time meaning now (as the old app did).
fn when(input: &PostInput) -> Option<DateTime<FixedOffset>> {
    let now = Utc::now().fixed_offset();
    input.scheduled_at.map(|t| t.max(now))
}

/// The first comment as saved: blank is none.
fn stored_comment(input: &PostInput) -> Option<String> {
    post::first_comment(input.first_comment.as_deref()).map(str::to_owned)
}

/// The TikTok settings as saved.
fn stored_tiktok(input: &PostInput) -> Option<serde_json::Value> {
    input
        .tiktok
        .as_ref()
        .and_then(|t| serde_json::to_value(t).ok())
}

/// The YouTube settings as saved.
fn stored_youtube(input: &PostInput) -> Option<serde_json::Value> {
    input
        .youtube
        .as_ref()
        .and_then(|y| serde_json::to_value(y).ok())
}

/// The Instagram settings as saved.
fn stored_instagram(input: &PostInput) -> Option<serde_json::Value> {
    input
        .instagram
        .as_ref()
        .and_then(|i| serde_json::to_value(i).ok())
}

/// The Pinterest settings as saved.
fn stored_pinterest(input: &PostInput) -> Option<serde_json::Value> {
    input
        .pinterest
        .as_ref()
        .and_then(|p| serde_json::to_value(p).ok())
}

/// The post's UTM template as saved (`rule_problems` refuses one that cannot be): its own
/// fields over the team's, with `on` settled now, so a later change of the team's template never
/// reaches a post that is already made. An edit that sends no `utm` keeps the one it has.
fn stored_utm(
    input: &PostInput,
    team: Option<&serde_json::Value>,
    kept: Option<&serde_json::Value>,
) -> Option<serde_json::Value> {
    use crate::utm::{snapshot, Template};
    let own = input.utm.as_ref().and_then(|u| u.normal().ok());
    if own.is_none() && kept.is_some() {
        return kept.cloned();
    }
    let team = Template::stored(team);
    serde_json::to_value(snapshot(team.as_ref(), own.as_ref())).ok()
}

impl PostInput {
    /// The accounts chosen; `None` for every one (absent, `null` or `[]`).
    fn chosen(&self) -> Option<&[Uuid]> {
        let ids = self.account_ids.as_ref()?.as_deref()?;
        (!ids.is_empty()).then_some(ids)
    }
}

/// The alt texts a post asks to save, none when absent.
fn alt_of(input: &PostInput) -> &[String] {
    input.media_alt.as_deref().unwrap_or_default()
}

/// The post's alt texts as saved (`post::normal_alt`): null when no image has one.
fn stored_alt(input: &PostInput) -> Option<serde_json::Value> {
    let alt = post::normal_alt(input.media.len(), alt_of(input));
    (!alt.is_empty()).then(|| serde_json::json!(alt))
}

/// The thread as saved, each part's alt texts normalized like the post's.
fn stored_thread(input: &PostInput) -> serde_json::Value {
    let parts: Vec<ThreadPart> = input
        .thread
        .iter()
        .map(|p| ThreadPart {
            media_alt: post::normal_alt(p.media.len(), &p.media_alt),
            ..p.clone()
        })
        .collect();
    serde_json::json!(parts)
}

/// An edit that sends no alt texts keeps those stored for the same links: the post's, then each
/// thread part's that sent none, by link, so adding, removing or reordering images keeps each
/// text with its image.
fn keep_alts(input: &mut PostInput, found: &posts::Model) {
    let stored =
        |media: &serde_json::Value, alt: &Option<serde_json::Value>| -> Vec<(String, String)> {
            let media: Vec<String> = serde_json::from_value(media.clone()).unwrap_or_default();
            let alt: Vec<String> = alt
                .clone()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            media.into_iter().zip(alt).collect()
        };
    let mut known = stored(&found.media, &found.media_alt);
    let parts: Vec<ThreadPart> = serde_json::from_value(found.thread.clone()).unwrap_or_default();
    for p in parts {
        known.extend(p.media.into_iter().zip(p.media_alt));
    }
    let carry = |media: &[String]| -> Vec<String> {
        let alt = |u: &String| {
            let hit = known.iter().find(|(k, a)| k == u && !a.is_empty());
            hit.map(|(_, a)| a.clone()).unwrap_or_default()
        };
        media.iter().map(alt).collect()
    };
    if input.media_alt.is_none() {
        input.media_alt = Some(carry(&input.media));
    }
    for p in input.thread.iter_mut().filter(|p| p.media_alt.is_empty()) {
        p.media_alt = carry(&p.media);
    }
}

/// The chosen accounts as saved, each once.
fn stored_accounts(input: &PostInput) -> Option<serde_json::Value> {
    input.chosen().map(|ids| {
        let mut ids = ids.to_vec();
        ids.sort();
        ids.dedup();
        serde_json::json!(ids)
    })
}

/// The problem with a post's `account_ids`: one that is not the team's account of the post's
/// platform in `set`.
async fn account_problem(
    db: &impl ConnectionTrait,
    team: Uuid,
    set: Uuid,
    input: &PostInput,
) -> Result<Option<Problem>, DbErr> {
    let Some(ids) = input.chosen() else {
        return Ok(None);
    };
    let found = accounts_in(db, team, set).await?;
    let fits = |id: &Uuid| found.iter().any(|(p, a)| a == id && *p == input.platform);
    let bad = ids.iter().find(|id| !fits(id));
    if bad.is_some() {
        let detail = format!("Pick {} accounts of this set only.", input.platform);
        return Ok(Some(Problem {
            code: "invalid_accounts".into(),
            field: Some("account_ids".into()),
            social_account_id: bad.copied(),
            detail: Some(detail),
            ..Default::default()
        }));
    }
    Ok(None)
}

/// The problem when a media link of the post (its own, a thread part's or the cover) is brain's
/// link to an upload that is not the team's: another team's, or one deleted since.
async fn upload_problem(
    app: &AppState,
    db: &impl ConnectionTrait,
    a: &Actor,
    input: &PostInput,
) -> Result<Option<Problem>, DbErr> {
    let urls: Vec<&str> = input
        .media
        .iter()
        .chain(input.thread.iter().flat_map(|p| &p.media))
        .map(String::as_str)
        .chain(input.cover.as_deref())
        .collect();
    let bad = crate::http::handlers::uploads::foreign(app, db, a.team.id, &urls).await?;
    Ok(bad.map(|url| Problem {
        code: "invalid_upload".into(),
        field: Some(if input.cover.as_deref() == Some(url.as_str()) {
            "cover".into()
        } else {
            "media".into()
        }),
        detail: Some(
            "A file was uploaded by another team or is no longer kept. Upload it again.".into(),
        ),
        ..Default::default()
    }))
}

/// The cover as saved: blank is none.
fn stored_cover(input: &PostInput) -> Option<String> {
    post::cover(input.cover.as_deref()).map(str::to_owned)
}

/// What a save by `a` leaves as the post's approval, with who gave it and when: nothing unless
/// the team requires approval and the post is `scheduled`; then `approved` for an owner, an admin
/// or a token (which acts as an admin), `pending` for a member.
fn approval_for(
    a: &Actor,
    scheduled: bool,
) -> (
    Option<&'static str>,
    Option<Uuid>,
    Option<DateTime<FixedOffset>>,
) {
    if !a.team.require_approval || !scheduled {
        (None, None, None)
    } else if a.role.manages() {
        (Some("approved"), a.user_id, Some(Utc::now().fixed_offset()))
    } else {
        (Some("pending"), None, None)
    }
}

fn status_for(input: &PostInput) -> &'static str {
    if input.scheduled_at.is_some() {
        "scheduled"
    } else {
        "draft"
    }
}

/// The set a query for `set` narrows to: none when it is absent or the team's default set,
/// which holds every account and so stands for every set.
pub(crate) async fn narrowed(
    db: &impl ConnectionTrait,
    a: &Actor,
    set: Option<Uuid>,
) -> Result<Option<Uuid>, DbErr> {
    let Some(set) = set else {
        return Ok(None);
    };
    let default = social_sets::Entity::find_by_id(set)
        .filter(social_sets::Column::TeamId.eq(a.team.id))
        .filter(social_sets::Column::IsDefault.eq(true))
        .count(db)
        .await?
        > 0;
    Ok((!default).then_some(set))
}

/// The current team's posts, by `scheduled_at` (unscheduled last), at most 2000 (`limit`; `order`
/// `desc` reverses it). For a calendar, pass `from` and `to`.
#[utoipa::path(get, path = "/posts", tag = "posts",
    security(("session" = []), ("api_token" = [])), params(PostQuery),
    responses((status = 200, body = [Post]), (status = 401, body = Error),
        (status = 422, body = Error)))]
async fn list(
    State(app): State<AppState>,
    a: Actor,
    q: Result<Query<PostQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    list_posts(&app, &a, q).await
}

/// The body of `GET /posts`, shared with the MCP `list-posts` tool.
pub async fn list_posts(app: &AppState, a: &Actor, q: PostQuery) -> Response {
    if q.status.as_deref().is_some_and(|s| !STATUSES.contains(&s))
        || q.approval
            .as_deref()
            .is_some_and(|s| !APPROVALS.contains(&s))
        || q.limit.is_some_and(|n| n == 0 || n > MAX_POSTS)
        || q.order
            .as_deref()
            .is_some_and(|o| !["asc", "desc"].contains(&o))
    {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let found = async {
        let mut sel = posts::Entity::find()
            .filter(posts::Column::TeamId.eq(a.team.id))
            .filter(posts::Column::SocialSetId.in_subquery(live_sets()))
            .filter(in_scope(a));
        // The default set holds every account, so it lists every set's posts.
        if let Some(set) = narrowed(&app.db, a, q.social_set_id).await? {
            sel = sel.filter(posts::Column::SocialSetId.eq(set));
        }
        if let Some(status) = &q.status {
            sel = sel.filter(posts::Column::Status.eq(status));
        }
        if let Some(from) = q.from {
            sel = sel.filter(posts::Column::ScheduledAt.gte(from));
        }
        if let Some(to) = q.to {
            sel = sel.filter(posts::Column::ScheduledAt.lt(to));
        }
        if let Some(group) = q.group_id {
            sel = sel.filter(posts::Column::GroupId.eq(group));
        }
        if let Some(approval) = &q.approval {
            sel = sel.filter(posts::Column::Approval.eq(approval));
        }
        if let Some(label) = q.label_id {
            sel = sel.filter(sea_orm::sea_query::Expr::cust_with_values(
                "EXISTS (SELECT 1 FROM post_labels pl WHERE pl.post_id = posts.id AND pl.label_id = $1)",
                [label],
            ));
        }
        if let Some(repeats) = q.repeat {
            let rule = posts::Column::Repeat;
            sel = sel.filter(if repeats {
                rule.is_not_null()
            } else {
                rule.is_null()
            });
        }
        let rows = if q.order.as_deref() == Some("desc") {
            // `desc` puts the unscheduled first in Postgres; the newest are wanted first.
            sel.order_by_with_nulls(
                posts::Column::ScheduledAt,
                sea_orm::Order::Desc,
                sea_orm::sea_query::NullOrdering::Last,
            )
            .order_by_desc(posts::Column::CreatedAt)
            .order_by_desc(posts::Column::Id)
        } else {
            sel.order_by_asc(posts::Column::ScheduledAt)
                .order_by_asc(posts::Column::CreatedAt)
                .order_by_asc(posts::Column::Id)
        }
        .limit(q.limit.unwrap_or(MAX_POSTS))
        .all(&app.db)
        .await?;
        posts_json(&app.db, a, rows).await
    };
    match found.await {
        Ok(list) => Json(list).into_response(),
        Err(e) => internal(e, "post list"),
    }
}

/// One post with its targets.
#[utoipa::path(get, path = "/posts/{id}", tag = "posts",
    security(("session" = []), ("api_token" = [])), params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 404, body = Error)))]
async fn show(State(app): State<AppState>, a: Actor, PostId(id): PostId) -> Response {
    get_post(&app, &a, id).await
}

/// The body of `GET /posts/{id}`, shared with the MCP `get-post` tool.
pub async fn get_post(app: &AppState, a: &Actor, id: Uuid) -> Response {
    let found = async {
        match find(&app.db, a, id).await? {
            Some(p) => one_json(&app.db, a, p).await.map(Some),
            None => Ok(None),
        }
    };
    match found.await {
        Ok(Some(p)) => Json(p).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "post read"),
    }
}

/// What the checks of a create found of one post, by phase: its own rules, what the probes say
/// of its media and cover, and (TikTok) what the account is offered.
struct Check {
    input: PostInput,
    rules: Vec<Problem>,
    probes: Vec<Problem>,
    account: Option<Problem>,
}

impl Check {
    fn ok(&self) -> bool {
        self.rules.is_empty() && self.probes.is_empty() && self.account.is_none()
    }

    /// This post's entry of a report; `accounts` are the set's, as `accounts_in` lists them.
    fn report(&self, accounts: &[(String, Uuid)]) -> PlatformReport {
        let problems: Vec<Problem> = self
            .rules
            .iter()
            .chain(&self.probes)
            .chain(&self.account)
            .cloned()
            .collect();
        PlatformReport {
            platform: self.input.platform.clone(),
            account_ids: accounts
                .iter()
                .filter(|(provider, _)| *provider == self.input.platform)
                .map(|(_, id)| *id)
                .filter(|id| self.input.chosen().is_none_or(|c| c.contains(id)))
                .collect(),
            ok: problems.is_empty(),
            problems,
        }
    }
}

/// Runs every check of a create on `inputs` (the posts of one group, or one post), all of `set`:
/// each post's rules, then every media URL and cover probed once for all, then the TikTok level
/// asked once. A create that refuses stops after the first phase that found a problem, so it
/// calls out for nothing it will not save; with `all` every phase runs for every post (a
/// validate-only report, `on_invalid: "skip"`), where a later phase leaves out what an earlier
/// one already settled: no probe for a platform brain does not know, for a post with too many
/// media items or thread parts, or of a URL that is not `https`, no cover facts for a cover its
/// rules refused, no TikTok call for refused settings.
async fn examine(
    app: &AppState,
    a: &Actor,
    set: Uuid,
    inputs: Vec<PostInput>,
    all: bool,
) -> Result<Vec<Check>, DbErr> {
    let mut checks: Vec<Check> = inputs
        .into_iter()
        .map(|input| Check {
            rules: rule_problems(&input, &app.short_link_base),
            probes: Vec::new(),
            account: None,
            input,
        })
        .collect();
    for c in &mut checks {
        c.rules
            .extend(account_problem(&app.db, a.team.id, set, &c.input).await?);
        c.rules
            .extend(upload_problem(app, &app.db, a, &c.input).await?);
    }
    let failed = |checks: &[Check]| checks.iter().any(|c| !c.ok());
    if !all && failed(&checks) {
        return Ok(checks);
    }
    let has = |c: &Check, field: &str| c.rules.iter().any(|p| p.field.as_deref() == Some(field));
    // A post over its platform's media or part count is refused whatever its files are, so
    // none of them is fetched for it.
    let unprobed = |c: &Check| {
        let over = |p: &Problem| matches!(p.code.as_str(), "too_many_images" | "too_many_parts");
        has(c, "platform") || c.rules.iter().any(over)
    };
    let mut urls: Vec<String> = checks
        .iter()
        .filter(|c| !unprobed(c))
        .flat_map(|c| draft_urls(&Draft::from(&c.input)))
        .filter(|u| post::https_url(u))
        .collect();
    urls.sort();
    urls.dedup();
    let probed = probe(app, &urls).await;
    for c in &mut checks {
        if unprobed(c) {
            continue;
        }
        let cover = has(c, "cover");
        let mut found = media_problems(&Draft::from(&c.input), &probed, app.media.max_bytes as u64);
        found.retain(|p| !(cover && p.field.as_deref() == Some("cover")));
        c.probes = found;
    }
    if !all && failed(&checks) {
        return Ok(checks);
    }
    for c in &mut checks {
        let level = tiktok_level(&Draft::from(&c.input)).map(str::to_owned);
        let only = c.input.chosen().map(<[Uuid]>::to_vec);
        if let Some(level) = level.filter(|_| !has(c, "tiktok")) {
            c.account = tiktok_offered(app, a, set, &level, only.as_deref()).await?;
        }
        if c.account.is_none() && !has(c, "body") && !has(c, "thread") {
            let d = Draft::from(&c.input);
            c.account = x_short(app, a, set, &d, only.as_deref()).await?;
        }
        if c.account.is_none() && !has(c, "pinterest") {
            let d = Draft::from(&c.input);
            c.account = pinterest_board(app, a, set, &d, only.as_deref()).await?;
        }
    }
    Ok(checks)
}

/// The `422` a create answers for what `examine` found: the first problem of the first phase
/// that has one, posts in order.
fn first_refusal(checks: &[Check]) -> Option<Response> {
    let of = |pick: fn(&Check) -> Option<&Problem>| {
        checks
            .iter()
            .find_map(|c| pick(c).map(|p| refusal(&c.input.platform, p)))
    };
    of(|c| c.rules.first())
        .or_else(|| of(|c| c.probes.first()))
        .or_else(|| of(|c| c.account.as_ref()))
}

/// The provider and id of the team's accounts in `set`.
pub(crate) async fn accounts_in(
    db: &impl ConnectionTrait,
    team: Uuid,
    set: Uuid,
) -> Result<Vec<(String, Uuid)>, DbErr> {
    let in_set = Select::select()
        .column(membership::Column::SocialAccountId)
        .from(membership::Entity)
        .and_where(membership::Column::SocialSetId.eq(set))
        .to_owned();
    social_accounts::Entity::find()
        .select_only()
        .column(social_accounts::Column::Provider)
        .column(social_accounts::Column::Id)
        .filter(social_accounts::Column::TeamId.eq(team))
        .filter(social_accounts::Column::Id.in_subquery(in_set))
        .order_by_asc(social_accounts::Column::Id)
        .into_tuple()
        .all(db)
        .await
}

/// `insert` for each of `inputs`, in order; a group's refusal names its platform. The caller
/// commits.
async fn insert_all(
    app: &AppState,
    txn: &DatabaseTransaction,
    a: &Actor,
    inputs: &[&PostInput],
    group: Option<Uuid>,
) -> Result<Result<Vec<posts::Model>, Response>, DbErr> {
    let mut rows = Vec::with_capacity(inputs.len());
    for one in inputs {
        match insert(app, txn, a, one, group).await? {
            Ok(p) => rows.push(p),
            Err(res) if group.is_some() => return Ok(Err(naming(res, &one.platform).await)),
            Err(res) => return Ok(Err(res)),
        }
    }
    Ok(Ok(rows))
}

/// The validate-only answer for what `examine` found (with `all`). Every post goes through
/// `store` in a transaction that is rolled back, so the post cap and the list are checked by
/// the create's own code and nothing is kept; the first such problem is reported, as a create
/// answers it. A post that failed its checks is stored blank (`stand_in`), so the cap and the
/// list are reported for it too. No team row lock: nothing here is kept to race for the cap.
async fn report(
    app: &AppState,
    a: &Actor,
    set: Uuid,
    checks: &[Check],
    group: Option<Uuid>,
    mut problems: Vec<Problem>,
) -> Result<Response, DbErr> {
    let txn = app.db.begin().await?;
    for c in checks {
        let blank = (!c.ok()).then(|| stand_in(&c.input));
        let input = blank.as_ref().unwrap_or(&c.input);
        if let Err(res) = store(&txn, a, set, input, group).await? {
            problems.push(as_problem(res).await);
            break;
        }
    }
    txn.rollback().await?;
    let accounts = accounts_in(&app.db, a.team.id, set).await?;
    let platforms: Vec<PlatformReport> = checks.iter().map(|c| c.report(&accounts)).collect();
    Ok(validation(platforms, problems))
}

/// `200` with the validate-only report.
fn validation(platforms: Vec<PlatformReport>, problems: Vec<Problem>) -> Response {
    let ok = problems.is_empty() && platforms.iter().all(|p| p.ok);
    Json(Validation {
        ok,
        platforms,
        problems,
    })
    .into_response()
}

/// The body of a create route, and whether it carries a `validate_only` key (any value).
/// The flag is a query parameter here and an argument of the MCP tools, so a body that has it
/// is refused: ignoring it would create for real what the caller only meant to check.
#[derive(Deserialize)]
struct Creating<T> {
    #[serde(flatten)]
    input: T,
    #[serde(default, deserialize_with = "present")]
    validate_only: bool,
}

fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(d).map(|_| true)
}

/// `422` for `queue: true` next to `scheduled_at`.
fn queue_with_time() -> Response {
    reply(StatusCode::UNPROCESSABLE_ENTITY, "queue_with_scheduled_at")
}

/// `422` for `queue: true` on a set whose queue has no slot.
fn queue_empty() -> Response {
    reply(StatusCode::UNPROCESSABLE_ENTITY, "queue_empty")
}

/// `422` for `validate_only` in the body of a create.
fn flag_in_body() -> Response {
    let body = serde_json::json!({
        "error": "validate_only_in_body",
        "field": "validate_only",
        "detail": "validate_only is a query parameter: send it as ?validate_only=true, not in the body.",
    });
    (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response()
}

/// Creates a post; `scheduled` with `scheduled_at` (a past time means now), else `draft`. At
/// most 2000 per team. A `422` says what is wrong: `{"error", "platform", "field"}` and, where
/// the check knows them, `part` (the 1-based thread part), `limit`, `actual` and `detail`.
///
/// With `?validate_only=true` no post, media or idempotency record is created (a connected
/// TikTok account's token may be renewed): the same checks run through the same code and
/// the answer is `200` with a `Validation` naming every problem, not only the first. A
/// read-only token may call it, and an `Idempotency-Key` is ignored. The flag is read from the
/// query only: `validate_only` in the body is `422 validate_only_in_body` and creates nothing.
#[utoipa::path(post, path = "/posts", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body = PostInput,
    params(ValidateOnly, ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 201, body = Post), (status = 200, body = Validation),
        (status = 401, body = Error), (status = 403, body = Error), (status = 409, body = Error),
        (status = 422, body = Problem)))]
async fn create(
    State(app): State<AppState>,
    a: Actor,
    uri: Uri,
    Body(body): Body<Creating<PostInput>>,
) -> Response {
    match validate_only(&uri) {
        Some(_) if body.validate_only => flag_in_body(),
        Some(only) => create_post(&app, &a, body.input, only).await,
        None => reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query"),
    }
}

/// The body of `POST /posts`, shared with the MCP `create-post` tool. With `validate_only`
/// nothing is created and the answer is the report.
pub async fn create_post(
    app: &AppState,
    a: &Actor,
    mut input: PostInput,
    validate_only: bool,
) -> Response {
    // Settled now: a new post takes the team's switch unless it says otherwise.
    input.short_links = Some(input.short_links.unwrap_or(a.team.short_links));
    let made = async {
        let queued = input.queue;
        let queue_slot = input.queue_slot;
        if queued && input.scheduled_at.is_some() {
            return Ok(queue_with_time());
        }
        // A post's own rules answer before its set does, as they always did.
        let rules = rule_problems(&input, &app.short_link_base);
        if let (false, Some(p)) = (validate_only, rules.first()) {
            return Ok(refusal(&input.platform, p));
        }
        let set = match set_for(&app.db, a, input.social_set_id).await? {
            Ok(set) => set,
            // Without a set there is no account to ask and no file worth probing.
            Err(res) if validate_only => {
                let (probes, account) = (Vec::new(), None);
                let check = Check {
                    input,
                    rules,
                    probes,
                    account,
                };
                return Ok(validation(
                    vec![check.report(&[])],
                    vec![as_problem(res).await],
                ));
            }
            Err(res) => return Ok(res),
        };
        if queued && !queue::has_slots(&app.db, set, queue_slot).await? {
            return Ok(queue_empty());
        }
        let mut checks = examine(app, a, set, vec![input], validate_only).await?;
        if validate_only {
            return report(app, a, set, &checks, None, Vec::new()).await;
        }
        if let Some(res) = first_refusal(&checks) {
            return Ok(res);
        }
        let txn = app.db.begin().await?;
        if queued {
            let Some(at) = queue::pick(&txn, set, queue_slot).await? else {
                return Ok(queue_empty());
            };
            checks[0].input.scheduled_at = Some(at.fixed_offset());
        }
        let inputs: Vec<&PostInput> = checks.iter().map(|c| &c.input).collect();
        let rows = match insert_all(app, &txn, a, &inputs, None).await? {
            Ok(rows) => rows,
            Err(res) => return Ok(res),
        };
        txn.commit().await?;
        let mut one = posts_json(&app.db, a, rows).await?;
        Ok::<_, DbErr>((StatusCode::CREATED, Json(one.remove(0))).into_response())
    };
    made.await.unwrap_or_else(|e| internal(e, "post insert"))
}

/// Checks and inserts one new post in `txn`, then puts it in its list. Every create runs this:
/// `POST /posts` and each post of a group. The caller commits.
async fn insert(
    app: &AppState,
    txn: &DatabaseTransaction,
    a: &Actor,
    input: &PostInput,
    group_id: Option<Uuid>,
) -> Result<Result<posts::Model, Response>, DbErr> {
    let set = match checked(txn, a, input, &app.short_link_base).await? {
        Ok(set) => set,
        Err(res) => return Ok(Err(res)),
    };
    // Again in the transaction, holding the uploads until it commits.
    if let Some(p) = upload_problem(app, txn, a, input).await? {
        return Ok(Err(refusal(&input.platform, &p)));
    }
    // The team row lock keeps concurrent creates under the cap.
    teams::Entity::find_by_id(a.team.id)
        .lock_exclusive()
        .one(txn)
        .await?;
    store(txn, a, set, input, group_id).await
}

/// `input` with nothing of the post itself, for `report`: a row the table takes whatever was
/// wrong with the post, with the time, list and position the cap and list checks read.
fn stand_in(input: &PostInput) -> PostInput {
    PostInput {
        social_set_id: input.social_set_id,
        platform: "bluesky".into(),
        account_ids: None,
        body: String::new(),
        media: Vec::new(),
        media_alt: None,
        thread: Vec::new(),
        first_comment: None,
        cover: None,
        tiktok: None,
        youtube: None,
        pinterest: None,
        instagram: None,
        utm: None,
        short_links: None,
        scheduled_at: input.scheduled_at,
        queue: false,
        queue_slot: None,
        list_id: input.list_id,
        position: input.position,
        label_ids: input.label_ids.clone(),
    }
}

/// The part of `insert` after its checks: the post cap, the row in `set`, then its list.
async fn store(
    txn: &DatabaseTransaction,
    a: &Actor,
    set: Uuid,
    input: &PostInput,
    group_id: Option<Uuid>,
) -> Result<Result<posts::Model, Response>, DbErr> {
    if live_posts(txn, a.team.id, group_id).await? >= MAX_POSTS {
        return Ok(Err(reply(StatusCode::CONFLICT, "too_many_posts")));
    }
    let (approval, approval_by, approval_at) = approval_for(a, input.scheduled_at.is_some());
    let row = posts::ActiveModel {
        id: Set(Uuid::now_v7()),
        team_id: Set(a.team.id),
        social_set_id: Set(set),
        platform: Set(input.platform.clone()),
        body: Set(input.body.clone()),
        media: Set(serde_json::json!(input.media)),
        media_alt: Set(stored_alt(input)),
        thread: Set(stored_thread(input)),
        first_comment: Set(stored_comment(input)),
        cover: Set(stored_cover(input)),
        tiktok: Set(stored_tiktok(input)),
        youtube: Set(stored_youtube(input)),
        pinterest: Set(stored_pinterest(input)),
        instagram: Set(stored_instagram(input)),
        utm: Set(stored_utm(input, a.team.utm.as_ref(), None)),
        short_links: Set(Some(input.short_links.unwrap_or(a.team.short_links))),
        account_ids: Set(stored_accounts(input)),
        status: Set(status_for(input).into()),
        scheduled_at: Set(when(input)),
        created_by: Set(a.user_id),
        group_id: Set(group_id),
        approval: Set(approval.map(Into::into)),
        approval_by: Set(approval_by),
        approval_at: Set(approval_at),
        ..Default::default()
    };
    let p = posts::Entity::insert(row).exec_with_returning(txn).await?;
    // A member's scheduled post waits for an owner or admin: tell them once (post_mail).
    if p.approval.as_deref() == Some("pending") {
        crate::post_mail::queue_awaiting(txn, p.id).await?;
    }
    if let Some(list) = input.list_id {
        if let Err(res) = lists::place(txn, a, list, &p, input.position).await? {
            return Ok(Err(res));
        }
    }
    if let Some(ids) = &input.label_ids {
        if let Err(res) = labels::attach(txn, a, p.id, ids).await? {
            return Ok(Err(res));
        }
    }
    Ok(Ok(p))
}

/// Creates one post per platform of a set in one transaction, tied by a new `group_id`; each is
/// checked as in `POST /posts`. Any failure creates nothing and answers that post's error with
/// its `platform`, e.g. `422 {"error":"too_long","platform":"bluesky","field":"body","limit":300,
/// "actual":412,"detail":"..."}`. With `on_invalid: "skip"` an invalid platform is left out
/// instead and listed in `skipped`, unless every platform is invalid.
///
/// With `?validate_only=true` no post, group, media or idempotency record is created (a
/// connected TikTok account's token may be renewed): the same checks run through the same code and
/// the answer is `200` with a `Validation` naming every problem of every platform. A read-only
/// token may call it, and an `Idempotency-Key` is ignored. The flag is read from the query only:
/// `validate_only` in the body is `422 validate_only_in_body` and creates nothing.
#[utoipa::path(post, path = "/post-groups", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body = PostGroupInput,
    params(ValidateOnly, ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 201, body = CreatedGroup), (status = 200, body = Validation),
        (status = 401, body = Error), (status = 403, body = Error), (status = 404, body = Error),
        (status = 409, body = Error), (status = 422, body = Problem)))]
async fn create_group(
    State(app): State<AppState>,
    a: Actor,
    uri: Uri,
    Body(body): Body<Creating<PostGroupInput>>,
) -> Response {
    match validate_only(&uri) {
        Some(_) if body.validate_only => flag_in_body(),
        Some(only) => create_post_group(&app, &a, body.input, only).await,
        None => reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query"),
    }
}

/// The body of `POST /post-groups`, shared with the MCP `create-post-group` tool. With
/// `validate_only` nothing is created and the answer is the report.
pub async fn create_post_group(
    app: &AppState,
    a: &Actor,
    input: PostGroupInput,
    validate_only: bool,
) -> Response {
    create_group_guarded(app, a, input, validate_only, None).await
}

/// `create_post_group` with a `guard` statement run first in the group's transaction: when it
/// changes no row nothing is created and the answer is `409 guard_failed`. A feed marks its item
/// seen this way, so the group and the mark are saved together or not at all (`feeds::check`).
pub(crate) async fn create_group_guarded(
    app: &AppState,
    a: &Actor,
    input: PostGroupInput,
    validate_only: bool,
    guard: Option<Statement>,
) -> Response {
    let made = async {
        // Without the set or a platform there is nothing to check a post against, so these two
        // end a validate-only report too.
        let stop = |res: Response| async move {
            if validate_only {
                validation(Vec::new(), vec![as_problem(res).await])
            } else {
                res
            }
        };
        if input.queue && input.scheduled_at.is_some() {
            return Ok(queue_with_time());
        }
        let set = match set_for(&app.db, a, input.social_set_id).await? {
            Ok(set) => set,
            Err(res) => return Ok(stop(res).await),
        };
        if input.queue && !queue::has_slots(&app.db, set, input.queue_slot).await? {
            return Ok(queue_empty());
        }
        let chosen = match input.account_ids.as_ref().filter(|ids| !ids.is_empty()) {
            Some(ids) => {
                let found = accounts_in(&app.db, a.team.id, set).await?;
                let of = |id: &Uuid| {
                    found
                        .iter()
                        .find(|(_, a)| a == id)
                        .map(|(p, a)| (p.clone(), *a))
                };
                let Some(chosen) = ids.iter().map(of).collect::<Option<Vec<_>>>() else {
                    let res = reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_accounts");
                    return Ok(stop(res).await);
                };
                Some(chosen)
            }
            None => None,
        };
        let mut platforms = match (&input.platforms, &chosen) {
            (Some(p), _) => p.clone(),
            (None, Some(c)) => c.iter().map(|(p, _)| p.clone()).collect(),
            // Only platforms brain publishes to, so an account connected early breaks nothing.
            (None, None) => connected_platforms(&app.db, a.team.id, set)
                .await?
                .into_iter()
                .filter(|p| publish::publisher(app, p).is_some())
                .collect(),
        };
        let mut seen = HashSet::new();
        platforms.retain(|p| seen.insert(p.clone()));
        if platforms.is_empty() {
            return Ok(stop(reply(StatusCode::UNPROCESSABLE_ENTITY, "no_accounts")).await);
        }
        let mut problems = Vec::new();
        if input.overrides.keys().any(|p| !platforms.contains(p)) {
            if !validate_only {
                return Ok(reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_override"));
            }
            // No `field`, as the create's own `422` has none.
            problems.push(Problem {
                code: "invalid_override".into(),
                ..Default::default()
            });
        }
        let inputs = platforms
            .into_iter()
            .map(|platform| {
                let o = input.overrides.get(&platform);
                PostInput {
                    social_set_id: Some(set),
                    body: o
                        .and_then(|o| o.body.clone())
                        .unwrap_or_else(|| input.body.clone()),
                    media: o
                        .and_then(|o| o.media.clone())
                        .unwrap_or_else(|| input.media.clone()),
                    // An override with its own media has its own alt texts, never the group's.
                    media_alt: match o.and_then(|o| o.media.as_ref().map(|_| &o.media_alt)) {
                        Some(own) => own.clone(),
                        None => o
                            .and_then(|o| o.media_alt.clone())
                            .or_else(|| input.media_alt.clone()),
                    },
                    thread: o
                        .and_then(|o| o.thread.clone())
                        .unwrap_or_else(|| input.thread.clone()),
                    first_comment: o
                        .and_then(|o| o.first_comment.clone())
                        .or_else(|| input.first_comment.clone()),
                    cover: o
                        .and_then(|o| o.cover.clone())
                        .or_else(|| input.cover.clone()),
                    tiktok: o
                        .and_then(|o| o.tiktok.clone())
                        .or_else(|| input.tiktok.clone().filter(|_| platform == "tiktok")),
                    youtube: o
                        .and_then(|o| o.youtube.clone())
                        .or_else(|| input.youtube.clone().filter(|_| platform == "youtube")),
                    pinterest: o
                        .and_then(|o| o.pinterest.clone())
                        .or_else(|| input.pinterest.clone().filter(|_| platform == "pinterest")),
                    instagram: o
                        .and_then(|o| o.instagram.clone())
                        .or_else(|| input.instagram.clone().filter(|_| platform == "instagram")),
                    utm: o.and_then(|o| o.utm.clone()).or_else(|| input.utm.clone()),
                    // Settled now, like a single post's: its own, the group's, else the team's.
                    short_links: Some(
                        o.and_then(|o| o.short_links)
                            .or(input.short_links)
                            .unwrap_or(a.team.short_links),
                    ),
                    // A platform none of the chosen accounts is on goes to every account of it.
                    account_ids: chosen.as_ref().and_then(|c| {
                        let mine: Vec<Uuid> = c
                            .iter()
                            .filter(|(p, _)| *p == platform)
                            .map(|(_, id)| *id)
                            .collect();
                        (!mine.is_empty()).then_some(Some(mine))
                    }),
                    platform,
                    scheduled_at: input.scheduled_at,
                    queue: false,
                    queue_slot: None,
                    list_id: input.list_id,
                    position: input.position,
                    label_ids: input.label_ids.clone(),
                }
            })
            .collect();
        // Every post passes its own rules before anything is called, and every call is made
        // before anything is written, outside the transaction.
        let skip = input.on_invalid == OnInvalid::Skip;
        let mut checks = examine(app, a, set, inputs, validate_only || skip).await?;
        // The posts that are created follow each other in the list, whatever is left out.
        for (i, c) in (0i32..).zip(checks.iter_mut().filter(|c| c.ok())) {
            c.input.position = c.input.position.map(|p| p.saturating_add(i));
        }
        let group = Uuid::now_v7();
        if validate_only {
            return report(app, a, set, &checks, Some(group), problems).await;
        }
        if checks.iter().all(|c| !c.ok()) || !skip {
            if let Some(res) = first_refusal(&checks) {
                return Ok(res);
            }
        }
        let txn = app.db.begin().await?;
        if let Some(guard) = guard {
            if txn.execute_raw(guard).await?.rows_affected() == 0 {
                return Ok(reply(StatusCode::CONFLICT, "guard_failed"));
            }
        }
        if input.queue {
            let Some(at) = queue::pick(&txn, set, input.queue_slot).await? else {
                return Ok(queue_empty());
            };
            for c in &mut checks {
                c.input.scheduled_at = Some(at.fixed_offset());
            }
        }
        let valid: Vec<&PostInput> = checks.iter().filter(|c| c.ok()).map(|c| &c.input).collect();
        let rows = match insert_all(app, &txn, a, &valid, Some(group)).await? {
            Ok(rows) => rows,
            Err(res) => return Ok(res),
        };
        txn.commit().await?;
        let skipped = if valid.len() < checks.len() {
            let accounts = accounts_in(&app.db, a.team.id, set).await?;
            let left_out = checks.iter().filter(|c| !c.ok());
            left_out.map(|c| c.report(&accounts)).collect()
        } else {
            Vec::new()
        };
        let group = group_json(&app.db, a, group, rows).await?;
        let body = CreatedGroup { group, skipped };
        Ok::<_, DbErr>((StatusCode::CREATED, Json(body)).into_response())
    };
    made.await
        .unwrap_or_else(|e| internal(e, "post group insert"))
}

/// The group's posts with their targets, and how many targets it will have in all.
async fn group_json(
    db: &impl ConnectionTrait,
    a: &Actor,
    group_id: Uuid,
    rows: Vec<posts::Model>,
) -> Result<PostGroup, DbErr> {
    let posts = posts_json(db, a, rows).await?;
    let mut expected_targets = 0;
    for p in &posts {
        expected_targets += if p.targets.is_empty() {
            let in_set = Select::select()
                .column(membership::Column::SocialAccountId)
                .from(membership::Entity)
                .and_where(membership::Column::SocialSetId.eq(p.social_set_id))
                .to_owned();
            let mut sel = social_accounts::Entity::find()
                .filter(social_accounts::Column::TeamId.eq(a.team.id))
                .filter(social_accounts::Column::Provider.eq(&p.platform))
                .filter(social_accounts::Column::Id.in_subquery(in_set));
            if let Some(ids) = &p.account_ids {
                sel = sel.filter(social_accounts::Column::Id.is_in(ids.iter().copied()));
            }
            sel.count(db).await?
        } else {
            p.targets.len() as u64
        };
    }
    Ok(PostGroup {
        group_id,
        posts,
        expected_targets,
    })
}

/// The live posts of a group the caller may see, in creation order.
async fn group_rows(
    db: &impl ConnectionTrait,
    a: &Actor,
    group_id: Uuid,
) -> Result<Vec<posts::Model>, DbErr> {
    posts::Entity::find()
        .filter(posts::Column::GroupId.eq(group_id))
        .filter(posts::Column::TeamId.eq(a.team.id))
        .filter(posts::Column::SocialSetId.in_subquery(live_sets()))
        .filter(in_scope(a))
        .order_by_asc(posts::Column::CreatedAt)
        .order_by_asc(posts::Column::Id)
        .all(db)
        .await
}

/// One post group: its posts with their targets, and `expected_targets`, so a client can tell
/// when every target has reported. `404` for a group of another team, outside a set token's
/// set, or in a deleted set.
#[utoipa::path(get, path = "/post-groups/{group_id}", tag = "posts",
    security(("session" = []), ("api_token" = [])), params(("group_id" = Uuid, Path)),
    responses((status = 200, body = PostGroup), (status = 401, body = Error),
        (status = 404, body = Error)))]
async fn show_group(State(app): State<AppState>, a: Actor, Path(group_id): Path<Uuid>) -> Response {
    let found = async {
        let rows = group_rows(&app.db, &a, group_id).await?;
        if rows.is_empty() {
            return Ok(None);
        }
        group_json(&app.db, &a, group_id, rows).await.map(Some)
    };
    match found.await {
        Ok(Some(g)) => Json(g).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "post group read"),
    }
}

/// The platforms of the team's accounts in `set`, by name.
async fn connected_platforms(
    db: &impl ConnectionTrait,
    team: Uuid,
    set: Uuid,
) -> Result<Vec<String>, DbErr> {
    let in_set = Select::select()
        .column(membership::Column::SocialAccountId)
        .from(membership::Entity)
        .and_where(membership::Column::SocialSetId.eq(set))
        .to_owned();
    social_accounts::Entity::find()
        .select_only()
        .column(social_accounts::Column::Provider)
        .distinct()
        .filter(social_accounts::Column::TeamId.eq(team))
        .filter(social_accounts::Column::Id.in_subquery(in_set))
        .order_by_asc(social_accounts::Column::Provider)
        .into_tuple()
        .all(db)
        .await
}

/// An error answer with `"platform"` added to its JSON body.
async fn naming(res: Response, platform: &str) -> Response {
    let status = res.status();
    let body = to_bytes(res.into_body(), usize::MAX).await.ok();
    let mut v: serde_json::Value = body
        .and_then(|b| serde_json::from_slice(&b).ok())
        .filter(serde_json::Value::is_object)
        .unwrap_or_else(|| serde_json::json!({"error": "internal"}));
    v["platform"] = platform.into();
    (status, Json(v)).into_response()
}

/// Replaces a `draft` or `scheduled` post's set, platform, body, media, thread, first comment, cover and time; anything else
/// is `409 not_editable`. Its repeat rule stays, unless the post becomes a draft or a TikTok post. While the team requires approval, a member's edit of a scheduled post
/// puts it back to `approval: "pending"` and a manager's or a token's leaves it `approved`.
#[utoipa::path(put, path = "/posts/{id}", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body = PostInput,
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
async fn update(
    State(app): State<AppState>,
    a: Actor,
    PostId(id): PostId,
    Body(input): Body<PostInput>,
) -> Response {
    update_post(&app, &a, id, input).await
}

/// The body of `PUT /posts/{id}`, shared with the MCP `update-post` tool.
pub async fn update_post(app: &AppState, a: &Actor, id: Uuid, mut input: PostInput) -> Response {
    if input.queue {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "queue_not_supported");
    }
    let saved = async {
        let Some(found) = find(&app.db, a, id).await? else {
            return Ok(Err(not_found()));
        };
        if !editable(&found.status) {
            return Ok(Err(reply(StatusCode::CONFLICT, "not_editable")));
        }
        // Absent keeps the stored list as it is, gone accounts included (publishing gives each a
        // failed target); only `null` or `[]` resets to every one. The checks see the accounts of
        // the list still in the set, or every account when none is.
        keep_alts(&mut input, &found);
        // An edit that does not say keeps the post's setting; a post from before the setting
        // stays without short links, whatever the team's switch says now.
        input.short_links = Some(input.short_links.or(found.short_links).unwrap_or(false));
        let kept = input
            .account_ids
            .is_none()
            .then(|| found.account_ids.clone());
        if kept.is_some() {
            let stored: Option<Vec<Uuid>> = found
                .account_ids
                .clone()
                .and_then(|v| serde_json::from_value(v).ok());
            let set = input.social_set_id.unwrap_or(found.social_set_id);
            let live = accounts_in(&app.db, a.team.id, set).await?;
            let fits = |id: &Uuid| live.iter().any(|(p, l)| l == id && *p == input.platform);
            input.account_ids = Some(stored.map(|ids| ids.into_iter().filter(fits).collect()));
        }
        let set = match checked_fully(app, a, &input).await? {
            Ok(set) => set,
            Err(res) => return Ok(Err(res)),
        };
        // An edit is a new version: a member's goes back to `pending`, a manager's is approved.
        let (approval, approval_by, approval_at) = approval_for(a, input.scheduled_at.is_some());
        let txn = app.db.begin().await?;
        // Again in the transaction, holding the uploads until it commits.
        if let Some(p) = upload_problem(app, &txn, a, &input).await? {
            return Ok(Err(refusal(&input.platform, &p)));
        }
        // One conditional statement, so a tick claiming the post cannot interleave.
        let mut change = posts::Entity::update_many();
        // Only a scheduled post that is not TikTok's repeats.
        if input.scheduled_at.is_none() || input.platform == "tiktok" {
            change = change.col_expr(posts::Column::Repeat, None::<serde_json::Value>.into());
        }
        let done = change
            .col_expr(posts::Column::SocialSetId, set.into())
            .col_expr(posts::Column::Platform, input.platform.clone().into())
            .col_expr(posts::Column::Body, input.body.clone().into())
            .col_expr(posts::Column::Media, serde_json::json!(input.media).into())
            .col_expr(posts::Column::MediaAlt, stored_alt(&input).into())
            .col_expr(posts::Column::Thread, stored_thread(&input).into())
            .col_expr(posts::Column::FirstComment, stored_comment(&input).into())
            .col_expr(posts::Column::Cover, stored_cover(&input).into())
            .col_expr(posts::Column::Tiktok, stored_tiktok(&input).into())
            .col_expr(posts::Column::Youtube, stored_youtube(&input).into())
            .col_expr(posts::Column::Pinterest, stored_pinterest(&input).into())
            .col_expr(posts::Column::Instagram, stored_instagram(&input).into())
            .col_expr(
                posts::Column::Utm,
                stored_utm(&input, a.team.utm.as_ref(), found.utm.as_ref()).into(),
            )
            .col_expr(posts::Column::ShortLinks, input.short_links.into())
            .col_expr(
                posts::Column::AccountIds,
                kept.unwrap_or_else(|| stored_accounts(&input)).into(),
            )
            .col_expr(posts::Column::Status, status_for(&input).into())
            .col_expr(posts::Column::ScheduledAt, when(&input).into())
            .col_expr(posts::Column::Approval, approval.into())
            .col_expr(posts::Column::ApprovalNote, None::<String>.into())
            .col_expr(posts::Column::ApprovalBy, approval_by.into())
            .col_expr(posts::Column::ApprovalAt, approval_at.into())
            .col_expr(posts::Column::UpdatedAt, Utc::now().fixed_offset().into())
            .filter(posts::Column::Id.eq(id))
            .filter(posts::Column::Status.is_in(["draft", "scheduled"]))
            .filter(in_scope(a))
            .exec(&txn)
            .await?;
        if done.rows_affected == 0 {
            return Ok(Err(reply(StatusCode::CONFLICT, "not_editable")));
        }
        // An edit that leaves it waiting for approval tells the owners and admins once.
        if approval == Some("pending") {
            crate::post_mail::queue_awaiting(&txn, id).await?;
        }
        // A post moved to another set leaves the lists tied to its old set.
        let leave = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM post_list_items i USING post_lists l WHERE i.list_id = l.id \
             AND i.post_id = $1 AND l.social_set_id IS NOT NULL AND l.social_set_id <> $2",
            [id.into(), set.into()],
        );
        txn.execute_raw(leave).await?;
        if let Some(list) = input.list_id {
            let Some(p) = find(&txn, a, id).await? else {
                return Ok(Err(not_found()));
            };
            if let Err(res) = lists::place(&txn, a, list, &p, input.position).await? {
                return Ok(Err(res));
            }
        }
        if let Some(ids) = &input.label_ids {
            if let Err(res) = labels::attach(&txn, a, id, ids).await? {
                return Ok(Err(res));
            }
        }
        txn.commit().await?;
        match find(&app.db, a, id).await? {
            Some(p) => one_json(&app.db, a, p).await.map(Ok),
            None => Ok(Err(not_found())),
        }
    };
    match saved.await {
        Ok(Ok(p)) => Json(p).into_response(),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "post update"),
    }
}

/// Publishes a `draft` or `scheduled` post now: `scheduled_at` becomes now and the post is
/// claimed (`queued`) and sent in the background. `202` with the queued post; poll it for the
/// result. At most 10 publish or take-down calls a minute per user; with scheduled posts, at
/// most 100 published a day per team (`429 publish_quota`). While the team requires approval, a
/// member publishes only an `approved` post: anything else is `403 approval_required`, as is a
/// `rejected` post for anyone, whatever the team requires. A manager's or a token's publish of a
/// `pending` post approves it. A post with a repeat rule yields its next copy here, as when the
/// scheduler takes it: the copy keeps the time of day the post was scheduled at.
#[utoipa::path(post, path = "/posts/{id}/publish", tag = "posts",
    security(("session" = []), ("api_token" = [])), params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 202, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 429, body = Error)))]
async fn publish_now(State(app): State<AppState>, a: Actor, PostId(id): PostId) -> Response {
    if !app.post_limiter.hit(&app.db, a.key()).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    if let Some(res) = crate::controllers::billing::needs_plan(&app, a.team.id).await {
        return res;
    }
    let claimed = async {
        let Some(post) = find(&app.db, &a, id).await? else {
            return Ok(Err(not_found()));
        };
        // A rejection outlives the switch and binds managers too: approve or edit it first.
        let held = a.team.require_approval && !a.role.manages();
        let approval = post.approval.as_deref();
        if approval == Some("rejected") || (held && approval != Some("approved")) {
            return Ok(Err(reply(StatusCode::FORBIDDEN, "approval_required")));
        }
        // A manager publishing a `pending` post approves it.
        let manages = a.role.manages();
        // The claim and its hit of the daily cap (shared with scheduled publishes) commit
        // together. `quota_reserved = $2` keeps a stale read from skipping the reserve.
        let claim = Statement::from_sql_and_values(
            DbBackend::Postgres,
            "UPDATE posts p SET status = 'queued', quota_reserved = true, \
             scheduled_at = now(), updated_at = now(), \
             approval = CASE WHEN $5 AND p.approval = 'pending' THEN 'approved' \
                        ELSE p.approval END, \
             approval_by = CASE WHEN $5 AND p.approval = 'pending' THEN $6 \
                           ELSE p.approval_by END, \
             approval_at = CASE WHEN $5 AND p.approval = 'pending' THEN now() \
                           ELSE p.approval_at END \
             WHERE p.id = $1 AND p.status IN ('draft', 'scheduled') AND p.quota_reserved = $2 \
             AND ($3::uuid IS NULL OR p.social_set_id = $3) \
             AND p.approval IS DISTINCT FROM 'rejected' \
             AND (NOT $4 OR p.approval = 'approved') \
             AND EXISTS (SELECT 1 FROM social_sets s \
                         WHERE s.id = p.social_set_id AND s.deleted_at IS NULL)",
            [
                id.into(),
                post.quota_reserved.into(),
                a.set_id().into(),
                held.into(),
                manages.into(),
                a.user_id.into(),
            ],
        );
        // The claim sets `scheduled_at` to now; a repeat rule counts from the time it had.
        let repeats = post.scheduled_at.map(|at| (id, at));
        let reserved =
            publish::reserve_and(&app.db, a.team.id, post.quota_reserved, claim, repeats).await?;
        match reserved {
            publish::Quota::Reserved => {}
            publish::Quota::Over => {
                return Ok(Err(reply(StatusCode::TOO_MANY_REQUESTS, "publish_quota")))
            }
            publish::Quota::Lost => return Ok(Err(reply(StatusCode::CONFLICT, "not_editable"))),
        }
        match find(&app.db, &a, id).await? {
            Some(p) => one_json(&app.db, &a, p).await.map(Ok),
            None => Ok(Err(not_found())),
        }
    };
    match claimed.await {
        Ok(Ok(p)) => {
            let app = app.clone();
            tokio::spawn(async move {
                if let Err(e) = publish::publish_post(&app, id).await {
                    tracing::error!(error = %e, post = %id, "publish now failed");
                }
            });
            (StatusCode::ACCEPTED, Json(p)).into_response()
        }
        Ok(Err(res)) => res,
        Err(e) => internal(e, "post publish"),
    }
}

/// The body of `PUT` (`rule`) and `DELETE /posts/{id}/repeat`, shared with the MCP
/// `set-post-repeat` and `clear-post-repeat` tools.
pub async fn set_repeat(app: &AppState, a: &Actor, id: Uuid, rule: Option<Repeat>) -> Response {
    let unprocessable = StatusCode::UNPROCESSABLE_ENTITY;
    if let Some(field) = rule.as_ref().and_then(Repeat::invalid) {
        let body = serde_json::json!({"error": "invalid_repeat", "field": field});
        return (unprocessable, Json(body)).into_response();
    }
    // `day` is brain's own note on a copy, never a caller's.
    let rule = rule.map(|r| Repeat {
        day: None,
        time: None,
        ..r
    });
    let saved = async {
        let Some(found) = find(&app.db, a, id).await? else {
            return Ok(not_found());
        };
        if found.status != "scheduled" {
            return Ok(reply(StatusCode::CONFLICT, "not_scheduled"));
        }
        if rule.is_some() && found.platform == "tiktok" {
            return Ok(reply(unprocessable, "repeat_not_supported"));
        }
        // The post and the other scheduled posts of its group: one edit, by this actor.
        let mut which = Condition::any().add(posts::Column::Id.eq(id));
        if let Some(group) = found.group_id {
            which = which.add(posts::Column::GroupId.eq(group));
        }
        let (approval, approval_by, approval_at) = approval_for(a, true);
        let mut change = posts::Entity::update_many();
        if rule.is_some() {
            change = change.filter(posts::Column::Platform.ne("tiktok"));
        }
        let txn = app.db.begin().await?;
        library::lock(&txn, "repeats", a.team.id).await?;
        let done = change
            .col_expr(posts::Column::Repeat, rule.map(|r| r.stored()).into())
            .col_expr(posts::Column::Approval, approval.into())
            .col_expr(posts::Column::ApprovalNote, None::<String>.into())
            .col_expr(posts::Column::ApprovalBy, approval_by.into())
            .col_expr(posts::Column::ApprovalAt, approval_at.into())
            .col_expr(posts::Column::UpdatedAt, Utc::now().fixed_offset().into())
            .filter(which)
            .filter(posts::Column::TeamId.eq(a.team.id))
            .filter(posts::Column::SocialSetId.in_subquery(live_sets()))
            .filter(posts::Column::Status.eq("scheduled"))
            .filter(in_scope(a))
            .exec(&txn)
            .await?;
        // Zero: a tick took the post meanwhile.
        if done.rows_affected == 0 {
            return Ok(reply(StatusCode::CONFLICT, "not_scheduled"));
        }
        let repeating = posts::Entity::find()
            .filter(posts::Column::TeamId.eq(a.team.id))
            .filter(posts::Column::Repeat.is_not_null())
            .count(&txn)
            .await?;
        // Dropping the transaction undoes the change.
        if repeating > MAX_REPEATS {
            return Ok(reply(unprocessable, "too_many_repeats"));
        }
        txn.commit().await?;
        match find(&app.db, a, id).await? {
            Some(p) => Ok(Json(one_json(&app.db, a, p).await?).into_response()),
            None => Ok(not_found()),
        }
    };
    saved
        .await
        .unwrap_or_else(|e: DbErr| internal(e, "post repeat"))
}

/// Makes a `scheduled` post repeat: when it is taken to publish (by the scheduler or publish
/// now), the next copy is scheduled `interval` days, weeks or months later (a month keeps the
/// day of the month and the time in UTC, or uses the month's last day; a time already past is
/// skipped), carrying the rule with `remaining` one lower, and this post's rule is cleared. A
/// post with `remaining: 1` yields its last copy, which has no rule, so `remaining: N` makes N
/// copies in all. No copy is made once the next time is after `until`. The copy has the post's
/// set, platform, content and `approval`, is in no list and has no public page; copies of one
/// group share a new `group_id`.
///
/// The rule is set on every other `scheduled` post of the post's group too. Any member may set
/// it; it counts as an edit, so a member's puts the posts back to `approval: "pending"` while
/// the team requires approval. `409 not_scheduled` for a post that is not `scheduled`, `422
/// repeat_not_supported` for a TikTok post (TikTok needs a person to confirm every post), `422
/// {"error":"invalid_repeat","field"}` for a value out of range, `422 too_many_repeats` over 200
/// posts with a rule per team.
#[utoipa::path(put, path = "/posts/{id}/repeat", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body = Repeat,
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
async fn put_repeat(
    State(app): State<AppState>,
    a: Actor,
    PostId(id): PostId,
    Body(rule): Body<Repeat>,
) -> Response {
    set_repeat(&app, &a, id, Some(rule)).await
}

/// Clears the repeat rule of a `scheduled` post and of the other `scheduled` posts of its
/// group; an edit like setting one. `409 not_scheduled` for any other post.
#[utoipa::path(delete, path = "/posts/{id}/repeat", tag = "posts",
    security(("session" = []), ("api_token" = [])),
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error)))]
async fn delete_repeat(State(app): State<AppState>, a: Actor, PostId(id): PostId) -> Response {
    set_repeat(&app, &a, id, None).await
}

/// Deletes a post. `draft`, `scheduled` or `failed` (nothing of it is on any network): removed
/// (`204`). `published`: taken down from every account and kept as `deleted` (`200`); when an
/// account cannot take it down, `422 {"error":"takedown_failed","message"}` says what to do, and
/// a retry only tries what is still up. `queued`: `409 not_deletable`.
#[utoipa::path(delete, path = "/posts/{id}", tag = "posts",
    security(("session" = []), ("api_token" = [])), params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 204), (status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error), (status = 429, body = Error)))]
async fn destroy(State(app): State<AppState>, a: Actor, PostId(id): PostId) -> Response {
    delete_post(&app, &a, id).await
}

/// Takes a `published` post down and frees its media once it is gone. `Ok(Err(message))` says
/// what stayed up and what to do about it; a retry only tries what is still up.
async fn take_down(app: &AppState, post: &posts::Model) -> Result<Result<(), String>, DbErr> {
    let problems = publish::takedown(app, post).await?;
    if !problems.is_empty() {
        return Ok(Err(problems.join(" ")));
    }
    app.media.release_post(&app.db, post.id).await;
    Ok(Ok(()))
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

/// Takes down every `published` post of a group, one after another, and answers `200` with
/// what happened to each platform in `results`, failures included: one platform that cannot
/// be taken down (TikTok has no delete call) does not stop the others. A post already taken
/// down is not called again, and a target that came down stays down, so calling this again
/// only tries what is still up. At most 10 publish, retry or take-down calls a minute per user;
/// the whole group counts as one.
#[utoipa::path(post, path = "/post-groups/{group_id}/takedown", tag = "posts",
    security(("session" = []), ("api_token" = [])),
    params(("group_id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = GroupTakedown), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 429, body = Error)))]
async fn takedown_group(
    State(app): State<AppState>,
    a: Actor,
    Path(group_id): Path<Uuid>,
) -> Response {
    takedown_post_group(&app, &a, group_id).await
}

/// The body of `POST /post-groups/{group_id}/takedown`, shared with the MCP
/// `takedown-post-group` tool.
pub async fn takedown_post_group(app: &AppState, a: &Actor, group_id: Uuid) -> Response {
    let done = async {
        let found = group_rows(&app.db, a, group_id).await?;
        if found.is_empty() {
            return Ok(not_found());
        }
        let published = found.iter().any(|p| p.status == "published");
        if published && !app.post_limiter.hit(&app.db, a.key()).await {
            return Ok(reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
        }
        let mut results = Vec::new();
        for p in &found {
            let (state, message) = match p.status.as_str() {
                "published" => match take_down(app, p).await? {
                    Ok(()) => ("taken_down", None),
                    Err(message) => ("failed", Some(message)),
                },
                "deleted" => ("already_gone", None),
                _ => ("not_published", None),
            };
            results.push(TakedownResult {
                post_id: p.id,
                platform: p.platform.clone(),
                state: state.into(),
                message,
            });
        }
        let rows = group_rows(&app.db, a, group_id).await?;
        let group = group_json(&app.db, a, group_id, rows).await?;
        Ok::<_, DbErr>(Json(GroupTakedown { group, results }).into_response())
    };
    done.await
        .unwrap_or_else(|e| internal(e, "post group takedown"))
}

/// The body of `DELETE /posts/{id}`, shared with the MCP `delete-post` tool.
pub async fn delete_post(app: &AppState, a: &Actor, id: Uuid) -> Response {
    let found = match find(&app.db, a, id).await {
        Ok(Some(p)) => p,
        Ok(None) => return not_found(),
        Err(e) => return internal(e, "post read"),
    };
    match found.status.as_str() {
        "draft" | "scheduled" | "failed" => {
            let gone = posts::Entity::delete_many()
                .filter(posts::Column::Id.eq(id))
                .filter(posts::Column::Status.is_in(["draft", "scheduled", "failed"]))
                // A failed post some of whose targets are up (a retry after a partial send) stays:
                // deleting it would lose what to take down.
                .filter(sea_orm::sea_query::Expr::cust(
                    "(posts.status <> 'failed' OR NOT EXISTS (SELECT 1 FROM post_targets t \
                     WHERE t.post_id = posts.id AND t.remote_id IS NOT NULL))",
                ))
                .filter(in_scope(a))
                .exec(&app.db)
                .await;
            match gone {
                Ok(r) if r.rows_affected == 1 => {
                    app.media.release_post(&app.db, id).await;
                    StatusCode::NO_CONTENT.into_response()
                }
                Ok(_) => reply(StatusCode::CONFLICT, "not_deletable"),
                Err(e) => internal(e, "post delete"),
            }
        }
        "published" | "deleted" => {
            if found.status == "published" {
                if !app.post_limiter.hit(&app.db, a.key()).await {
                    return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
                }
                match take_down(app, &found).await {
                    Ok(Ok(())) => {}
                    // 422, never 502: a proxy may swap a 502 body for its own page.
                    Ok(Err(message)) => {
                        let body = serde_json::json!({
                            "error": "takedown_failed",
                            "message": message,
                        });
                        return (StatusCode::UNPROCESSABLE_ENTITY, Json(body)).into_response();
                    }
                    Err(e) => return internal(e, "post takedown"),
                }
            }
            match find(&app.db, a, id).await {
                Ok(Some(p)) => match one_json(&app.db, a, p).await {
                    Ok(p) => Json(p).into_response(),
                    Err(e) => internal(e, "post read"),
                },
                Ok(None) => not_found(),
                Err(e) => internal(e, "post read"),
            }
        }
        _ => reply(StatusCode::CONFLICT, "not_deletable"),
    }
}

/// `preflight` of a saved post before a retry sends it again: a post that can only fail again
/// (a file over the limit, a TikTok level no longer offered) answers `422` and stays as it is.
async fn preflight_saved(
    app: &AppState,
    a: &Actor,
    p: &posts::Model,
) -> Result<Option<Response>, DbErr> {
    // Only a settled post with retryable targets goes out again, to those targets' accounts; the
    // rest answer as `requeue` says (`publish_in_progress`, `nothing_to_retry`), unchanged.
    let targets = post_targets::Entity::find()
        .filter(post_targets::Column::PostId.eq(p.id))
        .all(&app.db)
        .await?;
    let busy = targets
        .iter()
        .any(|t| t.status == "pending" || t.status == "publishing");
    let again: Vec<Uuid> = targets
        .iter()
        .filter(|t| publish::retryable(t, p))
        .filter_map(|t| t.social_account_id)
        .collect();
    if busy || again.is_empty() || !matches!(p.status.as_str(), "published" | "failed") {
        return Ok(None);
    }
    let media: Vec<String> = serde_json::from_value(p.media.clone()).unwrap_or_default();
    let thread: Vec<ThreadPart> = serde_json::from_value(p.thread.clone()).unwrap_or_default();
    let tiktok: Option<tiktok::Options> = p
        .tiktok
        .clone()
        .and_then(|v| serde_json::from_value(v).ok());
    let pinterest: Option<pinterest::Options> = p
        .pinterest
        .clone()
        .and_then(|v| serde_json::from_value(v).ok());
    let d = Draft {
        platform: &p.platform,
        body: &p.body,
        media: &media,
        thread: &thread,
        cover: p.cover.as_deref(),
        tiktok: tiktok.as_ref(),
        pinterest: pinterest.as_ref(),
    };
    preflight(app, a, p.social_set_id, d, Some(&again)).await
}

/// Re-queues the retryable targets of the posts `ids` in one transaction and returns the posts
/// to publish. Retryable: `failed` targets of `published` or `failed` posts (never a
/// `published` one), those cut off midway through a thread continuing after the parts already out.
/// Nothing changes unless every post is settled: `409 publish_in_progress` while a post is
/// `queued` or a target is `pending` or `publishing`, `409 nothing_to_retry` without a
/// retryable target.
async fn requeue(
    app: &AppState,
    a: &Actor,
    ids: &[Uuid],
) -> Result<Result<(Vec<Uuid>, Vec<SkippedTarget>), Response>, DbErr> {
    let txn = app.db.begin().await?;
    // The rows are locked, so two retries (or a retry and a settle) cannot interleave.
    let rows = posts::Entity::find()
        .filter(posts::Column::Id.is_in(ids.iter().copied()))
        .filter(posts::Column::TeamId.eq(a.team.id))
        .filter(posts::Column::SocialSetId.in_subquery(live_sets()))
        .filter(in_scope(a))
        .order_by_asc(posts::Column::Id)
        .lock_exclusive()
        .all(&txn)
        .await?;
    if rows.len() != ids.len() {
        return Ok(Err(not_found()));
    }
    let targets = post_targets::Entity::find()
        .filter(post_targets::Column::PostId.is_in(ids.iter().copied()))
        .all(&txn)
        .await?;
    let busy = rows.iter().any(|p| p.status == "queued")
        || targets
            .iter()
            .any(|t| t.status == "pending" || t.status == "publishing");
    if busy {
        return Ok(Err(reply(StatusCode::CONFLICT, "publish_in_progress")));
    }
    let mut again = Vec::new();
    let mut posts = Vec::new();
    let mut skipped = Vec::new();
    for t in &targets {
        let post = rows.iter().find(|p| p.id == t.post_id);
        if let Some(p) = post.filter(|p| p.status == "published" || p.status == "failed") {
            if publish::retryable(t, p) {
                again.push(t.id);
                posts.push(p.id);
            } else if publish::resendable(t, p) {
                skipped.push(SkippedTarget {
                    target_id: t.id,
                    post_id: p.id,
                    social_account_id: t.social_account_id,
                    reason: "outcome_unknown".into(),
                    error: t.error.clone(),
                });
            }
        }
    }
    posts.sort();
    posts.dedup();
    if again.is_empty() && skipped.is_empty() {
        return Ok(Err(reply(StatusCode::CONFLICT, "nothing_to_retry")));
    }
    if again.is_empty() {
        let body = serde_json::json!({
            "error": "outcome_unknown",
            "message": "Every failed target may already have posted. Check each account on the \
                        platform; nothing was sent again.",
            "targets": skipped,
        });
        return Ok(Err((StatusCode::CONFLICT, Json(body)).into_response()));
    }
    let now = Utc::now().fixed_offset();
    post_targets::Entity::update_many()
        .col_expr(post_targets::Column::Status, "pending".into())
        .col_expr(post_targets::Column::Error, Option::<String>::None.into())
        // A stale time of the automatic retry would show "Retrying at" for a time gone, and
        // make `begin` start a second run of the post at once.
        .col_expr(
            post_targets::Column::RetryAt,
            Option::<chrono::DateTime<chrono::FixedOffset>>::None.into(),
        )
        .col_expr(post_targets::Column::UpdatedAt, now.into())
        .filter(post_targets::Column::Id.is_in(again))
        .exec(&txn)
        .await?;
    posts::Entity::update_many()
        .col_expr(posts::Column::Status, "queued".into())
        .col_expr(posts::Column::UpdatedAt, now.into())
        .filter(posts::Column::Id.is_in(posts.iter().copied()))
        .exec(&txn)
        .await?;
    txn.commit().await?;
    Ok(Ok((posts, skipped)))
}

/// Sends the posts `ids` (queued by `requeue`) in the background, each target once.
fn publish_in_background(app: &AppState, ids: Vec<Uuid>) {
    for id in ids {
        let app = app.clone();
        tokio::spawn(async move {
            if let Err(e) = publish::publish_post(&app, id).await {
                tracing::error!(error = %e, post = %id, "retry failed");
            }
        });
    }
}

/// Publishes a `published` or `failed` post's `failed` targets again; `202` with the queued
/// post, poll it for the result. A `published` target is never sent again, and no target is
/// added for an account that joined the set since the first publish. A target that failed
/// midway through a thread goes on after the parts already out; any other starts over, with the
/// first comment and cover as the post says. A failure that may already have posted (a
/// timeout, a run cut off, a platform that never said it was done) is not sent again: it is
/// listed in `skipped_targets`, and when nothing else failed the answer is `409
/// outcome_unknown` with those `targets` and a message to check the account on the platform.
/// `409 publish_in_progress` while the post is `queued` or a target is `pending` or
/// `publishing`, `409 nothing_to_retry` when no target failed. At most 10 publish, retry or
/// take-down calls a minute per user. A retry does not count against the daily publish cap
/// again. Webhooks: a target fires `post.target.failed` once, so a retry that fails again sends
/// no second one.
#[utoipa::path(post, path = "/posts/{id}/retry", tag = "posts",
    security(("session" = []), ("api_token" = [])),
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 202, body = PostRetry), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 429, body = Error)))]
async fn retry_post(State(app): State<AppState>, a: Actor, PostId(id): PostId) -> Response {
    if !app.post_limiter.hit(&app.db, a.key()).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    if let Some(res) = crate::controllers::billing::needs_plan(&app, a.team.id).await {
        return res;
    }
    let done = async {
        let Some(found) = find(&app.db, &a, id).await? else {
            return Ok(not_found());
        };
        if let Some(res) = preflight_saved(&app, &a, &found).await? {
            return Ok(res);
        }
        let (queued, skipped_targets) = match requeue(&app, &a, &[id]).await? {
            Ok(q) => q,
            Err(res) => return Ok(res),
        };
        let Some(p) = find(&app.db, &a, id).await? else {
            return Ok(not_found());
        };
        let p = one_json(&app.db, &a, p).await?;
        publish_in_background(&app, queued);
        let body = PostRetry {
            post: p,
            skipped_targets,
        };
        Ok::<_, DbErr>((StatusCode::ACCEPTED, Json(body)).into_response())
    };
    done.await.unwrap_or_else(|e| internal(e, "post retry"))
}

/// `POST /posts/{id}/retry` for every post of a group at once: all or nothing, so `409
/// publish_in_progress` when any post of the group is still going out. Posts with nothing to
/// retry stay as they are; `409 nothing_to_retry` when none has a failed target, `409
/// outcome_unknown` when the only failures may already have posted. `202` with the group and
/// the `skipped_targets`.
#[utoipa::path(post, path = "/post-groups/{group_id}/retry", tag = "posts",
    security(("session" = []), ("api_token" = [])),
    params(("group_id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 202, body = GroupRetry), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 429, body = Error)))]
async fn retry_group(
    State(app): State<AppState>,
    a: Actor,
    Path(group_id): Path<Uuid>,
) -> Response {
    if !app.post_limiter.hit(&app.db, a.key()).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    if let Some(res) = crate::controllers::billing::needs_plan(&app, a.team.id).await {
        return res;
    }
    let done = async {
        let found = group_rows(&app.db, &a, group_id).await?;
        if found.is_empty() {
            return Ok(not_found());
        }
        for p in &found {
            if let Some(res) = preflight_saved(&app, &a, p).await? {
                return Ok(res);
            }
        }
        let ids: Vec<Uuid> = found.iter().map(|p| p.id).collect();
        let (queued, skipped_targets) = match requeue(&app, &a, &ids).await? {
            Ok(q) => q,
            Err(res) => return Ok(res),
        };
        let rows = group_rows(&app.db, &a, group_id).await?;
        let group = group_json(&app.db, &a, group_id, rows).await?;
        publish_in_background(&app, queued);
        let body = GroupRetry {
            group,
            skipped_targets,
        };
        Ok::<_, DbErr>((StatusCode::ACCEPTED, Json(body)).into_response())
    };
    done.await
        .unwrap_or_else(|e| internal(e, "post group retry"))
}

/// The note of an approve or reject body: no body at all, or `{"note"}`. `Err` is the `422`'s
/// code.
fn decision(body: &[u8]) -> Result<Option<String>, &'static str> {
    if body.is_empty() {
        return Ok(None);
    }
    serde_json::from_slice::<Decision>(body)
        .map(|d| d.note)
        .map_err(|_| "invalid_body")
}

/// A note as saved: trimmed, blank is none. `Err` is the `422`'s code, over the limit.
fn stored_note(note: Option<String>) -> Result<Option<String>, &'static str> {
    let note = note.as_deref().map(str::trim).filter(|n| !n.is_empty());
    if note.is_some_and(|n| n.chars().count() > MAX_NOTE_CHARS) {
        return Err("invalid_note");
    }
    Ok(note.map(str::to_owned))
}

/// Approves or rejects the caller's posts matching `which` that are `scheduled` and have an
/// approval, in one statement, and returns them in creation order. The notice to each post's
/// author is queued in the same transaction, once per decision.
async fn decide(
    db: &DatabaseConnection,
    a: &Actor,
    which: Condition,
    approve: bool,
    note: Option<String>,
) -> Result<Vec<posts::Model>, DbErr> {
    let now = Utc::now().fixed_offset();
    let to = if approve { "approved" } else { "rejected" };
    let txn = db.begin().await?;
    let mut rows = posts::Entity::update_many()
        .col_expr(posts::Column::Approval, to.into())
        .col_expr(posts::Column::ApprovalNote, note.into())
        .col_expr(posts::Column::ApprovalBy, a.user_id.into())
        .col_expr(posts::Column::ApprovalAt, now.into())
        .col_expr(posts::Column::UpdatedAt, now.into())
        .filter(which)
        .filter(posts::Column::TeamId.eq(a.team.id))
        .filter(posts::Column::SocialSetId.in_subquery(live_sets()))
        .filter(in_scope(a))
        .filter(posts::Column::Status.eq("scheduled"))
        .filter(posts::Column::Approval.is_not_null())
        .exec_with_returning(&txn)
        .await?;
    rows.sort_by_key(|p| (p.created_at, p.id));
    for p in &rows {
        crate::post_mail::queue_decision(
            &txn,
            p.id,
            approve,
            p.approval_note.as_deref(),
            p.approval_by,
        )
        .await?;
    }
    txn.commit().await?;
    Ok(rows)
}

/// The body of the approve and reject routes of one post, shared with the MCP `approve-post`
/// and `reject-post` tools.
pub async fn decide_post(
    app: &AppState,
    a: &Actor,
    id: Uuid,
    approve: bool,
    note: Option<String>,
) -> Response {
    let note = match stored_note(note) {
        Ok(note) => note,
        Err(code) => return reply(StatusCode::UNPROCESSABLE_ENTITY, code),
    };
    if !a.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let done = async {
        if find(&app.db, a, id).await?.is_none() {
            return Ok(not_found());
        }
        let which = Condition::all().add(posts::Column::Id.eq(id));
        let mut rows = decide(&app.db, a, which, approve, note).await?;
        let Some(p) = rows.pop() else {
            return Ok(reply(StatusCode::CONFLICT, "not_awaiting_approval"));
        };
        Ok::<_, DbErr>(Json(one_json(&app.db, a, p).await?).into_response())
    };
    done.await.unwrap_or_else(|e| internal(e, "post approval"))
}

async fn decide_group(
    app: &AppState,
    a: &Actor,
    group_id: Uuid,
    approve: bool,
    body: &[u8],
) -> Response {
    let note = match decision(body).and_then(stored_note) {
        Ok(note) => note,
        Err(code) => return reply(StatusCode::UNPROCESSABLE_ENTITY, code),
    };
    if !a.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let done = async {
        if group_rows(&app.db, a, group_id).await?.is_empty() {
            return Ok(not_found());
        }
        let which = Condition::all().add(posts::Column::GroupId.eq(group_id));
        let rows = decide(&app.db, a, which, approve, note).await?;
        if rows.is_empty() {
            return Ok(reply(StatusCode::CONFLICT, "not_awaiting_approval"));
        }
        let posts = posts_json(&app.db, a, rows).await?;
        Ok::<_, DbErr>(Json(DecidedPosts { posts }).into_response())
    };
    done.await
        .unwrap_or_else(|e| internal(e, "post group approval"))
}

/// Approves a `scheduled` post that is `pending`, `rejected` or already `approved`, with an
/// optional `{"note"}` (trimmed, at most 500 characters, else `422 invalid_note`); it goes out
/// on the next tick, even when its time has passed. Owners and admins only (`403 forbidden`); an
/// API token acts as an admin, with `approval_by` null. Any other post is `409
/// not_awaiting_approval`.
#[utoipa::path(post, path = "/posts/{id}/approve", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body(content = Option<Decision>),
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
async fn approve(
    State(app): State<AppState>,
    a: Actor,
    PostId(id): PostId,
    body: Bytes,
) -> Response {
    match decision(&body) {
        Ok(note) => decide_post(&app, &a, id, true, note).await,
        Err(code) => reply(StatusCode::UNPROCESSABLE_ENTITY, code),
    }
}

/// Rejects a post, as `POST /posts/{id}/approve` approves one: it stays `scheduled` and is held
/// back while the team requires approval, until it is approved.
#[utoipa::path(post, path = "/posts/{id}/reject", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body(content = Option<Decision>),
    params(("id" = String, Path, description = ID_PARAM), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
async fn reject(
    State(app): State<AppState>,
    a: Actor,
    PostId(id): PostId,
    body: Bytes,
) -> Response {
    match decision(&body) {
        Ok(note) => decide_post(&app, &a, id, false, note).await,
        Err(code) => reply(StatusCode::UNPROCESSABLE_ENTITY, code),
    }
}

/// `POST /posts/{id}/approve` for every `scheduled` post of a group that has an approval, all
/// at once: `200 {"posts"}` with the posts it approved, `409 not_awaiting_approval` when there
/// is none.
#[utoipa::path(post, path = "/post-groups/{group_id}/approve", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body(content = Option<Decision>),
    params(("group_id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = DecidedPosts), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
async fn approve_group(
    State(app): State<AppState>,
    a: Actor,
    Path(group_id): Path<Uuid>,
    body: Bytes,
) -> Response {
    decide_group(&app, &a, group_id, true, &body).await
}

/// `POST /posts/{id}/reject` for every `scheduled` post of a group that has an approval.
#[utoipa::path(post, path = "/post-groups/{group_id}/reject", tag = "posts",
    security(("session" = []), ("api_token" = [])), request_body(content = Option<Decision>),
    params(("group_id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 200, body = DecidedPosts), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error)))]
async fn reject_group(
    State(app): State<AppState>,
    a: Actor,
    Path(group_id): Path<Uuid>,
    body: Bytes,
) -> Response {
    decide_group(&app, &a, group_id, false, &body).await
}

/// How long a refresh waits for the platforms before it answers with what it has.
const REFRESH_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Reads the post's metrics from its platforms now and returns the post. At most once a minute
/// per post: `429 refreshed_recently`. A post with nothing to read (not published, a platform
/// without metrics, an account that needs a reconnect) comes back as it is.
#[utoipa::path(post, path = "/posts/{id}/metrics/refresh", tag = "posts",
    security(("session" = []), ("api_token" = [])), params(("id" = String, Path, description = ID_PARAM)),
    responses((status = 200, body = Post), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 429, body = Error)))]
async fn refresh_metrics(State(app): State<AppState>, a: Actor, PostId(id): PostId) -> Response {
    let done = async {
        let Some(post) = find(&app.db, &a, id).await? else {
            return Ok(not_found());
        };
        let rows = metrics::of_post(&app.db, id).await?;
        if !rows.is_empty() && rows.iter().all(|d| d.recent) {
            return Ok(reply(StatusCode::TOO_MANY_REQUESTS, "refreshed_recently"));
        }
        let until = tokio::time::Instant::now() + REFRESH_WAIT;
        // Cut off at the wait: what was not read by then is read by the next round.
        let _ = tokio::time::timeout_at(until, metrics::read(&app, rows, until)).await;
        one_json(&app.db, &a, post)
            .await
            .map(|p| Json(p).into_response())
    };
    match done.await {
        Ok(res) => res,
        Err::<_, DbErr>(e) => internal(e, "metrics refresh"),
    }
}

/// Events one page of a post's timeline holds at most.
const MAX_EVENTS: u64 = 200;
/// Events a page holds when `limit` is not given.
const EVENT_PAGE: u64 = 50;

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

/// What narrows a page of a post's timeline.
#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct EventQuery {
    /// 1 to 200; 50 by default.
    pub limit: Option<u64>,
    /// `next_cursor` of the previous page.
    pub cursor: Option<String>,
}

fn event_cursor(at: DateTime<FixedOffset>, id: Uuid) -> String {
    let at = at.to_rfc3339_opts(SecondsFormat::Micros, true);
    URL_SAFE_NO_PAD.encode(format!("{at}|{id}"))
}

fn event_after(cursor: &str) -> Option<(DateTime<FixedOffset>, Uuid)> {
    let raw = String::from_utf8(URL_SAFE_NO_PAD.decode(cursor).ok()?).ok()?;
    let (at, id) = raw.split_once('|')?;
    Some((DateTime::parse_from_rfc3339(at).ok()?, id.parse().ok()?))
}

/// A post's real timeline: what the publisher did, newest first, a page at a time. Any member
/// of the team reads it (a token within its set, like the post it names); another team's post
/// is a `404`.
#[utoipa::path(get, path = "/posts/{id}/events", tag = "posts",
    security(("session" = []), ("api_token" = [])),
    params(("id" = String, Path, description = ID_PARAM), EventQuery),
    responses((status = 200, body = PostEventPage), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error)))]
async fn events(
    State(app): State<AppState>,
    a: Actor,
    PostId(id): PostId,
    q: Result<Query<EventQuery>, QueryRejection>,
) -> Response {
    let Ok(Query(q)) = q else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    };
    let limit = q.limit.unwrap_or(EVENT_PAGE);
    let cursor = q.cursor.as_deref().map(event_after);
    let cursor_ok = cursor.is_none_or(|c| c.is_some());
    if !(1..=MAX_EVENTS).contains(&limit) || !cursor_ok {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_query");
    }
    let found = async {
        if find(&app.db, &a, id).await?.is_none() {
            return Ok::<Option<PostEventPage>, DbErr>(None);
        }
        let mut values = vec![id.into()];
        let mut sql = String::from(
            "SELECT id, kind, detail, target_id, created_at FROM post_events \
             WHERE post_id = $1",
        );
        if let Some((at, after)) = cursor.flatten() {
            values.push(at.into());
            values.push(after.into());
            let n = values.len();
            sql += &format!(" AND (created_at, id) < (${}, ${n})", n - 1);
        }
        values.push(((limit + 1) as i64).into());
        sql += &format!(" ORDER BY created_at DESC, id DESC LIMIT ${}", values.len());
        let stmt = Statement::from_sql_and_values(DbBackend::Postgres, &sql, values);
        let mut rows = app.db.query_all_raw(stmt).await?;
        let more = rows.len() as u64 > limit;
        rows.truncate(limit as usize);
        let events = rows
            .iter()
            .map(|r| {
                Ok(PostEvent {
                    id: r.try_get("", "id")?,
                    kind: r.try_get("", "kind")?,
                    detail: r.try_get("", "detail")?,
                    target_id: r.try_get("", "target_id")?,
                    created_at: r.try_get("", "created_at")?,
                })
            })
            .collect::<Result<Vec<_>, DbErr>>()?;
        let next_cursor = more
            .then(|| events.last().map(|e| event_cursor(e.created_at, e.id)))
            .flatten();
        Ok(Some(PostEventPage {
            events,
            next_cursor,
        }))
    };
    match found.await {
        Ok(Some(page)) => Json(page).into_response(),
        Ok(None) => not_found(),
        Err(e) => internal(e, "post events"),
    }
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(refresh_metrics))
        .routes(routes!(events))
        .routes(routes!(list, create))
        .routes(routes!(show, update, destroy))
        .routes(routes!(publish_now))
        .routes(routes!(retry_post))
        .routes(routes!(approve))
        .routes(routes!(reject))
        .routes(routes!(put_repeat, delete_repeat))
}

/// `POST /post-groups`, apart so it can take a larger body than the rest of `/v1`.
pub fn groups_api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(create_group))
        .routes(routes!(show_group))
        .routes(routes!(retry_group))
        .routes(routes!(takedown_group))
        .routes(routes!(approve_group))
        .routes(routes!(reject_group))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{v1, Route};
    vec![
        Route::get("/v1/posts", v1(super::MAX_GROUP_BODY_BYTES), list),
        Route::get("/v1/posts/{id}", v1(super::MAX_GROUP_BODY_BYTES), show),
        Route::get(
            "/v1/post-groups/{group_id}",
            v1(super::MAX_GROUP_BODY_BYTES),
            show_group,
        ),
        Route::get(
            "/v1/posts/{id}/events",
            v1(super::MAX_GROUP_BODY_BYTES),
            events,
        ),
        Route::post("/v1/posts", v1(super::MAX_GROUP_BODY_BYTES), create),
        Route::post(
            "/v1/post-groups",
            v1(super::MAX_GROUP_BODY_BYTES),
            create_group,
        ),
        Route::put("/v1/posts/{id}", v1(super::MAX_GROUP_BODY_BYTES), update),
        Route::post(
            "/v1/posts/{id}/publish",
            v1(super::MAX_GROUP_BODY_BYTES),
            publish_now,
        ),
        Route::put(
            "/v1/posts/{id}/repeat",
            v1(super::MAX_GROUP_BODY_BYTES),
            put_repeat,
        ),
        Route::delete(
            "/v1/posts/{id}/repeat",
            v1(super::MAX_GROUP_BODY_BYTES),
            delete_repeat,
        ),
        Route::delete("/v1/posts/{id}", v1(super::MAX_GROUP_BODY_BYTES), destroy),
        Route::post(
            "/v1/post-groups/{group_id}/takedown",
            v1(super::MAX_GROUP_BODY_BYTES),
            takedown_group,
        ),
        Route::post(
            "/v1/posts/{id}/retry",
            v1(super::MAX_GROUP_BODY_BYTES),
            retry_post,
        ),
        Route::post(
            "/v1/post-groups/{group_id}/retry",
            v1(super::MAX_GROUP_BODY_BYTES),
            retry_group,
        ),
        Route::post(
            "/v1/posts/{id}/approve",
            v1(super::MAX_GROUP_BODY_BYTES),
            approve,
        ),
        Route::post(
            "/v1/posts/{id}/reject",
            v1(super::MAX_GROUP_BODY_BYTES),
            reject,
        ),
        Route::post(
            "/v1/post-groups/{group_id}/approve",
            v1(super::MAX_GROUP_BODY_BYTES),
            approve_group,
        ),
        Route::post(
            "/v1/post-groups/{group_id}/reject",
            v1(super::MAX_GROUP_BODY_BYTES),
            reject_group,
        ),
        Route::post(
            "/v1/posts/{id}/metrics/refresh",
            v1(super::MAX_GROUP_BODY_BYTES),
            refresh_metrics,
        ),
    ]
}

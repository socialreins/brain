//! What `posts` accepts: the bodies and queries its handlers read.
use crate::http::handlers::posts::ThreadPart;
use crate::http::handlers::queue;
use crate::services::connectors::{meta, pinterest, tiktok, youtube};
use chrono::{DateTime, FixedOffset};
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::BTreeMap;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// A post named by its `id` (a UUID string) or its `number` (an integer), as the MCP tools take it.
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum PostRef {
    Id(Uuid),
    Number(i64),
    /// A number sent as text, which some MCP clients do.
    Text(String),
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
    #[serde(default, deserialize_with = "crate::http::requests::teams::present")]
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
    pub utm: Option<crate::services::utm::Template>,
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
    pub utm: Option<crate::services::utm::Template>,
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
    pub utm: Option<crate::services::utm::Template>,
    pub short_links: Option<bool>,
}

/// The body of a create route, and whether it carries a `validate_only` key (any value).
/// The flag is a query parameter here and an argument of the MCP tools, so a body that has it
/// is refused: ignoring it would create for real what the caller only meant to check.
#[derive(Deserialize)]
pub struct Creating<T> {
    #[serde(flatten)]
    pub input: T,
    #[serde(default, deserialize_with = "present")]
    pub validate_only: bool,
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

fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    serde::de::IgnoredAny::deserialize(d).map(|_| true)
}

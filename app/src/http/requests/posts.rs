//! What `posts` accepts: the bodies and queries its handlers read.
use crate::http::handlers::queue;
use crate::http::resources::posts::Problem;
use crate::services::connectors::{meta, pinterest, tiktok, youtube};
use chrono::{DateTime, FixedOffset, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use socialreins_core::post;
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
    ///
    /// `{{post:<number>}}` mentions one of the team's own posts. The token is never sent and
    /// counts toward no limit. When that post (or its copy in the same group) is published on
    /// the same account, Bluesky, Mastodon 4.5+ and Threads quote it beside the text or media,
    /// and with no other text or media Bluesky, Mastodon, Threads and X repost it. LinkedIn
    /// reshares it beside text or alone, never beside media. A Facebook Page and a public Telegram
    /// channel get the post's link after the text (70 characters are kept for it in their length
    /// limits). Otherwise it is only removed, and a target left with nothing to post fails saying so. So does a repost on X
    /// or Mastodon (a repeat's next copy too) while the account's earlier repost is up. One a post, in
    /// `body` only: `422 mention_limit`, `mention_place`, `mention_unknown` (no such post),
    /// `mention_self`, or `mention_thread_empty` (a thread whose first post is only the token).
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
    /// `youtube_not_supported`, another value `invalid_youtube_privacy`.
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
    /// Creates only: a `draft` or `scheduled` post of the same set this one joins, so both are
    /// one post on several platforms (one `group_id`). When the new post is scheduled it takes
    /// that post's repeat rule too. Any other post is `422 invalid_with_post`, and a platform
    /// the group already has `422 platform_in_group`.
    #[serde(default)]
    pub with_post: Option<Uuid>,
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

/// Every problem of a post that its own rules find (`socialreins_core::post`, no calls), in the
/// order a save checks them: the first is what a save answers.
///
/// `base` is where short links live (`AppState::short_link_base`): a post saved with
/// `short_links` on is measured with them wherever its text only fits that way
/// (`short_links::measured`), since that is the text that goes out.
pub fn rule_problems(input: &PostInput, base: &str) -> Vec<Problem> {
    let platform = input.platform.as_str();
    let base = (input.short_links == Some(true)).then_some(base);
    let body = crate::services::short_links::measured(platform, &input.body, base);
    let mut found = post::check(platform, &body, &input.media);
    let unknown = |p: &post::Problem| p.invalid == post::Invalid::UnsupportedPlatform;
    if !found.first().is_some_and(unknown) {
        let bodies: Vec<_> = input
            .thread
            .iter()
            .map(|p| crate::services::short_links::measured(platform, &p.body, base))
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
            .map(|c| crate::services::short_links::measured_comment(platform, c, base));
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
    found.extend(mention_problems(input));
    if let Some(Err(field)) = input
        .utm
        .as_ref()
        .map(crate::services::utm::Template::normal)
    {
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

/// What a mention (`{{post:<number>}}`) may not do, whichever post it names (that one is checked
/// against the team's posts, `handlers::posts::mention_problem`): one a post, in the main text
/// only, and never the only words of a thread's first post.
fn mention_problems(input: &PostInput) -> Option<Problem> {
    let problem = |code: &str, field: &str, part: Option<usize>, detail: &str| Problem {
        code: code.into(),
        field: Some(field.into()),
        part,
        detail: Some(detail.into()),
        ..Default::default()
    };
    let has = |text: &str| !post::mentions(text).is_empty();
    let place = "Mention a post in the main text only.";
    if let Some(i) = input.thread.iter().position(|p| has(&p.body)) {
        return Some(problem("mention_place", "thread", Some(i + 1), place));
    }
    if input.first_comment.as_deref().is_some_and(has) {
        return Some(problem("mention_place", "first_comment", None, place));
    }
    let mentioned = post::mentions(&input.body).len();
    if mentioned > 1 {
        let detail = "A post can mention one post.";
        return Some(problem("mention_limit", "body", None, detail));
    }
    let bare = post::without_mentions(&input.body).trim().is_empty() && input.media.is_empty();
    (mentioned == 1 && bare && !input.thread.is_empty()).then(|| {
        let detail = "The first post of a thread needs its own text or media.";
        problem("mention_thread_empty", "body", None, detail)
    })
}

/// `scheduled_at`, with a past time meaning now (as the old app did).
pub fn when(input: &PostInput) -> Option<DateTime<FixedOffset>> {
    let now = Utc::now().fixed_offset();
    input.scheduled_at.map(|t| t.max(now))
}

/// The first comment as saved: blank is none.
pub fn stored_comment(input: &PostInput) -> Option<String> {
    post::first_comment(input.first_comment.as_deref()).map(str::to_owned)
}

/// The TikTok settings as saved.
pub fn stored_tiktok(input: &PostInput) -> Option<serde_json::Value> {
    input
        .tiktok
        .as_ref()
        .and_then(|t| serde_json::to_value(t).ok())
}

/// The YouTube settings as saved.
pub fn stored_youtube(input: &PostInput) -> Option<serde_json::Value> {
    input
        .youtube
        .as_ref()
        .and_then(|y| serde_json::to_value(y).ok())
}

/// The Instagram settings as saved.
pub fn stored_instagram(input: &PostInput) -> Option<serde_json::Value> {
    input
        .instagram
        .as_ref()
        .and_then(|i| serde_json::to_value(i).ok())
}

/// The Pinterest settings as saved.
pub fn stored_pinterest(input: &PostInput) -> Option<serde_json::Value> {
    input
        .pinterest
        .as_ref()
        .and_then(|p| serde_json::to_value(p).ok())
}

/// The post's UTM template as saved (`rule_problems` refuses one that cannot be): its own
/// fields over the team's, with `on` settled now, so a later change of the team's template never
/// reaches a post that is already made. An edit that sends no `utm` keeps the one it has.
pub fn stored_utm(
    input: &PostInput,
    team: Option<&serde_json::Value>,
    kept: Option<&serde_json::Value>,
) -> Option<serde_json::Value> {
    use crate::services::utm::{snapshot, Template};
    let own = input.utm.as_ref().and_then(|u| u.normal().ok());
    if own.is_none() && kept.is_some() {
        return kept.cloned();
    }
    let team = Template::stored(team);
    serde_json::to_value(snapshot(team.as_ref(), own.as_ref())).ok()
}

impl PostInput {
    /// The accounts chosen; `None` for every one (absent, `null` or `[]`).
    pub fn chosen(&self) -> Option<&[Uuid]> {
        let ids = self.account_ids.as_ref()?.as_deref()?;
        (!ids.is_empty()).then_some(ids)
    }
}

/// The alt texts a post asks to save, none when absent.
pub fn alt_of(input: &PostInput) -> &[String] {
    input.media_alt.as_deref().unwrap_or_default()
}

/// The post's alt texts as saved (`post::normal_alt`): null when no image has one.
pub fn stored_alt(input: &PostInput) -> Option<serde_json::Value> {
    let alt = post::normal_alt(input.media.len(), alt_of(input));
    (!alt.is_empty()).then(|| serde_json::json!(alt))
}

/// The thread as saved, each part's alt texts normalized like the post's.
pub fn stored_thread(input: &PostInput) -> serde_json::Value {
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

/// The chosen accounts as saved, each once.
pub fn stored_accounts(input: &PostInput) -> Option<serde_json::Value> {
    input.chosen().map(|ids| {
        let mut ids = ids.to_vec();
        ids.sort();
        ids.dedup();
        serde_json::json!(ids)
    })
}

/// The cover as saved: blank is none.
pub fn stored_cover(input: &PostInput) -> Option<String> {
    post::cover(input.cover.as_deref()).map(str::to_owned)
}

pub fn status_for(input: &PostInput) -> &'static str {
    if input.scheduled_at.is_some() {
        "scheduled"
    } else {
        "draft"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn input(v: serde_json::Value) -> PostInput {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn a_time_in_the_past_means_now_and_a_scheduled_post_has_its_status() {
        let past =
            input(json!({"platform": "x", "body": "a", "scheduled_at": "2001-01-01T00:00:00Z"}));
        assert!(when(&past).unwrap() > Utc::now().fixed_offset() - chrono::Duration::seconds(5));
        assert_eq!(status_for(&past), "scheduled");
        let draft = input(json!({"platform": "x", "body": "a"}));
        assert_eq!(when(&draft), None);
        assert_eq!(status_for(&draft), "draft");
    }

    #[test]
    fn chosen_accounts_are_kept_sorted_and_once_and_empty_means_every_one() {
        let (a, b) = (Uuid::nil(), Uuid::max());
        let some = input(json!({"platform": "x", "body": "a", "account_ids": [b, a, b]}));
        assert_eq!(stored_accounts(&some), Some(json!([a, b])));
        for none in [json!([]), json!(null)] {
            let all = input(json!({"platform": "x", "body": "a", "account_ids": none}));
            assert_eq!(stored_accounts(&all), None);
        }
        assert_eq!(
            stored_accounts(&input(json!({"platform": "x", "body": "a"}))),
            None
        );
    }

    #[test]
    fn a_blank_comment_or_cover_is_none() {
        let p = input(json!({"platform": "x", "body": "a", "first_comment": "  ", "cover": " "}));
        assert_eq!(stored_comment(&p), None);
        assert_eq!(stored_cover(&p), None);
        let p = input(
            json!({"platform": "x", "body": "a", "first_comment": "hi", "cover": "https://a.example/c.png"}),
        );
        assert_eq!(stored_comment(&p).as_deref(), Some("hi"));
        assert_eq!(stored_cover(&p).as_deref(), Some("https://a.example/c.png"));
    }

    #[test]
    fn the_settings_of_a_platform_are_kept_only_when_sent() {
        let none = input(json!({"platform": "x", "body": "a"}));
        assert!(stored_tiktok(&none).is_none() && stored_youtube(&none).is_none());
        assert!(stored_instagram(&none).is_none() && stored_pinterest(&none).is_none());
        let yt =
            input(json!({"platform": "youtube", "body": "a", "youtube": {"privacy": "public"}}));
        assert_eq!(stored_youtube(&yt), Some(json!({"privacy": "public"})));
    }

    #[test]
    fn alt_texts_are_normalised_against_the_images() {
        let p = input(
            json!({"platform": "x", "body": "a", "media": ["https://a.example/1.png"], "media_alt": ["A cat"]}),
        );
        assert_eq!(alt_of(&p), ["A cat".to_owned()]);
        assert_eq!(stored_alt(&p), Some(json!(["A cat"])));
        let none =
            input(json!({"platform": "x", "body": "a", "media": ["https://a.example/1.png"]}));
        assert_eq!(stored_alt(&none), None);
    }

    #[test]
    fn a_thread_keeps_each_parts_alt_texts() {
        let p = input(json!({"platform": "x", "body": "a",
            "thread": [{"body": "b", "media": ["https://a.example/1.png"], "media_alt": ["Dog"]}]}));
        assert_eq!(stored_thread(&p)[0]["media_alt"], json!(["Dog"]));
    }

    #[test]
    fn the_rules_name_what_is_wrong_in_the_order_a_save_checks_them() {
        let base = "https://s.example";
        let ok = input(json!({"platform": "bluesky", "body": "hello"}));
        assert!(rule_problems(&ok, base).is_empty());
        let unknown = input(json!({"platform": "myspace", "body": "hello"}));
        assert_eq!(
            rule_problems(&unknown, base)[0].code,
            "unsupported_platform"
        );
        let tiktok = input(
            json!({"platform": "tiktok", "body": "hello", "media": ["https://a.example/v.mp4"]}),
        );
        let codes: Vec<String> = rule_problems(&tiktok, base)
            .into_iter()
            .map(|p| p.code)
            .collect();
        assert!(
            codes.contains(&"tiktok_settings_required".to_owned()),
            "{codes:?}"
        );
        let utm =
            input(json!({"platform": "bluesky", "body": "hello", "utm": {"source": "a\u{0}"}}));
        let _ = rule_problems(&utm, base);
        let long = input(json!({"platform": "bluesky", "body": "x".repeat(400)}));
        assert_eq!(rule_problems(&long, base)[0].code, "too_long");
    }

    #[test]
    fn a_posts_utm_is_the_teams_template_under_its_own_fields() {
        let own = input(json!({"platform": "x", "body": "a", "utm": {"source": "Spring Sale"}}));
        let team = json!({"on": true, "source": "team"});
        let got = stored_utm(&own, Some(&team), None).unwrap();
        assert_eq!(got["source"], json!("spring-sale"));
        let plain = input(json!({"platform": "x", "body": "a"}));
        let kept = json!({"source": "kept"});
        assert_eq!(stored_utm(&plain, Some(&team), Some(&kept)), Some(kept));
    }
}

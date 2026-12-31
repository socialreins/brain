//! Post rules that do not need a database: per-platform limits and link facets.
use std::borrow::Cow;
use unicode_segmentation::UnicodeSegmentation;

/// Bluesky: 300 graphemes, 4 images or one video.
pub const BLUESKY_MAX_GRAPHEMES: usize = 300;
/// Bluesky also caps the text at 3000 UTF-8 bytes.
pub const BLUESKY_MAX_BYTES: usize = 3000;
pub const BLUESKY_MAX_IMAGES: usize = 4;
/// Threads: 500 characters, 20 images or videos (a carousel).
pub const THREADS_MAX_CHARS: usize = 500;
pub const THREADS_MAX_MEDIA: usize = 20;
/// LinkedIn: 3000 characters, 20 images (or one video).
pub const LINKEDIN_MAX_CHARS: usize = 3000;
pub const LINKEDIN_MAX_MEDIA: usize = 20;
/// Facebook: 63206 characters; 10 images or one video. Meta documents no photo limit for a Page
/// post, so 10 is ours.
pub const FACEBOOK_MAX_CHARS: usize = 63_206;
pub const FACEBOOK_MAX_MEDIA: usize = 10;
/// Instagram: a 2200-character caption on 1 to 20 images or videos (a carousel, Meta's limit).
pub const INSTAGRAM_MAX_CHARS: usize = 2200;
pub const INSTAGRAM_MAX_MEDIA: usize = 20;
/// YouTube: one video; its title is the body's first line (100 characters), its description the
/// rest (5000 bytes). YouTube refuses `<` and `>` in either.
pub const YOUTUBE_MAX_TITLE: usize = 100;
pub const YOUTUBE_MAX_DESCRIPTION: usize = 5000;
/// TikTok: a caption of 2200 characters on one video or 1 to 35 photos (TikTok has no text-only
/// posts).
pub const TIKTOK_MAX_CHARS: usize = 2200;
pub const TIKTOK_MAX_MEDIA: usize = 35;
/// Pinterest: a pin's description is the body (800 characters), with 1 image to 5 (a carousel) or
/// one video; its title takes 100 characters, its alt text 500 and its link 2048 (Pinterest's v5
/// API reference).
pub const PINTEREST_MAX_DESCRIPTION: usize = 800;
pub const PINTEREST_MAX_MEDIA: usize = 5;
pub const PINTEREST_MAX_TITLE: usize = 100;
pub const PINTEREST_MAX_ALT: usize = 500;
/// Mastodon: a server sets its own limits (`/api/v2/instance`, kept on the account at connect
/// and refreshed daily); these are Mastodon's defaults, which saving a post holds to: 500
/// characters (`mastodon_length`), 4 images or one video, images 16 MB and a video 99 MB.
pub const MASTODON_MAX_CHARS: usize = 500;
pub const MASTODON_MAX_MEDIA: usize = 4;
pub const MASTODON_MAX_IMAGE_BYTES: u64 = 16_000_000;
pub const MASTODON_MAX_VIDEO_BYTES: u64 = 99_000_000;
/// What Mastodon counts a link as, however long it is.
const MASTODON_LINK_CHARS: usize = 23;
/// X: 280 weighted characters (`x_weight`), 4 images or one video or GIF.
pub const X_MAX_WEIGHT: usize = 280;
/// X for an account with long posts (Premium, Premium+ or Basic): 25,000 weighted characters.
/// `check` holds every X post to this; `check_x_short` holds one to `X_MAX_WEIGHT` when an
/// account it goes to has no long posts.
pub const X_MAX_LONG_WEIGHT: usize = 25_000;
pub const X_MAX_MEDIA: usize = 4;
/// Telegram (the Bot API): a message of 4096 characters (`telegram_length`), alone or with one
/// photo or video, or an album of 2 to 10 of them. With media the text is its caption, which
/// takes 1024; a longer one goes out as a message of its own, a reply to the media, so the
/// text limit is the same either way. A photo uploads up to 10 MB and a video up to 50 MB.
pub const TELEGRAM_MAX_CHARS: usize = 4096;
pub const TELEGRAM_MAX_CAPTION: usize = 1024;
pub const TELEGRAM_MAX_MEDIA: usize = 10;
pub const TELEGRAM_MAX_PHOTO_BYTES: u64 = 10_000_000;
pub const TELEGRAM_MAX_VIDEO_BYTES: u64 = 50_000_000;
/// First comment limits, in characters. Meta, LinkedIn and Google document none for comments
/// through their APIs (Google only answers `commentTextTooLong`), so these are the figures the
/// platforms are widely reported to enforce; a comment over a real limit is refused at
/// publish and shows as the target's `comment_error`, never as a failed post.
pub const FACEBOOK_COMMENT_MAX_CHARS: usize = 8000;
/// Instagram: the app's 2200-character caption and comment limit.
pub const INSTAGRAM_COMMENT_MAX_CHARS: usize = 2200;
pub const LINKEDIN_COMMENT_MAX_CHARS: usize = 1250;
pub const YOUTUBE_COMMENT_MAX_CHARS: usize = 10_000;
/// Most characters of one image's alt text. Instagram, Threads and X take 1000 and Bluesky 2000
/// graphemes; Facebook and LinkedIn take more, so the strictest of the networks that get it.
pub const MAX_ALT_CHARS: usize = 1000;
/// Follow-up parts a thread may have after its first post.
pub const MAX_THREAD_PARTS: usize = 25;
const MAX_URL_LEN: usize = 2048;

/// Why a post cannot be saved; `code` is the API error.
#[derive(Debug, PartialEq, Eq)]
pub enum Invalid {
    UnsupportedPlatform,
    Empty,
    TooLong,
    TooManyImages,
    InvalidMedia,
    TooManyParts,
    /// The platform's publisher cannot post threads yet.
    ThreadUnsupported,
    /// Instagram posts need an image or a video; YouTube posts need a video.
    MediaRequired,
    /// YouTube refuses `<` and `>` in a title or description.
    InvalidText,
    /// The platform's publisher cannot post a first comment.
    FirstCommentUnsupported,
    FirstCommentTooLong,
    /// The platform has no way to set a video's cover image by API.
    CoverUnsupported,
    /// The cover is not a public https URL.
    InvalidCover,
    /// A cover belongs to a post with exactly one media item, which must be a video.
    CoverNeedsOneVideo,
    /// TikTok settings on a post for another platform.
    TikTokUnsupported,
    /// TikTok needs the user to choose who may see the post.
    TikTokPrivacyRequired,
    InvalidTikTokPrivacy,
    /// Your brand or Branded content ticked without the disclosure turned on.
    InvalidTikTokDisclosure,
    /// The disclosure is on but neither Your brand nor Branded content is ticked.
    TikTokDisclosureIncomplete,
    /// Branded content cannot be private (`SELF_ONLY`).
    TikTokBrandedPrivate,
    /// YouTube settings on a post for another platform.
    YouTubeUnsupported,
    /// Not `private`, `unlisted` or `public`.
    InvalidYouTubePrivacy,
    /// Instagram settings on a post for another platform.
    InstagramUnsupported,
    /// A trial reel graduation that is not `MANUAL` or `SS_PERFORMANCE`.
    InvalidTrialReel,
    /// A trial reel is a Reel: exactly one video.
    TrialReelNeedsOneVideo,
    /// Pinterest settings on a post for another platform.
    PinterestUnsupported,
    /// A board id that is not digits.
    InvalidPinterestBoard,
    /// A title over `PINTEREST_MAX_TITLE`.
    PinterestTitleTooLong,
    /// A link that is not an http or https address of at most 2048 characters.
    InvalidPinterestLink,
    /// No board named, and an account of the set has no default board.
    PinterestBoardRequired,
    /// A media file of a type the platform does not take (known from its first bytes).
    MediaTypeUnsupported,
    /// A video (or a PDF, or a GIF on X) next to other media where the platform takes it alone.
    MixedMedia,
    /// A media file over the platform's size limit.
    MediaTooLarge,
    /// A cover image of a type the platform does not take.
    InvalidCoverType,
    /// A cover image over the platform's size limit.
    CoverTooLarge,
    /// The TikTok account is not offered the chosen privacy level.
    TikTokPrivacyNotOffered,
    /// More alt texts than media, or one with a control character.
    InvalidAlt,
    /// An alt text over `MAX_ALT_CHARS`.
    AltTooLong,
}

impl Invalid {
    pub fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedPlatform => "unsupported_platform",
            Self::Empty => "empty_post",
            Self::TooLong => "too_long",
            Self::TooManyImages => "too_many_images",
            Self::InvalidMedia => "invalid_media",
            Self::TooManyParts => "too_many_parts",
            Self::ThreadUnsupported => "thread_not_supported",
            Self::MediaRequired => "media_required",
            Self::InvalidText => "invalid_text",
            Self::FirstCommentUnsupported => "first_comment_not_supported",
            Self::FirstCommentTooLong => "first_comment_too_long",
            Self::CoverUnsupported => "cover_not_supported",
            Self::InvalidCover => "invalid_cover",
            Self::CoverNeedsOneVideo => "cover_needs_one_video",
            Self::TikTokUnsupported => "tiktok_not_supported",
            Self::TikTokPrivacyRequired => "tiktok_privacy_required",
            Self::InvalidTikTokPrivacy => "invalid_tiktok_privacy",
            Self::InvalidTikTokDisclosure => "invalid_tiktok_disclosure",
            Self::TikTokDisclosureIncomplete => "tiktok_disclosure_incomplete",
            Self::TikTokBrandedPrivate => "tiktok_branded_content_private",
            Self::YouTubeUnsupported => "youtube_not_supported",
            Self::InvalidYouTubePrivacy => "invalid_youtube_privacy",
            Self::InstagramUnsupported => "instagram_not_supported",
            Self::InvalidTrialReel => "invalid_trial_reel",
            Self::TrialReelNeedsOneVideo => "trial_reel_needs_one_video",
            Self::PinterestUnsupported => "pinterest_not_supported",
            Self::InvalidPinterestBoard => "invalid_pinterest_board",
            Self::PinterestTitleTooLong => "pinterest_title_too_long",
            Self::InvalidPinterestLink => "invalid_pinterest_link",
            Self::PinterestBoardRequired => "pinterest_board_required",
            Self::MediaTypeUnsupported => "media_type_not_supported",
            Self::MixedMedia => "mixed_media",
            Self::MediaTooLarge => "media_too_large",
            Self::InvalidCoverType => "invalid_cover_type",
            Self::CoverTooLarge => "cover_too_large",
            Self::TikTokPrivacyNotOffered => "tiktok_privacy_not_offered",
            Self::InvalidAlt => "invalid_alt_text",
            Self::AltTooLong => "alt_text_too_long",
        }
    }
}

impl Invalid {
    /// The request field the problem is in.
    pub fn field(&self) -> &'static str {
        match self {
            Self::UnsupportedPlatform => "platform",
            Self::Empty | Self::TooLong | Self::InvalidText => "body",
            Self::TooManyImages
            | Self::InvalidMedia
            | Self::MediaRequired
            | Self::MediaTypeUnsupported
            | Self::MixedMedia
            | Self::MediaTooLarge => "media",
            Self::TooManyParts | Self::ThreadUnsupported => "thread",
            Self::FirstCommentUnsupported | Self::FirstCommentTooLong => "first_comment",
            Self::CoverUnsupported
            | Self::InvalidCover
            | Self::CoverNeedsOneVideo
            | Self::InvalidCoverType
            | Self::CoverTooLarge => "cover",
            Self::TikTokUnsupported
            | Self::TikTokPrivacyRequired
            | Self::InvalidTikTokPrivacy
            | Self::InvalidTikTokDisclosure
            | Self::TikTokDisclosureIncomplete
            | Self::TikTokBrandedPrivate
            | Self::TikTokPrivacyNotOffered => "tiktok",
            Self::YouTubeUnsupported | Self::InvalidYouTubePrivacy => "youtube",
            Self::InstagramUnsupported | Self::InvalidTrialReel | Self::TrialReelNeedsOneVideo => {
                "instagram"
            }
            Self::PinterestUnsupported
            | Self::InvalidPinterestBoard
            | Self::PinterestTitleTooLong
            | Self::InvalidPinterestLink
            | Self::PinterestBoardRequired => "pinterest",
            Self::InvalidAlt | Self::AltTooLong => "media_alt",
        }
    }
}

/// One thing wrong with a post, with the numbers the check knew. The `validate*` fns answer the
/// first of the `check*` fn of the same name, so the two can never disagree.
#[derive(Debug, PartialEq, Eq)]
pub struct Problem {
    pub invalid: Invalid,
    /// The 1-based thread part the problem is in.
    pub part: Option<usize>,
    /// The most the platform takes, in the unit `detail` names.
    pub limit: Option<u64>,
    /// What the post has, in the same unit.
    pub actual: Option<u64>,
    pub detail: Option<String>,
}

impl From<Invalid> for Problem {
    fn from(invalid: Invalid) -> Self {
        Self {
            invalid,
            part: None,
            limit: None,
            actual: None,
            detail: None,
        }
    }
}

impl Problem {
    fn new(invalid: Invalid) -> Self {
        invalid.into()
    }

    fn over(invalid: Invalid, limit: u64, actual: u64, detail: String) -> Self {
        Self {
            limit: Some(limit),
            actual: Some(actual),
            detail: Some(detail),
            ..Self::new(invalid)
        }
    }
}

/// The first problem as the error it was before problems were collected.
fn first<T>(problems: Vec<Problem>, f: impl Fn(Problem) -> T) -> Result<(), T> {
    problems.into_iter().next().map_or(Ok(()), |p| Err(f(p)))
}

/// A public `https://` URL: a host, no spaces or control characters, at most 2048 bytes.
pub fn https_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    url.len() <= MAX_URL_LEN
        && !host.is_empty()
        && !host.contains('@')
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// A web link: `http://` or `https://`, a host, no spaces or control characters, at most 2048
/// bytes. Where a post's own media must be `https_url`, a pin may lead to a plain http page.
pub fn web_url(url: &str) -> bool {
    https_url(url)
        || url
            .strip_prefix("http://")
            .is_some_and(|rest| https_url(&format!("https://{rest}")))
}

/// What Telegram counts against its message and caption limits. Its API says "characters"
/// and measures text in UTF-16 code units everywhere it gives an offset or a length, so that is
/// what is counted here: never fewer than Telegram counts, and an emoji is two.
pub fn telegram_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// A YouTube post's `(title, description)`: the body's first line, and the rest, both trimmed.
pub fn youtube_text(body: &str) -> (&str, &str) {
    let body = body.trim();
    let (title, rest) = body.split_once('\n').unwrap_or((body, ""));
    (title.trim(), rest.trim())
}

/// What a link counts for on X, however long it is (X wraps every link in a t.co link).
const X_LINK_WEIGHT: usize = 23;

/// Whether `word` looks like a link X would wrap: `http(s)://...`, or a bare domain such as
/// `example.com/path` (letters, digits and hyphens in each label, a final label of two or more
/// letters).
fn x_link(word: &str) -> bool {
    if word.starts_with("https://") || word.starts_with("http://") {
        return true;
    }
    let host = word.split(['/', '?', '#']).next().unwrap_or_default();
    let labels: Vec<&str> = host.split('.').collect();
    let tld = labels.last().copied().unwrap_or_default();
    labels.len() >= 2
        && labels
            .iter()
            .all(|l| !l.is_empty() && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
        && tld.len() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic())
}

/// The length of `text` as X counts it, against `X_MAX_WEIGHT`: most Latin, Greek, Cyrillic and
/// punctuation characters count 1, everything else (CJK, emoji) 2, and every link 23.
/// shortcut: conservative. A bare domain is counted as a link even where X would not (a file
/// name such as `notes.txt`, for X's list of top-level domains), and text is not normalized to
/// NFC, so a post may be refused here that X would take, never the other way round. Mirror
/// twitter-text exactly if that bites.
pub fn x_weight(text: &str) -> usize {
    let weight = |c: char| match c as u32 {
        0..=0x10FF | 0x2000..=0x200D | 0x2010..=0x201F | 0x2032..=0x2037 => 1,
        _ => 2,
    };
    let mut total = 0;
    let mut rest = text;
    while !rest.is_empty() {
        let white = rest.len() - rest.trim_start().len();
        total += rest[..white].chars().map(weight).sum::<usize>();
        rest = &rest[white..];
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let word = &rest[..end];
        // Trailing punctuation stays out of the link, as X does.
        let bare = word.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '"', '\'']);
        if x_link(bare) {
            total += X_LINK_WEIGHT + word[bare.len()..].chars().map(weight).sum::<usize>();
        } else {
            total += word.chars().map(weight).sum::<usize>();
        }
        rest = &rest[end..];
    }
    total
}

/// What Mastodon counts against its character limit: each character one, every http or https
/// link 23 (trailing punctuation stays out of it), and a mention of someone on another server
/// (`@user@example.social`) only as `@user`.
pub fn mastodon_length(text: &str) -> usize {
    let mut total = 0;
    let mut rest = text;
    while !rest.is_empty() {
        let white = rest.len() - rest.trim_start().len();
        total += rest[..white].chars().count();
        rest = &rest[white..];
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let word = &rest[..end];
        let bare = word.trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '"', '\'']);
        let tail = word[bare.len()..].chars().count();
        let lower = bare.to_ascii_lowercase();
        if (lower.starts_with("https://") || lower.starts_with("http://"))
            && bare.len() > "http://".len()
        {
            total += MASTODON_LINK_CHARS + tail;
        } else if let Some(user) = remote_mention(bare) {
            total += 1 + user.chars().count() + tail;
        } else {
            total += word.chars().count();
        }
        rest = &rest[end..];
    }
    total
}

/// The user part of `@user@domain`, a mention Mastodon counts without its domain.
fn remote_mention(word: &str) -> Option<&str> {
    let (user, domain) = word.strip_prefix('@')?.split_once('@')?;
    let user_ok = !user.is_empty()
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
    let domain_ok = domain.contains('.')
        && domain
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-'));
    (user_ok && domain_ok).then_some(user)
}

/// Whether `c` shows as an emoji on its own (Unicode's Emoji_Presentation): the pictograph
/// blocks and a few dozen symbols below them. Text-style symbols (a check mark, a heart, a
/// copyright sign) are not, and count as emoji only when a variation selector follows them.
fn emoji_base(c: char) -> bool {
    matches!(c as u32,
        0x1F300..=0x1FAFF | 0x1F1E6..=0x1F1FF | 0x1F004 | 0x1F0CF | 0x1F18E | 0x1F191..=0x1F19A
        | 0x1F201 | 0x1F21A | 0x1F22F | 0x1F232..=0x1F23A | 0x1F250..=0x1F251
        | 0x231A..=0x231B | 0x23E9..=0x23EC | 0x23F0 | 0x23F3 | 0x25FD..=0x25FE
        | 0x2614..=0x2615 | 0x2648..=0x2653 | 0x267F | 0x2693 | 0x26A1 | 0x26AA..=0x26AB
        | 0x26BD..=0x26BE | 0x26C4..=0x26C5 | 0x26CE | 0x26D4 | 0x26EA | 0x26F2..=0x26F3
        | 0x26F5 | 0x26FA | 0x26FD | 0x2705 | 0x270A..=0x270B | 0x2728 | 0x274C | 0x274E
        | 0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x27B0 | 0x27BF | 0x2B1B..=0x2B1C
        | 0x2B50 | 0x2B55)
}

/// What Threads counts against its 500-character limit: each character one, except an emoji
/// (the Threads docs: "emojis are counted as the number of UTF-8 bytes"), which counts its bytes
/// whole, so a family or a flag is the bytes of every part. A grapheme is an emoji when it holds
/// an `emoji_base`, a variation selector (U+FE0F) or a keycap (U+20E3); a zero width joiner alone
/// is not enough, since Bangla conjuncts use one.
/// shortcut: `emoji_base` is Unicode's emoji list by hand, as of Emoji 15; add new emoji blocks
/// if Threads refuses a post this counts as under the limit.
pub fn threads_length(text: &str) -> usize {
    text.graphemes(true)
        .map(|g| {
            if g.chars()
                .any(|c| emoji_base(c) || matches!(c, '\u{FE0F}' | '\u{20E3}'))
            {
                g.len()
            } else {
                g.chars().count()
            }
        })
        .sum()
}

/// Checks a post for `platform` (`bluesky`, `threads`, `linkedin`, `facebook`, `instagram`,
/// `youtube`, `x`, `tiktok`, `pinterest`, `telegram` or `mastodon`, the ones that publish today).
pub fn validate(platform: &str, body: &str, media: &[String]) -> Result<(), Invalid> {
    first(check(platform, body, media), |p| p.invalid)
}

/// What a mention keeps free on Facebook and Telegram, where publishing adds the mentioned
/// post's link after the text: a blank line and the longest such address.
pub const MENTION_LINK_ROOM: usize = 70;

/// A `{{post:<number>}}` token, a mention of one of the team's own posts: its byte range in
/// `body` and the number. Publishing removes it on every network, so it takes no room in a length.
fn mention_at(body: &str, from: usize) -> Option<(std::ops::Range<usize>, i64)> {
    const OPEN: &str = "{{post:";
    let mut at = from;
    while let Some(found) = body[at..].find(OPEN) {
        let start = at + found;
        let rest = &body[start + OPEN.len()..];
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if rest[digits..].starts_with("}}") {
            if let Ok(number) = rest[..digits].parse() {
                return Some((start..start + OPEN.len() + digits + 2, number));
            }
        }
        at = start + OPEN.len();
    }
    None
}

/// The numbers of the posts `body` mentions, in order.
pub fn mentions(body: &str) -> Vec<i64> {
    let mut at = 0;
    std::iter::from_fn(|| {
        let (range, number) = mention_at(body, at)?;
        at = range.end;
        Some(number)
    })
    .collect()
}

/// `body` as it goes out: each mention removed, with the space or the empty line it leaves
/// behind. A body without one is returned as it is.
pub fn without_mentions(body: &str) -> Cow<'_, str> {
    if mention_at(body, 0).is_none() {
        return Cow::Borrowed(body);
    }
    let mut text = body.to_owned();
    while let Some((range, _)) = mention_at(&text, 0) {
        let before = text[..range.start].trim_end_matches([' ', '\t']);
        let after = text[range.end..].trim_start_matches([' ', '\t']);
        let alone = (before.is_empty() || before.ends_with('\n'))
            && (after.is_empty() || after.starts_with(['\n', '\r']));
        text = if alone {
            // The token's own line goes; a blank line on either side stays as one.
            let lines = |gap: &str| gap.matches('\n').count();
            let above = lines(&before[before.trim_end().len()..]);
            let below = lines(&after[..after.len() - after.trim_start().len()]);
            let (before, after) = (before.trim_end(), after.trim_start());
            match (before.is_empty(), after.is_empty()) {
                (false, false) => {
                    let gap = if above.max(below) > 1 { "\n\n" } else { "\n" };
                    format!("{before}{gap}{after}")
                }
                _ => format!("{before}{after}"),
            }
        } else {
            let spaced = text[..range.start].ends_with([' ', '\t']);
            let joined = before.is_empty()
                || before.ends_with('\n')
                || after.is_empty()
                || after.starts_with(['\n', '\r', '.', ',', '!', '?', ':', ';', ')']);
            let space = if spaced && !joined { " " } else { "" };
            format!("{before}{space}{after}")
        };
    }
    Cow::Owned(text)
}

/// Every problem `validate` could answer for the post, in its order. A text length comes as
/// `(actual, limit, unit)` in the platform's own unit.
pub fn check(platform: &str, body: &str, media: &[String]) -> Vec<Problem> {
    let mentioned = !mentions(body).is_empty();
    let body = without_mentions(body);
    let body = body.as_ref();
    let chars = |max: usize| vec![(body.chars().count(), max, "characters")];
    let (lengths, max_media) = match platform {
        "bluesky" => (
            vec![
                (
                    body.graphemes(true).count(),
                    BLUESKY_MAX_GRAPHEMES,
                    "graphemes",
                ),
                (body.len(), BLUESKY_MAX_BYTES, "bytes"),
            ],
            BLUESKY_MAX_IMAGES,
        ),
        "threads" => (
            vec![(
                threads_length(body),
                THREADS_MAX_CHARS,
                "characters (an emoji counts as its UTF-8 bytes)",
            )],
            THREADS_MAX_MEDIA,
        ),
        "linkedin" => (chars(LINKEDIN_MAX_CHARS), LINKEDIN_MAX_MEDIA),
        "facebook" => (chars(FACEBOOK_MAX_CHARS), FACEBOOK_MAX_MEDIA),
        "instagram" => (chars(INSTAGRAM_MAX_CHARS), INSTAGRAM_MAX_MEDIA),
        "telegram" => (
            vec![(
                telegram_length(body),
                TELEGRAM_MAX_CHARS,
                "UTF-16 code units",
            )],
            TELEGRAM_MAX_MEDIA,
        ),
        "x" => (
            vec![(
                x_weight(body),
                X_MAX_LONG_WEIGHT,
                "characters as X counts them",
            )],
            X_MAX_MEDIA,
        ),
        // TikTok counts UTF-16 code units, so an emoji is two.
        "tiktok" => (
            vec![(
                body.encode_utf16().count(),
                TIKTOK_MAX_CHARS,
                "UTF-16 code units",
            )],
            TIKTOK_MAX_MEDIA,
        ),
        // A pin's description is the body, and Pinterest needs an image or a video.
        "pinterest" => (chars(PINTEREST_MAX_DESCRIPTION), PINTEREST_MAX_MEDIA),
        "mastodon" => (
            vec![(
                mastodon_length(body),
                MASTODON_MAX_CHARS,
                "characters (a link counts as 23)",
            )],
            MASTODON_MAX_MEDIA,
        ),
        "youtube" => {
            let (title, description) = youtube_text(body);
            let lengths = vec![
                (
                    title.chars().count(),
                    YOUTUBE_MAX_TITLE,
                    "characters in the title (the first line)",
                ),
                (
                    description.len(),
                    YOUTUBE_MAX_DESCRIPTION,
                    "bytes in the description",
                ),
            ];
            (lengths, 1)
        }
        _ => return vec![Problem::new(Invalid::UnsupportedPlatform)],
    };
    let mut found = Vec::new();
    // A video needs a title, so a YouTube post needs a body even with its video.
    // A mention stands for a text: the picked post may be reposted. Where it cannot, the post
    // is skipped at publish.
    if body.trim().is_empty() && (media.is_empty() && !mentioned || platform == "youtube") {
        found.push(Problem::new(Invalid::Empty));
    }
    if matches!(platform, "instagram" | "youtube" | "tiktok" | "pinterest") && media.is_empty() {
        found.push(Problem::new(Invalid::MediaRequired));
    }
    if platform == "youtube" && body.contains(['<', '>']) {
        found.push(Problem::new(Invalid::InvalidText));
    }
    // Where publishing adds the mentioned post's link after the text, it needs its room.
    let added = match platform {
        "facebook" | "telegram" if mentioned && !body.is_empty() => MENTION_LINK_ROOM,
        _ => 0,
    };
    if let Some((actual, max, unit)) = lengths
        .into_iter()
        .map(|(n, max, unit)| (n + added, max, unit))
        .find(|(n, max, _)| n > max)
    {
        let detail = match added {
            0 => format!("The text is {actual} {unit}; the limit is {max}."),
            _ => format!(
                "The text and the mentioned post's link are {actual} {unit}; the limit is {max}."
            ),
        };
        found.push(Problem::over(
            Invalid::TooLong,
            max as u64,
            actual as u64,
            detail,
        ));
    }
    if media.len() > max_media {
        let detail = format!(
            "The post has {} media items; the limit is {max_media}.",
            media.len()
        );
        found.push(Problem::over(
            Invalid::TooManyImages,
            max_media as u64,
            media.len() as u64,
            detail,
        ));
    }
    if !media.iter().all(|m| https_url(m)) {
        found.push(Problem::new(Invalid::InvalidMedia));
    }
    found
}

/// The first comment as stored: `None` when absent or blank.
pub fn first_comment(text: Option<&str>) -> Option<&str> {
    text.filter(|t| !t.trim().is_empty())
}

/// Checks a first comment (already through `first_comment`) for `platform`: only Facebook,
/// Instagram, LinkedIn and YouTube post one.
pub fn validate_first_comment(platform: &str, text: Option<&str>) -> Result<(), Invalid> {
    check_first_comment(platform, text).map_or(Ok(()), |p| Err(p.invalid))
}

/// `validate_first_comment`, as a problem.
pub fn check_first_comment(platform: &str, text: Option<&str>) -> Option<Problem> {
    let text = text?;
    let max = match platform {
        "facebook" => FACEBOOK_COMMENT_MAX_CHARS,
        "instagram" => INSTAGRAM_COMMENT_MAX_CHARS,
        "linkedin" => LINKEDIN_COMMENT_MAX_CHARS,
        "youtube" => YOUTUBE_COMMENT_MAX_CHARS,
        _ => return Some(Problem::new(Invalid::FirstCommentUnsupported)),
    };
    let actual = text.chars().count();
    (actual > max).then(|| {
        let detail = format!("The first comment is {actual} characters; the limit is {max}.");
        Problem::over(
            Invalid::FirstCommentTooLong,
            max as u64,
            actual as u64,
            detail,
        )
    })
}

/// The cover image URL as stored: `None` when absent or blank.
pub fn cover(url: Option<&str>) -> Option<&str> {
    url.map(str::trim).filter(|u| !u.is_empty())
}

/// Checks a video cover (already through `cover`) for `platform`. Only Instagram (`cover_url`),
/// Facebook (a Reel's thumbnail) and YouTube (`thumbnails.set`) have an API for one: TikTok only
/// picks a frame (`video_cover_timestamp_ms`), and the rest have none. The post must have
/// exactly one media item; that it is a video is known only once it is downloaded, so publish
/// checks that, before anything goes out.
pub fn validate_cover(
    platform: &str,
    cover: Option<&str>,
    media: &[String],
) -> Result<(), Invalid> {
    let Some(cover) = cover else {
        return Ok(());
    };
    if !matches!(platform, "instagram" | "facebook" | "youtube") {
        return Err(Invalid::CoverUnsupported);
    }
    if !https_url(cover) {
        return Err(Invalid::InvalidCover);
    }
    if media.len() != 1 {
        return Err(Invalid::CoverNeedsOneVideo);
    }
    Ok(())
}

/// What a probe learned of one media file before publishing: its type from its first bytes,
/// and its size when the server said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaFact<'a> {
    pub content_type: &'a str,
    pub size: Option<u64>,
    /// An animated WebP or PNG, where the first bytes showed it.
    pub animated: bool,
}

/// The largest image or PDF brain stores, whatever the platform: it is read whole to convert or
/// upload it, so it stays small.
pub const MAX_MEDIA_BYTES: u64 = 100_000_000;
/// The largest video brain stores, whatever the platform: 1 GiB. A video is streamed, never
/// held whole. `MEDIA_MAX_BYTES` can lower it, not raise it (`check_media_facts_within`).
pub const MAX_VIDEO_BYTES: u64 = 1 << 30;
/// The platforms whose own limit for one video is under `MAX_VIDEO_BYTES`: the platform, its
/// name and the most bytes it takes. The others document a limit at or over brain's (YouTube,
/// LinkedIn, TikTok, Threads) or none this code could check (Facebook, Instagram), so brain's
/// cap is theirs.
pub const VIDEO_LIMITS: &[(&str, &str, u64)] = &[
    ("telegram", "Telegram", TELEGRAM_MAX_VIDEO_BYTES),
    ("bluesky", "Bluesky", 100_000_000),
    ("x", "X", 512_000_000),
    ("mastodon", "Mastodon", MASTODON_MAX_VIDEO_BYTES),
];

/// `platform`'s row of `VIDEO_LIMITS`: its name and byte limit.
pub fn video_limit(platform: &str) -> Option<(&'static str, u64)> {
    VIDEO_LIMITS
        .iter()
        .find(|l| l.0 == platform)
        .map(|l| (l.1, l.2))
}
/// The most bytes `platform` takes for one video: its own limit, else brain's.
fn video_bytes(platform: &str) -> u64 {
    video_limit(platform).map_or(MAX_VIDEO_BYTES, |l| l.1)
}
/// Bluesky's limit for one image.
pub const BLUESKY_MAX_IMAGE_BYTES: u64 = 1_000_000;
/// X's limits for an image and a GIF (its video limit is in `VIDEO_LIMITS`).
pub const X_MAX_IMAGE_BYTES: u64 = 5_000_000;
pub const X_MAX_GIF_BYTES: u64 = 15_000_000;

/// The platforms with a limit for one still image (JPEG, PNG or WebP): the platform, its name,
/// the most bytes it takes and the longest side in pixels a shrunk image keeps. Publishing
/// shrinks an image over the byte limit to fit, so saving a post does not refuse it. A GIF is
/// never re-encoded (it would lose its animation), so its limit still refuses it, and so is an
/// animated WebP or PNG.
pub const IMAGE_LIMITS: &[(&str, &str, u64, u32)] = &[
    // Telegram also wants a photo's width and height to add up to 10000 at most.
    ("telegram", "Telegram", TELEGRAM_MAX_PHOTO_BYTES, 5000),
    ("bluesky", "Bluesky", BLUESKY_MAX_IMAGE_BYTES, 2000),
    ("x", "X", X_MAX_IMAGE_BYTES, u32::MAX),
    ("mastodon", "Mastodon", MASTODON_MAX_IMAGE_BYTES, u32::MAX),
];

/// `platform`'s row of `IMAGE_LIMITS`: its name, byte limit and longest side.
pub fn image_limit(platform: &str) -> Option<(&'static str, u64, u32)> {
    IMAGE_LIMITS
        .iter()
        .find(|l| l.0 == platform)
        .map(|l| (l.1, l.2, l.3))
}

const JPEG: &str = "image/jpeg";
const PNG: &str = "image/png";
const GIF: &str = "image/gif";
const WEBP: &str = "image/webp";
const MP4: &str = "video/mp4";
const MOV: &str = "video/quicktime";
const PDF: &str = "application/pdf";

/// The media types each publisher takes, and how to say them.
fn media_types(platform: &str) -> (&'static [&'static str], &'static str) {
    match platform {
        "bluesky" => (
            &[JPEG, PNG, WEBP, GIF, MP4, MOV],
            "a JPEG, PNG, WebP or GIF image or an MP4 or MOV video",
        ),
        "threads" => (
            &[JPEG, PNG, MP4, MOV],
            "a JPEG or PNG image or an MP4 or MOV video",
        ),
        "linkedin" => (
            &[JPEG, PNG, GIF, MP4, PDF],
            "a JPEG, PNG or GIF image, an MP4 video or a PDF",
        ),
        "facebook" => (
            &[JPEG, PNG, GIF, MP4, MOV],
            "a JPEG, PNG or GIF image or an MP4 or MOV video",
        ),
        // Publishing turns PNG and WebP images into JPEGs for Instagram, and PNG photos for TikTok.
        "instagram" => (
            &[JPEG, PNG, WEBP, MP4, MOV],
            "a JPEG, PNG or WebP image or an MP4 or MOV video",
        ),
        "youtube" => (&[MP4, MOV], "an MP4 or MOV video"),
        // Publishing turns WebP images into JPEGs for Telegram. Its clients play MPEG4 videos
        // and may show another format as a file, so only MP4 is a video here; a GIF would go
        // out as a still photo, so it is not taken.
        "telegram" => (
            &[JPEG, PNG, WEBP, MP4],
            "a JPEG, PNG or WebP image or an MP4 video",
        ),
        // Publishing turns WebP images into JPEGs for Pinterest.
        "pinterest" => (
            &[JPEG, PNG, WEBP, MP4, MOV],
            "a JPEG, PNG or WebP image or an MP4 or MOV video",
        ),
        "x" => (
            &[JPEG, PNG, WEBP, GIF, MP4, MOV],
            "a JPEG, PNG, WebP or GIF image or an MP4 or MOV video",
        ),
        "tiktok" => (
            &[JPEG, PNG, WEBP, MP4, MOV],
            "a JPEG, PNG or WebP photo or an MP4 or MOV video",
        ),
        "mastodon" => (
            &[JPEG, PNG, WEBP, GIF, MP4, MOV],
            "a JPEG, PNG, WebP or GIF image or an MP4 or MOV video",
        ),
        _ => (&[], ""),
    }
}

/// What the platform says when a file that must go alone has company, if it has such a file.
fn alone(platform: &str, t: &str) -> Option<&'static str> {
    let video = t.starts_with("video/");
    match platform {
        "bluesky" if video => Some("Bluesky takes up to 4 images or one video, not a mix."),
        "facebook" if video => Some(
            "Facebook cannot mix a video with other media: post the video on its own as a Reel.",
        ),
        "linkedin" if video => {
            Some("LinkedIn takes one video, or images, but not both or several videos.")
        }
        "linkedin" if t == PDF => {
            Some("A LinkedIn document post takes exactly one PDF and nothing else.")
        }
        "x" if video || t == GIF => {
            Some("X takes up to 4 images, or one GIF, or one video, but not a mix.")
        }
        "tiktok" if video => Some("A TikTok post needs one MP4 or MOV video, or photos, not both."),
        "pinterest" if video => Some(
            "A Pinterest pin takes one video, or 1 to 5 images, but not both or several videos.",
        ),
        // Mastodon makes a GIF a video, which goes alone.
        "mastodon" if video || t == GIF => {
            Some("Mastodon takes up to 4 images, or one video or GIF, but not a mix.")
        }
        _ => None,
    }
}

/// The size limit a file of type `t` has on `platform` when a post is saved, and its name in
/// messages. A still image has only brain's own cap here: publishing shrinks it to the
/// platform's limit (`IMAGE_LIMITS`). An animated one is never shrunk, so that limit holds.
fn size_limit(platform: &str, t: &str, animated: bool) -> (u64, &'static str) {
    match platform {
        "telegram" if animated => (TELEGRAM_MAX_PHOTO_BYTES, "Telegram's limit for a photo"),
        "telegram" if t.starts_with("video/") => {
            (video_bytes(platform), "Telegram's limit for a video")
        }
        "bluesky" if t == GIF => (BLUESKY_MAX_IMAGE_BYTES, "Bluesky's limit for a GIF"),
        "x" if t == GIF => (X_MAX_GIF_BYTES, "X's limit for a GIF"),
        "bluesky" if animated => (
            BLUESKY_MAX_IMAGE_BYTES,
            "Bluesky's limit for an animated image",
        ),
        "x" if animated => (X_MAX_IMAGE_BYTES, "X's limit for an animated image"),
        "mastodon" if t == GIF || animated => {
            (MASTODON_MAX_IMAGE_BYTES, "Mastodon's limit for an image")
        }
        "mastodon" if t.starts_with("video/") => {
            (video_bytes(platform), "Mastodon's limit for a video")
        }
        "bluesky" if t.starts_with("video/") => {
            (video_bytes(platform), "Bluesky's limit for a video")
        }
        "x" if t.starts_with("video/") => (video_bytes(platform), "X's limit for a video"),
        _ if t.starts_with("video/") => (MAX_VIDEO_BYTES, "the largest video SocialReins takes"),
        _ => (MAX_MEDIA_BYTES, "the largest file SocialReins takes"),
    }
}

/// Checks what probes found of a post's media (in order; `None` where a probe got no answer)
/// against what the platform's publisher takes: the type of each file, files that must go
/// alone, and sizes. Only a definite violation is an error, with a message for the user: an
/// unknown file is never refused here, publishing checks it again.
pub fn validate_media_facts(
    platform: &str,
    facts: &[Option<MediaFact>],
) -> Result<(), (Invalid, String)> {
    first(check_media_facts(platform, facts), |p| {
        (p.invalid, p.detail.unwrap_or_default())
    })
}

/// Every problem `validate_media_facts` could answer, in its order: each file's (its type, else
/// its size), then a mix.
pub fn check_media_facts(platform: &str, facts: &[Option<MediaFact>]) -> Vec<Problem> {
    check_media_facts_within(platform, facts, MAX_VIDEO_BYTES)
}

/// `check_media_facts` where brain's own cap for a video is `cap` (`MEDIA_MAX_BYTES`), which
/// only ever lowers a video's limit: images and PDFs keep theirs.
pub fn check_media_facts_within(
    platform: &str,
    facts: &[Option<MediaFact>],
    cap: u64,
) -> Vec<Problem> {
    let (types, what) = media_types(platform);
    let mut found = Vec::new();
    for (i, f) in facts.iter().enumerate() {
        let Some(f) = f else { continue };
        let n = i + 1;
        if !types.contains(&f.content_type) {
            found.push(Problem {
                detail: Some(format!("Media {n} is not {what}.")),
                ..Problem::new(Invalid::MediaTypeUnsupported)
            });
            continue;
        }
        let (mut max, mut whose) = size_limit(platform, f.content_type, f.animated);
        if f.content_type.starts_with("video/") && cap < max {
            (max, whose) = (cap, "the largest video SocialReins takes");
        }
        if let Some(size) = f.size.filter(|s| *s > max) {
            let mb = max / 1_000_000;
            let detail = format!("Media {n} is over {mb} MB, {whose}.");
            found.push(Problem::over(Invalid::MediaTooLarge, max, size, detail));
        }
    }
    if facts.len() > 1 {
        if let Some(msg) = facts
            .iter()
            .flatten()
            .find_map(|f| alone(platform, f.content_type))
        {
            found.push(Problem {
                detail: Some(msg.to_owned()),
                ..Problem::new(Invalid::MixedMedia)
            });
        }
    }
    found
}

/// The cover image types and size limit of `platform`, as its API documents: Instagram a JPEG of
/// 8 MB (publishing turns a PNG or WebP into one), Facebook a JPEG or PNG of 10 MB, YouTube a
/// JPEG or PNG of 2 MB.
pub fn cover_limits(platform: &str) -> (&'static [&'static str], u64) {
    match platform {
        "instagram" => (&[JPEG, PNG, WEBP], 8_000_000),
        "facebook" => (&[JPEG, PNG], 10_000_000),
        "youtube" => (&[JPEG, PNG], 2_000_000),
        _ => (&[], MAX_MEDIA_BYTES),
    }
}

/// Checks what probes found of a post's cover (already through `validate_cover`) and of its one
/// media item, which must be a video. `None` where a probe got no answer: not refused.
pub fn validate_cover_facts(
    platform: &str,
    cover: Option<MediaFact>,
    video: Option<MediaFact>,
) -> Result<(), (Invalid, String)> {
    check_cover_facts(platform, cover, video)
        .map_or(Ok(()), |p| Err((p.invalid, p.detail.unwrap_or_default())))
}

/// `validate_cover_facts`, as a problem.
pub fn check_cover_facts(
    platform: &str,
    cover: Option<MediaFact>,
    video: Option<MediaFact>,
) -> Option<Problem> {
    if video.is_some_and(|v| !v.content_type.starts_with("video/")) {
        return Some(Problem {
            detail: Some("A cover needs a post with exactly one video.".into()),
            ..Problem::new(Invalid::CoverNeedsOneVideo)
        });
    }
    let c = cover?;
    let (types, max) = cover_limits(platform);
    if !types.contains(&c.content_type) {
        let what = if types.contains(&WEBP) {
            "JPEG, PNG or WebP"
        } else {
            "JPEG or PNG"
        };
        return Some(Problem {
            detail: Some(format!("The cover image is not a {what}.")),
            ..Problem::new(Invalid::InvalidCoverType)
        });
    }
    let size = c.size.filter(|s| *s > max)?;
    let detail = format!("The cover image is over {} MB.", max / 1_000_000);
    Some(Problem::over(Invalid::CoverTooLarge, max, size, detail))
}

/// The privacy levels TikTok knows; an account is offered some of them.
pub const TIKTOK_PRIVACY_LEVELS: [&str; 4] = [
    "PUBLIC_TO_EVERYONE",
    "MUTUAL_FOLLOW_FRIENDS",
    "FOLLOWER_OF_CREATOR",
    "SELF_ONLY",
];

/// What a user chose for a TikTok post, as far as the rules of TikTok's Content Sharing
/// Guidelines go.
pub struct TikTokChoice<'a> {
    pub privacy_level: Option<&'a str>,
    pub commercial_content: bool,
    pub your_brand: bool,
    pub branded_content: bool,
}

/// Checks a post's TikTok settings for `platform`: only TikTok takes them. The user must pick
/// the privacy level (it has no default), the disclosure needs one of its two boxes, and
/// branded content cannot be private. Whether the account is offered the level is known only
/// at publish.
pub fn validate_tiktok(platform: &str, choice: Option<TikTokChoice>) -> Result<(), Invalid> {
    let Some(c) = choice else {
        return Ok(());
    };
    if platform != "tiktok" {
        return Err(Invalid::TikTokUnsupported);
    }
    let level = c.privacy_level.ok_or(Invalid::TikTokPrivacyRequired)?;
    if !TIKTOK_PRIVACY_LEVELS.contains(&level) {
        return Err(Invalid::InvalidTikTokPrivacy);
    }
    match (c.commercial_content, c.your_brand || c.branded_content) {
        (false, true) => return Err(Invalid::InvalidTikTokDisclosure),
        (true, false) => return Err(Invalid::TikTokDisclosureIncomplete),
        _ => {}
    }
    if c.branded_content && level == "SELF_ONLY" {
        return Err(Invalid::TikTokBrandedPrivate);
    }
    Ok(())
}

/// The visibilities a YouTube upload may have (`privacyStatus`).
pub const YOUTUBE_PRIVACY: [&str; 3] = ["private", "unlisted", "public"];

/// Checks a post's YouTube settings for `platform`: only YouTube takes them, and a `privacy`
/// given must be one YouTube knows. `settings` is `None` without settings, else their privacy
/// (`None` there means private).
pub fn validate_youtube(platform: &str, settings: Option<Option<&str>>) -> Result<(), Invalid> {
    let Some(privacy) = settings else {
        return Ok(());
    };
    if platform != "youtube" {
        return Err(Invalid::YouTubeUnsupported);
    }
    match privacy {
        Some(p) if !YOUTUBE_PRIVACY.contains(&p) => Err(Invalid::InvalidYouTubePrivacy),
        _ => Ok(()),
    }
}

/// How a trial reel becomes a normal Reel shown to followers (Meta's `graduation_strategy`):
/// `MANUAL` (the account shares it in the Instagram app) or `SS_PERFORMANCE` (Instagram shares
/// it when it performs well with non-followers).
pub const TRIAL_GRADUATION: [&str; 2] = ["MANUAL", "SS_PERFORMANCE"];

/// Checks a post's Instagram settings for `platform`: only Instagram takes them, and a trial
/// reel's graduation must be one Meta knows. `settings` is `None` without settings, else their
/// trial reel graduation (`None` there means a normal post). A trial reel is a Reel, so the post
/// has exactly one media item; that it is a video is known only once it is downloaded, so
/// publish checks that, before anything goes out.
pub fn validate_instagram(
    platform: &str,
    settings: Option<Option<&str>>,
    media: &[String],
) -> Result<(), Invalid> {
    let Some(trial) = settings else {
        return Ok(());
    };
    if platform != "instagram" {
        return Err(Invalid::InstagramUnsupported);
    }
    match trial {
        Some(t) if !TRIAL_GRADUATION.contains(&t) => Err(Invalid::InvalidTrialReel),
        Some(_) if media.len() != 1 => Err(Invalid::TrialReelNeedsOneVideo),
        _ => Ok(()),
    }
}

/// What a user chose for a Pinterest pin, as far as its rules go without a call.
pub struct PinterestChoice<'a> {
    pub board_id: Option<&'a str>,
    pub title: Option<&'a str>,
    pub link: Option<&'a str>,
}

/// Every problem of a post's Pinterest settings for `platform`: only Pinterest takes them, a board
/// id is digits, the title fits and the link is a web address. Blank values count as absent.
pub fn check_pinterest(platform: &str, choice: Option<PinterestChoice>) -> Vec<Problem> {
    let Some(c) = choice else {
        return Vec::new();
    };
    if platform != "pinterest" {
        return vec![Problem::new(Invalid::PinterestUnsupported)];
    }
    let mut found = Vec::new();
    fn some(v: Option<&str>) -> Option<&str> {
        v.map(str::trim).filter(|s| !s.is_empty())
    }
    if some(c.board_id).is_some_and(|b| !b.bytes().all(|b| b.is_ascii_digit())) {
        found.push(Problem::new(Invalid::InvalidPinterestBoard));
    }
    if let Some(n) = some(c.title)
        .map(|t| t.chars().count())
        .filter(|n| *n > PINTEREST_MAX_TITLE)
    {
        let detail = format!("The title is {n} characters; the limit is {PINTEREST_MAX_TITLE}.");
        found.push(Problem::over(
            Invalid::PinterestTitleTooLong,
            PINTEREST_MAX_TITLE as u64,
            n as u64,
            detail,
        ));
    }
    if some(c.link).is_some_and(|l| !web_url(l)) {
        found.push(Problem::new(Invalid::InvalidPinterestLink));
    }
    found
}

/// The first of `bodies` (a post's, then each thread part's) over `X_MAX_WEIGHT`, the limit of an
/// X account without long posts, with its 1-based part.
pub fn check_x_short<'a>(bodies: impl IntoIterator<Item = &'a str>) -> Option<Problem> {
    bodies.into_iter().enumerate().find_map(|(i, body)| {
        let actual = x_weight(&without_mentions(body));
        let detail = format!(
            "The text is {actual} characters as X counts them; the limit is {X_MAX_WEIGHT}."
        );
        (actual > X_MAX_WEIGHT).then(|| Problem {
            part: (i > 0).then_some(i),
            ..Problem::over(Invalid::TooLong, X_MAX_WEIGHT as u64, actual as u64, detail)
        })
    })
}

/// The problems of the alt texts `alt` of `media` (parallel lists, a shorter `alt` leaves the
/// last images without): more texts than media, a control character other than a line break,
/// or a text over `MAX_ALT_CHARS` once trimmed. A tab or another whitespace control character is
/// not a problem: `normal_alt` turns it into a space.
pub fn check_alt(media: &[String], alt: &[String]) -> Vec<Problem> {
    if alt.len() > media.len() {
        let detail = format!(
            "{} alt texts for {} media items; send at most one per item, in order.",
            alt.len(),
            media.len()
        );
        return vec![Problem {
            detail: Some(detail),
            ..Problem::new(Invalid::InvalidAlt)
        }];
    }
    let mut found = Vec::new();
    for (i, text) in alt.iter().enumerate() {
        let n = text.trim().chars().count();
        if text.chars().any(|c| c.is_control() && !c.is_whitespace()) {
            let detail = format!("The alt text of image {} has a control character.", i + 1);
            found.push(Problem {
                detail: Some(detail),
                ..Problem::new(Invalid::InvalidAlt)
            });
        } else if n > MAX_ALT_CHARS {
            let detail = format!(
                "The alt text of image {} has {n} characters; the limit is {MAX_ALT_CHARS}.",
                i + 1
            );
            found.push(Problem::over(
                Invalid::AltTooLong,
                MAX_ALT_CHARS as u64,
                n as u64,
                detail,
            ));
        }
    }
    found
}

/// The alt texts as saved: trimmed, line breaks as `\n`, a tab or other whitespace control character
/// a space, padded with empty texts to the media's
/// length, and none at all when every text is empty.
pub fn normal_alt(media_len: usize, alt: &[String]) -> Vec<String> {
    let mut alt: Vec<String> = alt
        .iter()
        .take(media_len)
        .map(|t| {
            let t = t.replace("\r\n", "\n");
            let t: String = t
                .chars()
                .map(|c| {
                    if c != '\n' && c.is_control() && c.is_whitespace() {
                        ' '
                    } else {
                        c
                    }
                })
                .collect();
            t.trim().to_owned()
        })
        .collect();
    if alt.iter().all(String::is_empty) {
        return Vec::new();
    }
    alt.resize(media_len, String::new());
    alt
}

/// Checks a thread's follow-up parts `(body, media)` for `platform`, each as a post of its own.
/// A part's error comes with its 1-based number.
pub fn validate_thread(
    platform: &str,
    parts: &[(&str, &[String])],
) -> Result<(), (Invalid, Option<usize>)> {
    first(check_thread(platform, parts), |p| (p.invalid, p.part))
}

/// Every problem `validate_thread` could answer, in its order, each part's with its `part`.
pub fn check_thread(platform: &str, parts: &[(&str, &[String])]) -> Vec<Problem> {
    if parts.is_empty() {
        return Vec::new();
    }
    if !matches!(platform, "bluesky" | "threads" | "x") {
        return vec![Problem::new(Invalid::ThreadUnsupported)];
    }
    if parts.len() > MAX_THREAD_PARTS {
        let detail = format!(
            "The thread has {} follow-up posts; the limit is {MAX_THREAD_PARTS}.",
            parts.len()
        );
        return vec![Problem::over(
            Invalid::TooManyParts,
            MAX_THREAD_PARTS as u64,
            parts.len() as u64,
            detail,
        )];
    }
    let mut found = Vec::new();
    for (i, (body, media)) in parts.iter().enumerate() {
        found.extend(check(platform, body, media).into_iter().map(|p| Problem {
            part: Some(i + 1),
            ..p
        }));
    }
    found
}

/// A link in a post body: UTF-8 byte offsets `[start, end)` and the URL, as Bluesky's link
/// facets want them.
#[derive(Debug, PartialEq, Eq)]
pub struct Link {
    pub start: usize,
    pub end: usize,
    pub url: String,
}

/// `http(s)://` links in `text`, each running to the next whitespace or the sentence mark of
/// a script that writes no space after it (`।` `。` `、` `，` and the like), without trailing
/// punctuation such as `.` `,` `)` or `!`.
pub fn links(text: &str) -> Vec<Link> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = next_scheme(&text[from..]) {
        let start = from + at;
        let tail = &text[start..];
        let len = tail
            .find(|c: char| c.is_whitespace() || ends_link(c))
            .unwrap_or(tail.len());
        let url = tail[..len].trim_end_matches(['.', ',', ';', ':', '!', '?', ')', '"', '\'']);
        let end = start + url.len();
        if url.len() > "https://".len() {
            found.push(Link {
                start,
                end,
                url: url.to_owned(),
            });
        }
        from = start + len.max(1);
    }
    found
}

/// A sentence mark of Bengali, Hindi or East Asian text, which is no part of a link and often
/// follows one with no space: the danda `।` `॥`, and the full-width or ideographic `。` `、`
/// `，` `！` `？` `；` `：` `）` `」` `』` `】`.
fn ends_link(c: char) -> bool {
    matches!(
        c,
        '\u{0964}'
            | '\u{0965}'
            | '\u{3002}'
            | '\u{3001}'
            | '\u{FF0C}'
            | '\u{FF01}'
            | '\u{FF1F}'
            | '\u{FF1B}'
            | '\u{FF1A}'
            | '\u{FF09}'
            | '\u{300D}'
            | '\u{300F}'
            | '\u{3011}'
    )
}

/// Where the next `http://` or `https://` starts, at the start of the text or after
/// whitespace or an opening bracket.
fn next_scheme(text: &str) -> Option<usize> {
    let mut search = 0;
    loop {
        let rel = text[search..]
            .find("https://")
            .into_iter()
            .chain(text[search..].find("http://"))
            .min()?;
        let at = search + rel;
        let before = text[..at].chars().next_back();
        if before.is_none_or(|c| c.is_whitespace() || c == '(') {
            return Some(at);
        }
        search = at + 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_link_added_for_a_mention_counts() {
        for (platform, max) in [
            ("telegram", TELEGRAM_MAX_CHARS),
            ("facebook", FACEBOOK_MAX_CHARS),
        ] {
            let room = "a".repeat(max - MENTION_LINK_ROOM);
            let fits = format!("{room} {{{{post:1}}}}");
            assert_eq!(validate(platform, &fits, &[]), Ok(()), "{platform}");
            let over = format!("{room}a {{{{post:1}}}}");
            assert_eq!(validate(platform, &over, &[]), Err(Invalid::TooLong));
            // Without a mention the whole limit is the text's.
            assert_eq!(validate(platform, &"a".repeat(max), &[]), Ok(()));
        }
        let long = format!("{} {{{{post:1}}}}", "a".repeat(LINKEDIN_MAX_CHARS));
        assert_eq!(validate("linkedin", &long, &[]), Ok(()));
    }

    #[test]
    fn alt_texts_are_checked_against_their_media() {
        let media = strs(&["https://a/1.png", "https://a/2.png"]);
        assert!(check_alt(&media, &[]).is_empty());
        assert!(check_alt(&media, &strs(&["a cat", ""])).is_empty());
        let long = "x".repeat(MAX_ALT_CHARS);
        assert!(check_alt(&media, &[format!("  {long}  ")]).is_empty());
        let too = check_alt(&media, &[String::new(), "y".repeat(MAX_ALT_CHARS + 1)]);
        assert_eq!(too[0].invalid, Invalid::AltTooLong);
        assert_eq!((too[0].limit, too[0].actual), (Some(1000), Some(1001)));
        let more = check_alt(&media, &strs(&["a", "b", "c"]));
        assert_eq!(more[0].invalid, Invalid::InvalidAlt);
        let ctrl = check_alt(&media, &strs(&["bad\u{7}"]));
        assert_eq!(ctrl[0].invalid, Invalid::InvalidAlt);
        assert!(check_alt(&media, &strs(&["two\nlines\r\n"])).is_empty());
        assert!(check_alt(&media, &strs(&["a\tb\u{b}c\u{c}d\re"])).is_empty());
        assert_eq!(
            check_alt(&media, &strs(&["a\tb\u{0}"]))[0].invalid,
            Invalid::InvalidAlt
        );
    }

    #[test]
    fn alt_texts_are_saved_trimmed_and_aligned() {
        assert!(normal_alt(2, &[]).is_empty());
        assert!(normal_alt(2, &strs(&["  ", ""])).is_empty());
        assert_eq!(normal_alt(3, &strs(&[" a ", ""])), strs(&["a", "", ""]));
        assert_eq!(normal_alt(1, &strs(&["a\r\nb"])), strs(&["a\nb"]));
        assert_eq!(
            normal_alt(1, &strs(&["\ta\tb\u{b}c\rd\n"])),
            strs(&["a b c d"])
        );
    }

    #[test]
    fn telegram_takes_4096_characters_and_an_album_of_ten_photos_and_videos() {
        let media = |n: usize| vec!["https://a.example/1.jpg".to_owned(); n];
        assert_eq!(telegram_length("héllo"), 5);
        // An emoji outside the basic plane is two UTF-16 code units.
        assert_eq!(telegram_length("a\u{1F600}"), 3);
        assert_eq!(validate("telegram", &"a".repeat(4096), &[]), Ok(()));
        assert_eq!(
            validate("telegram", &"a".repeat(4097), &[]),
            Err(Invalid::TooLong)
        );
        assert_eq!(
            validate("telegram", &"\u{1F600}".repeat(2049), &[]),
            Err(Invalid::TooLong)
        );
        // With media the limit is the same: a caption over 1024 follows as its own message.
        assert_eq!(validate("telegram", &"a".repeat(4096), &media(1)), Ok(()));
        assert_eq!(
            validate("telegram", &"a".repeat(4097), &media(3)),
            Err(Invalid::TooLong)
        );
        let over = &check("telegram", &"a".repeat(5000), &[])[0];
        assert_eq!((over.limit, over.actual), (Some(4096), Some(5000)));
        assert_eq!(validate("telegram", "", &media(1)), Ok(()));
        assert_eq!(validate("telegram", " ", &[]), Err(Invalid::Empty));
        assert_eq!(validate("telegram", "hi", &media(10)), Ok(()));
        assert_eq!(
            validate("telegram", "hi", &media(11)),
            Err(Invalid::TooManyImages)
        );
        assert_eq!(
            validate_thread("telegram", &[("two", &media(0)[..])]),
            Err((Invalid::ThreadUnsupported, None))
        );
        assert_eq!(
            validate_first_comment("telegram", Some("hi")),
            Err(Invalid::FirstCommentUnsupported)
        );
        assert_eq!(
            validate_cover("telegram", Some("https://a.example/c.jpg"), &media(1)),
            Err(Invalid::CoverUnsupported)
        );
        let f = |t: &'static str, size: u64| {
            Some(MediaFact {
                content_type: t,
                size: Some(size),
                animated: false,
            })
        };
        let code = |facts: &[Option<MediaFact>]| {
            validate_media_facts("telegram", facts).map_err(|(i, _)| i.code())
        };
        let jpg = f(JPEG, 1_000);
        // An album mixes photos and videos.
        assert_eq!(code(&[jpg, f(PNG, 1), f(WEBP, 1), f(MP4, 1)]), Ok(()));
        assert_eq!(code(&[f(MP4, 50_000_000), f(MP4, 1)]), Ok(()));
        assert_eq!(code(&[f(MP4, 50_000_001)]), Err("media_too_large"));
        // A still photo over the limit is shrunk when it publishes.
        assert_eq!(code(&[f(PNG, 30_000_000)]), Ok(()));
        let moving = Some(MediaFact {
            content_type: WEBP,
            size: Some(10_000_001),
            animated: true,
        });
        assert_eq!(code(&[moving]), Err("media_too_large"));
        for other in [GIF, MOV, PDF] {
            assert_eq!(code(&[f(other, 1)]), Err("media_type_not_supported"));
        }
        let (_, msg) = validate_media_facts("telegram", &[f(MP4, 50_000_001)]).unwrap_err();
        assert_eq!(msg, "Media 1 is over 50 MB, Telegram's limit for a video.");
        assert_eq!(
            image_limit("telegram"),
            Some(("Telegram", 10_000_000, 5000))
        );
        assert_eq!(video_limit("telegram"), Some(("Telegram", 50_000_000)));
    }

    #[test]
    fn bluesky_limits() {
        let ok = |body: &str, media: &[&str]| {
            let media: Vec<String> = media.iter().map(|m| (*m).to_owned()).collect();
            validate("bluesky", body, &media)
        };
        assert_eq!(ok("hello", &[]), Ok(()));
        assert_eq!(ok("", &["https://a.example/i.png"]), Ok(()));
        let drive = "https://drive.google.com/file/d/1AbC-d_9/view?usp=sharing";
        assert_eq!(ok("", &[drive]), Ok(()), "Drive share links are media");
        assert_eq!(ok("  ", &[]), Err(Invalid::Empty));
        // Graphemes, not chars: 300 "e" plus a combining accent are 600 chars but 300 graphemes.
        assert_eq!(ok(&"e\u{301}".repeat(300), &[]), Ok(()));
        // And bytes: a family emoji is one grapheme of 18 bytes.
        let family = "👨‍👩‍👧";
        assert_eq!(family.len(), 18);
        assert_eq!(ok(&family.repeat(166), &[]), Ok(()), "2988 bytes");
        assert_eq!(
            ok(&family.repeat(167), &[]),
            Err(Invalid::TooLong),
            "3006 bytes"
        );
        assert_eq!(ok(&family.repeat(300), &[]), Err(Invalid::TooLong));
        assert_eq!(ok(&"a".repeat(301), &[]), Err(Invalid::TooLong));
        let five = ["https://a.example/1.png"; 5];
        assert_eq!(ok("x", &five), Err(Invalid::TooManyImages));
        assert_eq!(ok("x", &five[..4]), Ok(()));
        for bad in [
            "http://a.example/i.png",
            "https://",
            "https:///x",
            "https://a b.example/x",
            "https://user@a.example/x",
            "ftp://a.example/x",
        ] {
            assert_eq!(ok("x", &[bad]), Err(Invalid::InvalidMedia), "{bad}");
        }
        assert_eq!(
            validate("myspace", "hi", &[]),
            Err(Invalid::UnsupportedPlatform)
        );
    }

    #[test]
    fn threads_counts_an_emoji_by_its_utf8_bytes() {
        assert_eq!(threads_length("abc"), 3);
        assert_eq!(threads_length("é©™"), 3);
        assert_eq!(threads_length("😀"), 4);
        // Woman, joiner, woman, joiner, girl: 4 + 3 + 4 + 3 + 4 bytes.
        assert_eq!(threads_length("👩‍👩‍👧"), 18);
        // Heart with a variation selector: 3 + 3 bytes; a flag is two 4-byte letters.
        assert_eq!(threads_length("❤️"), 6);
        assert_eq!(threads_length("🇧🇩"), 8);
        // A digit with a keycap: 1 + 3 + 3 bytes.
        assert_eq!(threads_length("1️⃣"), 7);
        // Skin tone and a tag flag are part of their emoji.
        assert_eq!(threads_length("👍🏽"), 8);
        // Text-style symbols count one each, with or without a joiner in the text around them.
        assert_eq!(threads_length("✓★♥©™"), 5);
        // A Bangla conjunct (ra, joiner, virama, ya) is four characters, not twelve bytes.
        assert_eq!(threads_length("র\u{200D}্য"), 4);
        // An emoji exactly at the limit still fits.
        assert_eq!(
            validate("threads", &format!("{}😀", "a".repeat(496)), &[]),
            Ok(())
        );
    }

    #[test]
    fn threads_limits() {
        let media = |n: usize| vec!["https://a.example/1.png".to_owned(); n];
        assert_eq!(validate("threads", &"a".repeat(500), &[]), Ok(()));
        assert_eq!(validate("threads", &"é".repeat(500), &[]), Ok(()));
        // An emoji counts its UTF-8 bytes: 4 for most, so 125 of them fill the 500.
        assert_eq!(validate("threads", &"😀".repeat(125), &[]), Ok(()));
        assert_eq!(
            validate("threads", &"😀".repeat(126), &[]),
            Err(Invalid::TooLong)
        );
        assert_eq!(
            validate("threads", &format!("{}😀", "a".repeat(497)), &[]),
            Err(Invalid::TooLong)
        );
        assert_eq!(
            validate("threads", &"a".repeat(501), &[]),
            Err(Invalid::TooLong)
        );
        assert_eq!(validate("threads", "x", &media(20)), Ok(()));
        assert_eq!(
            validate("threads", "x", &media(21)),
            Err(Invalid::TooManyImages)
        );
        assert_eq!(validate("threads", " ", &[]), Err(Invalid::Empty));
        assert_eq!(
            validate_thread("threads", &[("two", &media(0)[..])]),
            Ok(())
        );
    }

    #[test]
    fn x_counts_weight_with_links_at_23() {
        assert_eq!(x_weight("hello"), 5);
        assert_eq!(x_weight("é ü"), 3);
        // CJK and emoji count 2.
        assert_eq!(x_weight("日本"), 4);
        assert_eq!(x_weight("🙂"), 2);
        // Every link is 23, however long or short, and trailing punctuation stays outside it.
        assert_eq!(x_weight("https://example.com/a/very/long/path?x=1"), 23);
        assert_eq!(x_weight("http://a.co"), 23);
        assert_eq!(x_weight("see https://example.com."), 4 + 23 + 1);
        assert_eq!(x_weight("example.com/x"), 23);
        assert_eq!(x_weight("e.g. this"), 9);
        assert_eq!(x_weight("a\nb  c"), 6);
    }

    #[test]
    fn x_limits() {
        let media = |n: usize| vec!["https://a.example/1.png".to_owned(); n];
        // Every post is held to the long limit here; `check_x_short` holds it to 280.
        assert_eq!(validate("x", &"a".repeat(25_000), &[]), Ok(()));
        assert_eq!(
            validate("x", &"a".repeat(25_001), &[]),
            Err(Invalid::TooLong)
        );
        assert_eq!(
            validate("x", &"日".repeat(12_501), &[]),
            Err(Invalid::TooLong)
        );
        assert_eq!(validate("x", "x", &media(4)), Ok(()));
        assert_eq!(validate("x", "x", &media(5)), Err(Invalid::TooManyImages));
        assert_eq!(validate("x", "", &media(1)), Ok(()));
        assert_eq!(validate("x", " ", &[]), Err(Invalid::Empty));
        assert_eq!(
            validate_thread("x", &[("two", &media(0)[..]), ("three", &media(4)[..])]),
            Ok(())
        );
        assert_eq!(
            validate_thread("x", &[("two", &media(0)[..]), (&"a".repeat(25_001), &[])]),
            Err((Invalid::TooLong, Some(2)))
        );
    }

    #[test]
    fn x_short_limits() {
        let short = |bodies: &[&str]| check_x_short(bodies.iter().copied());
        assert_eq!(short(&[&"a".repeat(280)]), None);
        let p = short(&[&"a".repeat(281)]).unwrap();
        assert_eq!(
            (p.invalid, p.part, p.limit, p.actual),
            (Invalid::TooLong, None, Some(280), Some(281))
        );
        // 140 CJK characters weigh 280.
        assert_eq!(short(&[&"日".repeat(140)]), None);
        assert!(short(&[&"日".repeat(141)]).is_some());
        let link = |n| format!("{} https://example.com/{}", "a".repeat(n), "b".repeat(80));
        assert_eq!(short(&[&link(256)]), None);
        assert!(short(&[&link(257)]).is_some());
        // A thread part: its 1-based number.
        let p = short(&["one", "two", &"a".repeat(281)]).unwrap();
        assert_eq!(p.part, Some(2));
    }

    #[test]
    fn linkedin_limits() {
        let media = |n: usize| vec!["https://a.example/1.png".to_owned(); n];
        assert_eq!(validate("linkedin", &"a".repeat(3000), &[]), Ok(()));
        assert_eq!(
            validate("linkedin", &"a".repeat(3001), &[]),
            Err(Invalid::TooLong)
        );
        assert_eq!(validate("linkedin", "x", &media(20)), Ok(()));
        assert_eq!(
            validate("linkedin", "x", &media(21)),
            Err(Invalid::TooManyImages)
        );
        assert_eq!(
            validate_thread("linkedin", &[("two", &media(0)[..])]),
            Err((Invalid::ThreadUnsupported, None))
        );
    }

    #[test]
    fn tiktok_takes_a_caption_on_one_video_or_up_to_35_photos() {
        let media = |n: usize| -> Vec<String> {
            (0..n)
                .map(|i| format!("https://a.example/{i}.mp4"))
                .collect()
        };
        assert_eq!(validate("tiktok", "hi", &media(1)), Ok(()));
        assert_eq!(validate("tiktok", "", &media(1)), Ok(()));
        assert_eq!(validate("tiktok", "hi", &media(35)), Ok(()));
        assert_eq!(
            validate("tiktok", "hi", &media(36)),
            Err(Invalid::TooManyImages)
        );
        assert_eq!(validate("tiktok", "hi", &[]), Err(Invalid::MediaRequired));
        assert_eq!(validate("tiktok", "", &[]), Err(Invalid::Empty));
        assert_eq!(validate("tiktok", &"a".repeat(2200), &media(1)), Ok(()));
        assert_eq!(
            validate("tiktok", &"a".repeat(2201), &media(1)),
            Err(Invalid::TooLong)
        );
        // An emoji counts as two units.
        assert_eq!(validate("tiktok", &"🙂".repeat(1100), &media(1)), Ok(()));
        assert_eq!(
            validate("tiktok", &"🙂".repeat(1101), &media(1)),
            Err(Invalid::TooLong)
        );
    }

    #[test]
    fn youtube_takes_one_video_titled_by_the_first_line() {
        let video = |n: usize| vec!["https://a.example/1.mp4".to_owned(); n];
        assert_eq!(
            youtube_text("  Title \n\n rest\nmore \n"),
            ("Title", "rest\nmore")
        );
        assert_eq!(youtube_text("Only a title"), ("Only a title", ""));
        assert_eq!(validate("youtube", "Title\nabout it", &video(1)), Ok(()));
        // One video, and a body to title it.
        assert_eq!(
            validate("youtube", "Title", &[]),
            Err(Invalid::MediaRequired)
        );
        assert_eq!(
            validate("youtube", "Title", &video(2)),
            Err(Invalid::TooManyImages)
        );
        assert_eq!(validate("youtube", "  \n ", &video(1)), Err(Invalid::Empty));
        assert_eq!(validate("youtube", "", &[]), Err(Invalid::Empty));
        // 100 characters of title, 5000 bytes of description.
        let title = |n: usize| "é".repeat(n);
        assert_eq!(validate("youtube", &title(100), &video(1)), Ok(()));
        assert_eq!(
            validate("youtube", &title(101), &video(1)),
            Err(Invalid::TooLong)
        );
        let body = |n: usize| format!("T\n{}", "a".repeat(n));
        assert_eq!(validate("youtube", &body(5000), &video(1)), Ok(()));
        assert_eq!(
            validate("youtube", &body(5001), &video(1)),
            Err(Invalid::TooLong)
        );
        let bytes = format!("T\n{}", "é".repeat(2501));
        assert_eq!(
            validate("youtube", &bytes, &video(1)),
            Err(Invalid::TooLong)
        );
        assert_eq!(
            validate("youtube", "a <b>", &video(1)),
            Err(Invalid::InvalidText)
        );
        assert_eq!(
            validate("youtube", "T\n1 > 0", &video(1)),
            Err(Invalid::InvalidText)
        );
        assert_eq!(
            validate_thread("youtube", &[("two", &video(0)[..])]),
            Err((Invalid::ThreadUnsupported, None))
        );
    }

    #[test]
    fn instagram_settings_are_a_trial_reel_of_one_item() {
        let one = vec!["https://e.x/v.mp4".to_owned()];
        let two = vec![one[0].clone(), one[0].clone()];
        assert_eq!(validate_instagram("facebook", None, &one), Ok(()));
        assert_eq!(
            validate_instagram("facebook", Some(None), &one),
            Err(Invalid::InstagramUnsupported)
        );
        assert_eq!(validate_instagram("instagram", Some(None), &two), Ok(()));
        for g in TRIAL_GRADUATION {
            assert_eq!(validate_instagram("instagram", Some(Some(g)), &one), Ok(()));
            assert_eq!(
                validate_instagram("instagram", Some(Some(g)), &two),
                Err(Invalid::TrialReelNeedsOneVideo)
            );
        }
        assert_eq!(
            validate_instagram("instagram", Some(Some("manual")), &one),
            Err(Invalid::InvalidTrialReel)
        );
    }

    #[test]
    fn facebook_and_instagram_limits() {
        let media = |n: usize| vec!["https://a.example/1.jpg".to_owned(); n];
        assert_eq!(validate("facebook", "text only", &[]), Ok(()));
        assert_eq!(
            validate("facebook", &"a".repeat(63_206), &media(10)),
            Ok(())
        );
        assert_eq!(
            validate("facebook", &"a".repeat(63_207), &[]),
            Err(Invalid::TooLong)
        );
        assert_eq!(
            validate("facebook", "x", &media(11)),
            Err(Invalid::TooManyImages)
        );
        assert_eq!(
            validate("instagram", "no picture", &[]),
            Err(Invalid::MediaRequired)
        );
        assert_eq!(validate("instagram", "", &media(1)), Ok(()));
        assert_eq!(validate("instagram", &"a".repeat(2200), &media(20)), Ok(()));
        assert_eq!(
            validate("instagram", &"a".repeat(2201), &media(1)),
            Err(Invalid::TooLong)
        );
        assert_eq!(
            validate("instagram", "x", &media(21)),
            Err(Invalid::TooManyImages)
        );
        assert_eq!(validate("instagram", " ", &[]), Err(Invalid::Empty));
        for p in ["facebook", "instagram"] {
            assert_eq!(
                validate_thread(p, &[("two", &media(1)[..])]),
                Err((Invalid::ThreadUnsupported, None))
            );
        }
    }

    #[test]
    fn first_comments_are_for_four_platforms_with_their_limits() {
        assert_eq!(first_comment(None), None);
        assert_eq!(first_comment(Some(" \n")), None);
        assert_eq!(first_comment(Some("src")), Some("src"));
        for p in ["bluesky", "threads", "x", "tiktok"] {
            assert_eq!(validate_first_comment(p, None), Ok(()), "{p} without");
            assert_eq!(
                validate_first_comment(p, Some("hi")),
                Err(Invalid::FirstCommentUnsupported),
                "{p}"
            );
        }
        for (p, max) in [
            ("facebook", 8000),
            ("instagram", 2200),
            ("linkedin", 1250),
            ("youtube", 10_000),
        ] {
            assert_eq!(validate_first_comment(p, Some(&"é".repeat(max))), Ok(()));
            assert_eq!(
                validate_first_comment(p, Some(&"é".repeat(max + 1))),
                Err(Invalid::FirstCommentTooLong),
                "{p}"
            );
        }
    }

    #[test]
    fn a_cover_is_for_one_video_on_three_platforms() {
        let one = vec!["https://a.example/v.mp4".to_owned()];
        let two = vec![one[0].clone(), one[0].clone()];
        let c = Some("https://a.example/c.jpg");
        assert_eq!(cover(None), None);
        assert_eq!(cover(Some("  ")), None);
        assert_eq!(cover(Some(" https://a.example/c.jpg ")), c);
        for p in ["instagram", "facebook", "youtube", "tiktok", "x"] {
            assert_eq!(validate_cover(p, None, &two), Ok(()), "{p} without");
        }
        for p in ["instagram", "facebook", "youtube"] {
            assert_eq!(validate_cover(p, c, &one), Ok(()), "{p}");
            assert_eq!(validate_cover(p, c, &[]), Err(Invalid::CoverNeedsOneVideo));
            assert_eq!(validate_cover(p, c, &two), Err(Invalid::CoverNeedsOneVideo));
            assert_eq!(
                validate_cover(p, Some("http://a.example/c.jpg"), &one),
                Err(Invalid::InvalidCover)
            );
        }
        for p in ["tiktok", "x", "linkedin", "threads", "bluesky"] {
            assert_eq!(validate_cover(p, c, &one), Err(Invalid::CoverUnsupported));
        }
    }

    #[test]
    fn media_facts_are_checked_against_each_publisher() {
        let f = |t: &'static str, size: u64| {
            Some(MediaFact {
                content_type: t,
                size: Some(size),
                animated: false,
            })
        };
        let code = |p: &str, facts: &[Option<MediaFact>]| {
            validate_media_facts(p, facts).map_err(|(e, _)| e.code())
        };
        let (jpg, png, gif, mp4) = (
            f(JPEG, 500_000),
            f(PNG, 500_000),
            f(GIF, 500_000),
            f(MP4, 50_000_000),
        );
        // Unknown files are never refused.
        assert_eq!(code("tiktok", &[None, None]), Ok(()));
        assert_eq!(code("tiktok", &[mp4, None]), Err("mixed_media"));
        assert_eq!(code("tiktok", &[mp4, jpg]), Err("mixed_media"));
        assert_eq!(code("tiktok", &[jpg, jpg]), Ok(()));
        // Publishing turns a PNG into a JPEG for TikTok and Instagram.
        assert_eq!(code("tiktok", &[png]), Ok(()));
        assert_eq!(code("tiktok", &[gif]), Err("media_type_not_supported"));
        // A still image over the platform's limit is shrunk when it publishes, a GIF is not.
        assert_eq!(code("bluesky", &[f(PNG, 3_000_000)]), Ok(()));
        assert_eq!(code("bluesky", &[jpg, f(JPEG, 2_000_000)]), Ok(()));
        assert_eq!(code("bluesky", &[f(WEBP, 99_000_000)]), Ok(()));
        assert_eq!(
            code("bluesky", &[f(PNG, 100_000_001)]),
            Err("media_too_large")
        );
        let (_, msg) = validate_media_facts("bluesky", &[jpg, f(GIF, 1_000_001)]).unwrap_err();
        assert_eq!(msg, "Media 2 is over 1 MB, Bluesky's limit for a GIF.");
        // Nor is an animated WebP or PNG, which would lose its animation; a small one passes.
        let moving = |t: &'static str, size: u64| {
            Some(MediaFact {
                content_type: t,
                size: Some(size),
                animated: true,
            })
        };
        let (_, msg) = validate_media_facts("bluesky", &[moving(WEBP, 1_000_001)]).unwrap_err();
        assert_eq!(
            msg,
            "Media 1 is over 1 MB, Bluesky's limit for an animated image."
        );
        assert_eq!(code("bluesky", &[moving(PNG, 900_000)]), Ok(()));
        assert_eq!(code("x", &[moving(PNG, 5_000_000)]), Ok(()));
        assert_eq!(code("x", &[moving(PNG, 5_000_001)]), Err("media_too_large"));
        assert_eq!(code("threads", &[moving(PNG, 50_000_000)]), Ok(()));
        assert_eq!(code("bluesky", &[f(MP4, 90_000_000)]), Ok(()));
        assert_eq!(
            code("bluesky", &[f(MP4, 100_000_001)]),
            Err("media_too_large")
        );
        assert_eq!(code("bluesky", &[mp4, jpg]), Err("mixed_media"));
        assert_eq!(code("x", &[gif, jpg]), Err("mixed_media"));
        assert_eq!(code("x", &[f(PNG, 6_000_000)]), Ok(()));
        assert_eq!(code("x", &[f(JPEG, 5_000_001)]), Ok(()));
        assert_eq!(code("x", &[f(GIF, 14_000_000)]), Ok(()));
        assert_eq!(code("x", &[f(GIF, 15_000_001)]), Err("media_too_large"));
        // A video has its platform's limit where that is under brain's 1 GiB, else brain's.
        assert_eq!(code("x", &[f(MOV, 500_000_000)]), Ok(()));
        assert_eq!(code("x", &[f(MOV, 512_000_001)]), Err("media_too_large"));
        // An over-limit video says the limit and the size, as every size problem does.
        let over = check_media_facts("x", &[f(MOV, 512_000_001)]);
        assert_eq!(over.len(), 1);
        assert_eq!(
            (over[0].limit, over[0].actual),
            (Some(512_000_000), Some(512_000_001))
        );
        let over = check_media_facts("youtube", &[f(MP4, MAX_VIDEO_BYTES + 7)]);
        assert_eq!(
            (over[0].limit, over[0].actual),
            (Some(MAX_VIDEO_BYTES), Some(MAX_VIDEO_BYTES + 7))
        );
        // A lower `MEDIA_MAX_BYTES` is the limit of a video on every platform, never an image's.
        let over = check_media_facts_within("x", &[f(MOV, 50_000_001)], 50_000_000);
        assert_eq!(
            (over[0].limit, over[0].actual),
            (Some(50_000_000), Some(50_000_001))
        );
        assert!(check_media_facts_within("x", &[f(PNG, 60_000_000)], 50_000_000).is_empty());
        assert!(check_media_facts_within("x", &[f(MOV, 50_000_000)], 50_000_000).is_empty());
        assert_eq!(video_limit("x"), Some(("X", 512_000_000)));
        assert_eq!(video_limit("bluesky"), Some(("Bluesky", 100_000_000)));
        assert_eq!(video_limit("youtube"), None);
        for platform in ["threads", "instagram", "facebook", "tiktok", "youtube"] {
            assert_eq!(
                code(platform, &[f(MP4, MAX_VIDEO_BYTES)]),
                Ok(()),
                "{platform}"
            );
            assert_eq!(
                code(platform, &[f(MP4, MAX_VIDEO_BYTES + 1)]),
                Err("media_too_large"),
                "{platform}"
            );
        }
        assert_eq!(code("linkedin", &[f(MP4, MAX_VIDEO_BYTES)]), Ok(()));
        assert_eq!(
            code("linkedin", &[f(PDF, 100_000_001)]),
            Err("media_too_large")
        );
        assert_eq!(image_limit("bluesky"), Some(("Bluesky", 1_000_000, 2000)));
        assert_eq!(image_limit("x").map(|l| l.1), Some(5_000_000));
        assert_eq!(image_limit("threads"), None);
        assert_eq!(code("threads", &[mp4, jpg, png]), Ok(()));
        assert_eq!(code("threads", &[gif]), Err("media_type_not_supported"));
        assert_eq!(code("instagram", &[mp4, jpg]), Ok(()));
        assert_eq!(code("instagram", &[png, f(WEBP, 1)]), Ok(()));
        assert_eq!(code("instagram", &[gif]), Err("media_type_not_supported"));
        assert_eq!(code("facebook", &[mp4, jpg]), Err("mixed_media"));
        assert_eq!(code("linkedin", &[f(PDF, 1), jpg]), Err("mixed_media"));
        assert_eq!(code("linkedin", &[f(PDF, 1)]), Ok(()));
        assert_eq!(
            code("linkedin", &[f(MOV, 1)]),
            Err("media_type_not_supported")
        );
        assert_eq!(code("youtube", &[jpg]), Err("media_type_not_supported"));
        assert_eq!(code("youtube", &[f(MOV, 500_000_000)]), Ok(()));
        assert_eq!(
            code("youtube", &[f(MOV, MAX_VIDEO_BYTES + 1)]),
            Err("media_too_large")
        );
        assert_eq!(
            code("facebook", &[f(PDF, 1)]),
            Err("media_type_not_supported")
        );
    }

    #[test]
    fn cover_facts_need_a_video_and_the_platform_type_and_size() {
        let f = |t: &'static str, size| {
            Some(MediaFact {
                content_type: t,
                size,
                animated: false,
            })
        };
        let code = |p: &str, c, v| validate_cover_facts(p, c, v).map_err(|(e, _)| e.code());
        let video = f(MP4, Some(1));
        assert_eq!(code("instagram", f(JPEG, Some(1)), video), Ok(()));
        assert_eq!(code("instagram", None, None), Ok(()));
        assert_eq!(code("instagram", f(PNG, Some(1)), video), Ok(()));
        assert_eq!(
            code("instagram", f(GIF, Some(1)), video),
            Err("invalid_cover_type")
        );
        assert_eq!(
            code("youtube", f(WEBP, Some(1)), video),
            Err("invalid_cover_type")
        );
        assert_eq!(code("facebook", f(PNG, None), video), Ok(()));
        assert_eq!(
            code("youtube", f(JPEG, Some(2_000_001)), video),
            Err("cover_too_large")
        );
        assert_eq!(
            code("youtube", f(JPEG, Some(1)), f(JPEG, Some(1))),
            Err("cover_needs_one_video")
        );
    }

    #[test]
    fn youtube_settings_name_a_known_visibility_on_youtube_only() {
        assert_eq!(validate_youtube("x", None), Ok(()));
        assert_eq!(validate_youtube("youtube", None), Ok(()));
        assert_eq!(validate_youtube("youtube", Some(None)), Ok(()));
        for p in YOUTUBE_PRIVACY {
            assert_eq!(validate_youtube("youtube", Some(Some(p))), Ok(()));
        }
        assert_eq!(
            validate_youtube("youtube", Some(Some("Public"))),
            Err(Invalid::InvalidYouTubePrivacy)
        );
        assert_eq!(
            validate_youtube("tiktok", Some(Some("public"))),
            Err(Invalid::YouTubeUnsupported)
        );
    }

    #[test]
    fn tiktok_settings_follow_the_content_sharing_guidelines() {
        let c = |level: Option<&'static str>, on, brand, branded| {
            Some(TikTokChoice {
                privacy_level: level,
                commercial_content: on,
                your_brand: brand,
                branded_content: branded,
            })
        };
        let public = Some("PUBLIC_TO_EVERYONE");
        assert_eq!(validate_tiktok("x", None), Ok(()));
        assert_eq!(validate_tiktok("tiktok", None), Ok(()));
        assert_eq!(
            validate_tiktok("x", c(public, false, false, false)),
            Err(Invalid::TikTokUnsupported)
        );
        assert_eq!(
            validate_tiktok("tiktok", c(public, false, false, false)),
            Ok(())
        );
        assert_eq!(
            validate_tiktok("tiktok", c(None, false, false, false)),
            Err(Invalid::TikTokPrivacyRequired)
        );
        assert_eq!(
            validate_tiktok("tiktok", c(Some("EVERYONE"), false, false, false)),
            Err(Invalid::InvalidTikTokPrivacy)
        );
        assert_eq!(
            validate_tiktok("tiktok", c(public, false, true, false)),
            Err(Invalid::InvalidTikTokDisclosure)
        );
        assert_eq!(
            validate_tiktok("tiktok", c(public, true, false, false)),
            Err(Invalid::TikTokDisclosureIncomplete)
        );
        assert_eq!(
            validate_tiktok("tiktok", c(public, true, true, true)),
            Ok(())
        );
        let private = Some("SELF_ONLY");
        assert_eq!(
            validate_tiktok("tiktok", c(private, true, true, false)),
            Ok(())
        );
        assert_eq!(
            validate_tiktok("tiktok", c(private, true, false, true)),
            Err(Invalid::TikTokBrandedPrivate)
        );
        assert_eq!(
            validate_tiktok("tiktok", c(private, true, true, true)),
            Err(Invalid::TikTokBrandedPrivate)
        );
    }

    #[test]
    fn thread_parts_follow_the_platform_rules() {
        let img = vec!["https://a.example/1.png".to_owned(); 5];
        let part = |body: &'static str, n: usize| (body, &img[..n]);
        assert_eq!(validate_thread("bluesky", &[]), Ok(()));
        assert_eq!(validate_thread("linkedin", &[]), Ok(()));
        assert_eq!(
            validate_thread("linkedin", &[part("hi", 0)]),
            Err((Invalid::ThreadUnsupported, None))
        );
        let full = vec![part("hi", 4); MAX_THREAD_PARTS];
        assert_eq!(validate_thread("bluesky", &full), Ok(()));
        let over = vec![part("hi", 0); MAX_THREAD_PARTS + 1];
        assert_eq!(
            validate_thread("bluesky", &over),
            Err((Invalid::TooManyParts, None))
        );
        let long = "a".repeat(301);
        let parts = [part("ok", 0), (long.as_str(), &img[..0])];
        assert_eq!(
            validate_thread("bluesky", &parts),
            Err((Invalid::TooLong, Some(2)))
        );
        assert_eq!(
            validate_thread("bluesky", &[part("ok", 5)]),
            Err((Invalid::TooManyImages, Some(1)))
        );
        assert_eq!(
            validate_thread("bluesky", &[part(" ", 0)]),
            Err((Invalid::Empty, Some(1)))
        );
    }

    #[test]
    fn links_use_byte_offsets_and_drop_trailing_punctuation() {
        let text = "🦀 see https://example.com/a?b=1. and (http://x.org/y), ok";
        let found = links(text);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].url, "https://example.com/a?b=1");
        assert_eq!(&text[found[0].start..found[0].end], found[0].url);
        assert_eq!(found[0].start, "🦀 see ".len());
        assert_eq!(found[1].url, "http://x.org/y");
        assert_eq!(&text[found[1].start..found[1].end], found[1].url);
    }

    #[test]
    fn a_sentence_mark_of_another_script_ends_a_link() {
        for (text, url) in [
            ("দেখুন https://example.com/a। আরও", "https://example.com/a"),
            ("見て https://example.com/b。次", "https://example.com/b"),
            (
                "https://example.com/c、https://example.com/d",
                "https://example.com/c",
            ),
        ] {
            let found = links(text);
            assert_eq!(found[0].url, url, "{text}");
            assert_eq!(&text[found[0].start..found[0].end], url);
        }
        assert_eq!(
            links("https://example.com/c、https://example.com/d").len(),
            1
        );
    }

    #[test]
    fn not_links() {
        assert!(links("no links here").is_empty());
        assert!(links("xhttps://example.com").is_empty());
        assert!(links("https:// alone").is_empty());
        assert_eq!(links("https://a.io").len(), 1);
    }

    #[test]
    fn pinterest_takes_a_description_on_one_to_five_images_or_one_video() {
        let media = |n: usize| vec!["https://a.example/1.jpg".to_owned(); n];
        assert_eq!(validate("pinterest", "hi", &media(1)), Ok(()));
        assert_eq!(validate("pinterest", "", &media(1)), Ok(()));
        assert_eq!(validate("pinterest", "hi", &media(5)), Ok(()));
        assert_eq!(
            validate("pinterest", "hi", &media(6)),
            Err(Invalid::TooManyImages)
        );
        assert_eq!(
            validate("pinterest", "hi", &[]),
            Err(Invalid::MediaRequired)
        );
        assert_eq!(validate("pinterest", "", &[]), Err(Invalid::Empty));
        assert_eq!(validate("pinterest", &"a".repeat(800), &media(1)), Ok(()));
        assert_eq!(
            validate("pinterest", &"a".repeat(801), &media(1)),
            Err(Invalid::TooLong)
        );
        // No thread, first comment or cover on a pin.
        assert_eq!(
            validate_thread("pinterest", &[("two", &media(0)[..])]),
            Err((Invalid::ThreadUnsupported, None))
        );
        assert_eq!(
            validate_first_comment("pinterest", Some("hi")),
            Err(Invalid::FirstCommentUnsupported)
        );
    }

    #[test]
    fn a_pin_takes_images_or_a_video_but_not_both() {
        let f = |t| {
            Some(MediaFact {
                content_type: t,
                size: Some(1000),
                animated: false,
            })
        };
        let code = |facts: &[Option<MediaFact>]| {
            validate_media_facts("pinterest", facts).map_err(|(i, _)| i.code())
        };
        assert_eq!(code(&[f(JPEG), f(PNG), f(WEBP)]), Ok(()));
        assert_eq!(code(&[f(MP4)]), Ok(()));
        assert_eq!(code(&[f(MP4), f(JPEG)]), Err("mixed_media"));
        assert_eq!(code(&[f(MP4), f(MOV)]), Err("mixed_media"));
        assert_eq!(code(&[f(GIF)]), Err("media_type_not_supported"));
    }

    #[test]
    fn pinterest_settings_are_checked_without_a_call() {
        let c = |board, title, link| {
            Some(PinterestChoice {
                board_id: board,
                title,
                link,
            })
        };
        let codes =
            |p: Vec<Problem>| -> Vec<&'static str> { p.iter().map(|p| p.invalid.code()).collect() };
        assert!(check_pinterest("x", None).is_empty());
        assert!(check_pinterest("pinterest", None).is_empty());
        assert_eq!(
            codes(check_pinterest("x", c(None, None, None))),
            ["pinterest_not_supported"]
        );
        let ok = c(Some("123"), Some("A title"), Some("http://a.example/p?x=1"));
        assert!(check_pinterest("pinterest", ok).is_empty());
        // Blank means absent.
        assert!(check_pinterest("pinterest", c(Some(" "), Some(" "), Some(""))).is_empty());
        let long = "t".repeat(101);
        let bad = c(Some("12a"), Some(long.as_str()), Some("ftp://a.example"));
        assert_eq!(
            codes(check_pinterest("pinterest", bad)),
            [
                "invalid_pinterest_board",
                "pinterest_title_too_long",
                "invalid_pinterest_link"
            ]
        );
        assert!(check_pinterest("pinterest", c(None, Some(&"t".repeat(100)), None)).is_empty());
        assert!(web_url("https://a.example/x") && web_url("http://a.example"));
        assert!(!web_url("http://") && !web_url("javascript:alert(1)"));
        assert!(!web_url("http://a.example/a b"));
    }

    #[test]
    fn mastodon_counts_links_as_23_and_takes_four_images_or_one_video() {
        let media = |n: usize| vec!["https://a.example/1.jpg".to_owned(); n];
        assert_eq!(mastodon_length("héllo"), 5);
        let link = format!("see https://example.com/{}.", "a".repeat(80));
        assert_eq!(mastodon_length(&link), 4 + 23 + 1);
        assert_eq!(mastodon_length("hi @ann@mastodon.social!"), 3 + 4 + 1);
        assert_eq!(mastodon_length("@ann hi"), 7);
        assert_eq!(mastodon_length("mail a@b.example"), 16);
        assert_eq!(mastodon_length("http:// x"), 9);
        assert_eq!(validate("mastodon", &"a".repeat(500), &[]), Ok(()));
        assert_eq!(
            validate("mastodon", &"a".repeat(501), &[]),
            Err(Invalid::TooLong)
        );
        let long_link = format!(
            "{} https://example.com/{}",
            "a".repeat(476),
            "b".repeat(200)
        );
        assert_eq!(validate("mastodon", &long_link, &[]), Ok(()));
        assert_eq!(validate("mastodon", "", &media(1)), Ok(()));
        assert_eq!(validate("mastodon", "", &[]), Err(Invalid::Empty));
        assert_eq!(validate("mastodon", "hi", &media(4)), Ok(()));
        assert_eq!(
            validate("mastodon", "hi", &media(5)),
            Err(Invalid::TooManyImages)
        );
        assert_eq!(
            validate_thread("mastodon", &[("two", &media(0)[..])]),
            Err((Invalid::ThreadUnsupported, None))
        );
        assert_eq!(
            validate_first_comment("mastodon", Some("hi")),
            Err(Invalid::FirstCommentUnsupported)
        );
        let f = |t: &'static str, size: u64| {
            Some(MediaFact {
                content_type: t,
                size: Some(size),
                animated: false,
            })
        };
        let code = |facts: &[Option<MediaFact>]| {
            validate_media_facts("mastodon", facts).map_err(|(i, _)| i.code())
        };
        let jpg = f(JPEG, 1_000);
        assert_eq!(code(&[jpg, f(PNG, 1), f(WEBP, 1), jpg]), Ok(()));
        assert_eq!(code(&[f(MP4, 99_000_000)]), Ok(()));
        assert_eq!(code(&[f(GIF, 16_000_000)]), Ok(()));
        assert_eq!(code(&[f(MP4, 1), jpg]), Err("mixed_media"));
        assert_eq!(code(&[f(GIF, 1), jpg]), Err("mixed_media"));
        assert_eq!(code(&[f(MP4, 99_000_001)]), Err("media_too_large"));
        assert_eq!(code(&[f(GIF, 16_000_001)]), Err("media_too_large"));
        // A still image over the limit is shrunk when it publishes.
        assert_eq!(code(&[f(PNG, 30_000_000)]), Ok(()));
        assert_eq!(code(&[f(PDF, 1)]), Err("media_type_not_supported"));
        let (_, msg) = validate_media_facts("mastodon", &[f(MOV, 99_000_001)]).unwrap_err();
        assert_eq!(msg, "Media 1 is over 99 MB, Mastodon's limit for a video.");
        assert_eq!(image_limit("mastodon").map(|l| l.1), Some(16_000_000));
        assert_eq!(video_limit("mastodon"), Some(("Mastodon", 99_000_000)));
    }

    #[test]
    fn a_mention_is_read_and_removed_without_leaving_a_hole() {
        assert_eq!(mentions("see {{post:12}} and {{post:3}}"), [12, 3]);
        for not in [
            "{{post:}}",
            "{{post:a}}",
            "{{post: 1}}",
            "{post:1}",
            "{{title}}",
        ] {
            assert!(mentions(not).is_empty(), "{not}");
            assert_eq!(without_mentions(not), not);
        }
        let cases = [
            ("see {{post:1}} now", "see now"),
            ("see {{post:1}}", "see"),
            ("{{post:1}} see", "see"),
            ("see {{post:1}}.", "see."),
            ("one\n{{post:1}}\ntwo", "one\ntwo"),
            ("one\n\n{{post:1}}\n\ntwo", "one\n\ntwo"),
            ("one\n\n{{post:1}}", "one"),
            ("{{post:1}}\n\ntwo", "two"),
            ("one {{post:1}}\ntwo", "one\ntwo"),
            ("{{post:1}}", ""),
            ("  keep  my  spaces  ", "  keep  my  spaces  "),
        ];
        for (from, to) in cases {
            assert_eq!(without_mentions(from), to, "{from:?}");
        }
    }

    #[test]
    fn a_mention_takes_no_room_and_stands_for_an_empty_text() {
        let body = format!("{} {{{{post:1}}}}", "a".repeat(BLUESKY_MAX_GRAPHEMES));
        assert_eq!(validate("bluesky", &body, &[]), Ok(()));
        for platform in ["bluesky", "mastodon", "threads", "x", "linkedin"] {
            assert_eq!(validate(platform, "{{post:1}}", &[]), Ok(()), "{platform}");
        }
        assert_eq!(validate("youtube", "{{post:1}}", &[]), Err(Invalid::Empty));
        assert_eq!(
            validate("instagram", "{{post:1}}", &[]),
            Err(Invalid::MediaRequired)
        );
    }
}

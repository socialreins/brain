//! Every rate limiter of the API, one per kind of call, registered once in the container
//! (`providers::limiters`). Each is keyed by what the call is limited by (an IP, a user, a token)
//! and counts in Postgres (`services::rate_limit`).
use std::sync::Arc;

use crate::services::rate_limit::RateLimiter;

#[derive(Clone)]
pub struct Limiters {
    /// Per-IP limit on `POST /v1/waitlist`.
    pub waitlist: Arc<RateLimiter>,
    /// Per-IP limit shared by `POST /auth/link` and `POST /auth/magic`.
    pub magic_link: Arc<RateLimiter>,
    /// Per-IP limit on every passkey and Google sign-in attempt.
    pub login: Arc<RateLimiter>,
    /// Per-user burst limit on `POST /v1/team/invitations`, each of which sends an email. The
    /// daily caps live in Postgres (`rate_limit::daily_reserve`).
    pub invitation: Arc<RateLimiter>,
    /// Per-user burst limit on `POST /v1/connections/bluesky`, each of which tries a password
    /// on a Bluesky server. Per IP it shares `login_limiter`; daily caps live in Postgres.
    pub connect: Arc<RateLimiter>,
    /// Per-user limit on publish-now and take-down calls, each of which calls a platform.
    pub post: Arc<RateLimiter>,
    /// Per-user limit on moderating comments from the inbox (a spam wave takes many).
    pub moderate: Arc<RateLimiter>,
    /// One Meta `mark_seen` a minute for a conversation (`meta_inbox::mark_seen`), keyed by the
    /// account and the person: opening the same conversation again adds nothing.
    pub meta_seen: Arc<RateLimiter>,
    /// Per-user limit on what an inbox item asks Bluesky live: a thread read
    /// (`GET /inbox-items/{id}/thread`) or an action (`POST /inbox-items/{id}/actions`).
    pub live: Arc<RateLimiter>,
    /// Per-team limit on `POST /v1/uploads`.
    pub upload: Arc<RateLimiter>,
    /// Per-token limit on every request made with an API token.
    pub api_token: Arc<RateLimiter>,
    /// Per-IP limit on MCP OAuth client registration and the token endpoint.
    pub mcp_oauth: Arc<RateLimiter>,
    /// Per-IP limit on `POST /v1/contact`, each of which sends an email.
    pub contact: Arc<RateLimiter>,
    /// Per-IP limit on `GET /v1/public/pages/{code}`.
    pub page: Arc<RateLimiter>,
    /// A link in bio's redirect (`/public/bio/{handle}/go/{link}`), per IP.
    pub bio_go: Arc<RateLimiter>,
    /// Where a short link goes (`/public/short-links/{code}`), per IP; the web server's own
    /// calls (`is_web_server`) are left out.
    pub short_link: Arc<RateLimiter>,
    /// Client review links (`http/handlers/review.rs`): a visitor's reads and answers per IP, a
    /// link's own reads and answers per hour, and a person's new links per hour.
    pub review_read: Arc<RateLimiter>,
    pub review_decide: Arc<RateLimiter>,
    pub review_unlock: Arc<RateLimiter>,
    pub review_link_read: Arc<RateLimiter>,
    pub review_link_decide: Arc<RateLimiter>,
    pub review_link_unlock: Arc<RateLimiter>,
    pub review_make: Arc<RateLimiter>,
    /// Per-IP limit on `GET /v1/public/testimonials/{team}`, a team's public wall.
    pub wall: Arc<RateLimiter>,
    /// Per-IP limit on `GET /v1/public/image`, which fetches an image for a public page's visitor.
    pub image: Arc<RateLimiter>,
    /// Per user limit on `GET /v1/slugs/check`, which a form calls while someone types.
    pub slug_check: Arc<RateLimiter>,
    /// Per-IP limit on `GET /v1/public/team-slugs/{slug}`. Generous: the web app asks for
    /// every visitor of an unknown team address, from one address.
    pub slug_lookup: Arc<RateLimiter>,
    /// Per-IP limit on `POST /v1/public/newsletter/unsubscribe`. Generous: a mail provider
    /// posts its readers' one-click unsubscribes from few addresses.
    pub unsubscribe: Arc<RateLimiter>,
}

impl Limiters {
    pub fn new() -> Self {
        Self {
            waitlist: Arc::new(RateLimiter::per_minute("waitlist", 10)),
            magic_link: Arc::new(RateLimiter::per_minute("magic-link", 5)),
            login: Arc::new(RateLimiter::per_minute("login", 10)),
            invitation: Arc::new(RateLimiter::per_minute("invitation", 10)),
            connect: Arc::new(RateLimiter::per_minute("connect", 5)),
            post: Arc::new(RateLimiter::per_minute("post", 10)),
            moderate: Arc::new(RateLimiter::per_minute("moderate", 60)),
            meta_seen: Arc::new(RateLimiter::per_minute("meta-seen", 1)),
            live: Arc::new(RateLimiter::per_minute("live", 60)),
            upload: Arc::new(RateLimiter::per_minute("upload", 60)),
            api_token: Arc::new(RateLimiter::per_minute("api-token", 120)),
            mcp_oauth: Arc::new(RateLimiter::per_minute("mcp-oauth", 20)),
            contact: Arc::new(RateLimiter::new(
                "contact",
                5,
                std::time::Duration::from_secs(3600),
            )),
            page: Arc::new(RateLimiter::per_minute("page", 120)),
            bio_go: Arc::new(RateLimiter::per_minute("bio-go", 60)),
            short_link: Arc::new(RateLimiter::per_minute("short-link", 120)),
            review_read: Arc::new(RateLimiter::per_minute("review-read", 60)),
            review_decide: Arc::new(RateLimiter::per_minute("review-decide", 20)),
            review_unlock: Arc::new(RateLimiter::per_minute("review-unlock", 10)),
            review_link_read: Arc::new(RateLimiter::new(
                "review-link-read",
                600,
                std::time::Duration::from_secs(3600),
            )),
            review_link_decide: Arc::new(RateLimiter::new(
                "review-link-decide",
                60,
                std::time::Duration::from_secs(3600),
            )),
            review_link_unlock: Arc::new(RateLimiter::new(
                "review-link-unlock",
                30,
                std::time::Duration::from_secs(3600),
            )),
            review_make: Arc::new(RateLimiter::new(
                "review-make",
                30,
                std::time::Duration::from_secs(3600),
            )),
            wall: Arc::new(RateLimiter::per_minute("wall", 120)),
            image: Arc::new(RateLimiter::per_minute("image", 600)),
            slug_check: Arc::new(RateLimiter::per_minute("slug-check", 120)),
            slug_lookup: Arc::new(RateLimiter::per_minute("slug-lookup", 600)),
            unsubscribe: Arc::new(RateLimiter::per_minute("unsubscribe", 120)),
        }
    }
}

impl Default for Limiters {
    fn default() -> Self {
        Self::new()
    }
}

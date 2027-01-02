//! Brain's router: every route is answered by Laravel (through its own database layer), and a path or
//! method without a route gets a bare 404 or 405. Needs the test database (`DATABASE_URL`) and
//! `ENCRYPTION_KEY`, as brain's own tests do.
use std::time::Duration;

use app::bootstrap;
use app::{config::Config, connect_when_ready, http::openapi, state::AppState};
use axum_test::TestServer;

async fn server() -> TestServer {
    let config = Config::from_env().expect("test config");
    let db = connect_when_ready(&config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    let state = AppState::new(db, &config);
    let laravel = bootstrap::configure(state.clone(), &config)
        .with_env(
            "DB_URL",
            std::env::var("DATABASE_URL").expect("DATABASE_URL"),
        )
        .create();
    laravel.boot().await.expect("laravel boots");
    TestServer::new(bootstrap::compose(laravel.into_router()))
}

#[tokio::test]
async fn paths_are_answered_by_laravel_and_the_rest_are_not_found() {
    let s = server().await;
    let health = s.get("/health").await;
    health.assert_status_ok();
    health.assert_json(&serde_json::json!({"status": "ok"}));
    let version = s.get("/version").await;
    version.assert_status_ok();
    let body = version.json::<serde_json::Value>();
    assert!(body["commit"].is_string());
    // The release this build belongs to: `dev` unless it was built as a release image.
    assert_eq!(body["version"], "dev");
    // Brain's own 401, and a 404 for a path that is no route.
    assert_eq!(s.get("/v1/me").await.status_code(), 401);
    assert_eq!(s.get("/nope").await.status_code(), 404);
    s.get("/robots.txt").await.assert_status_ok();
}

/// Laravel puts an `x-request-id` on every answer it gives; the bare 404 and 405 of a path without a
/// route carry none. So the header says a route is Laravel's.
#[tokio::test]
async fn the_moved_routes_are_answered_by_laravel() {
    let s = server().await;
    for (path, status) in [
        ("/health", 200),
        ("/version", 200),
        ("/robots.txt", 200),
        ("/favicon.ico", 200),
        ("/icon.svg", 200),
        ("/openapi.json", 200),
        ("/v1/waitlist/count", 200),
        // The old extractor runs from Laravel: no session is brain's own 401.
        ("/auth/me", 401),
        ("/v1/me", 401),
        ("/v1/teams", 401),
        ("/v1/team", 401),
        ("/v1/team/members", 401),
        ("/v1/team/invitations", 401),
        ("/v1/team/billing", 401),
        ("/v1/team/credits", 401),
        ("/v1/api-tokens", 401),
    ] {
        let res = s.get(path).await;
        assert_eq!(res.status_code(), status, "{path}");
        assert!(
            res.headers().get("x-request-id").is_some(),
            "{path} was not answered by a route"
        );
    }
    // A route is per method: PUT /auth/me is not one, and the answer is a bare 405.
    let put = s.put("/auth/me").await;
    assert_eq!(put.status_code(), 405);
    assert!(put.headers().get("x-request-id").is_none());
}

/// brain answers whatever name it is reached by: Railway's health check (`healthcheck.railway.app`),
/// the web app over the private network, a self-hoster's own address or a bare IP. Laravel's own
/// host check (a 400 in production) must not apply to the paths it answers.
#[tokio::test]
async fn laravel_paths_answer_to_any_host_in_production() {
    let config = Config::from_env().expect("test config");
    let db = connect_when_ready(&config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    let state = AppState::new(db, &config);
    let laravel = bootstrap::configure(state.clone(), &config)
        .with_env("APP_URL", "https://brain.socialreins.com")
        .with_env("APP_ENV", "production")
        .create();
    laravel.boot().await.expect("laravel boots");
    let s = TestServer::new(bootstrap::compose(laravel.into_router()));
    for host in [
        "brain.socialreins.com",
        "healthcheck.railway.app",
        "brain.railway.internal:8080",
        "127.0.0.1:8080",
        "brain.example.org",
    ] {
        for path in ["/health", "/version", "/robots.txt"] {
            let res = s.get(path).add_header("host", host).await;
            assert_eq!(res.status_code(), 200, "{path} for Host {host}");
        }
    }
}

/// Routes taken from the area lists in `routes`, the way they are called here:
/// parameters filled with a word. Written before the tables were, so each slice starts red.
const TABLE_ROUTES: &[(&str, &str)] = &[
    ("GET", "/health"),
    ("GET", "/v1/modules"),
    ("GET", "/version"),
    ("GET", "/robots.txt"),
    ("GET", "/favicon.ico"),
    ("GET", "/icon.svg"),
    ("GET", "/openapi.json"),
    ("GET", "/v1/waitlist/count"),
    ("GET", "/auth/me"),
    ("GET", "/v1/me"),
    ("GET", "/v1/teams"),
    ("GET", "/v1/team"),
    ("GET", "/v1/team/members"),
    ("GET", "/v1/team/invitations"),
    ("GET", "/v1/team/billing"),
    ("GET", "/v1/team/credits"),
    ("GET", "/v1/api-tokens"),
    ("GET", "/v1/public/bio/x"),
    (
        "GET",
        "/v1/public/bio/x/go/00000000-0000-0000-0000-000000000000",
    ),
    ("GET", "/v1/public/pages/x"),
    ("GET", "/v1/public/review/x"),
    ("GET", "/v1/public/short-links/x"),
    ("GET", "/v1/public/team-slugs/x"),
    ("GET", "/v1/slugs/check"),
    ("GET", "/v1/public/testimonials/x"),
    ("GET", "/v1/public/image"),
    ("GET", "/v1/invitations/x"),
    ("GET", "/v1/idempotency/x"),
    ("GET", "/v1/team/ai-key"),
    ("GET", "/v1/team/media-drive"),
    ("GET", "/v1/team/media-drive/picker"),
    ("GET", "/v1/team/ai"),
    ("GET", "/v1/team/ai/reply-setup"),
    ("GET", "/v1/social-sets/x/reply-setup"),
    ("GET", "/v1/team/ai/reply-setup/preview"),
    ("GET", "/v1/team/ai/learning"),
    ("GET", "/v1/social-sets/x/learning"),
    ("GET", "/v1/team/chat-channels"),
    ("GET", "/v1/team/webhook"),
    ("GET", "/v1/analytics"),
    ("GET", "/v1/analytics/best-times"),
    ("GET", "/v1/views"),
    ("GET", "/v1/labels"),
    ("GET", "/v1/social-sets"),
    ("GET", "/v1/connections"),
    ("GET", "/v1/connections/providers"),
    ("GET", "/v1/social-sets/x/queue"),
    ("GET", "/v1/bio"),
    ("GET", "/v1/tasks/counts"),
    ("GET", "/v1/tasks"),
    ("GET", "/v1/media-library"),
    ("GET", "/v1/snippets"),
    ("GET", "/v1/lists"),
    ("GET", "/v1/lists/x"),
    ("GET", "/v1/feeds"),
    ("GET", "/v1/feeds/x"),
    ("GET", "/v1/automations"),
    ("GET", "/v1/automations/x"),
    ("GET", "/v1/automations/x/runs"),
    ("GET", "/v1/automations/x/misses"),
    ("GET", "/v1/inbox-items/x/automations"),
    ("GET", "/v1/automations/linkedin"),
    ("GET", "/v1/broadcasts"),
    ("GET", "/v1/broadcasts/x"),
    ("GET", "/v1/broadcasts/x/recipients"),
    ("GET", "/v1/contacts"),
    ("GET", "/v1/contacts/x"),
    ("GET", "/v1/contact-tags"),
    ("GET", "/v1/inboxes"),
    ("GET", "/v1/inboxes/x/items"),
    ("GET", "/v1/inboxes/x/count"),
    ("GET", "/v1/comments/counts"),
    ("GET", "/v1/inbox-items/x"),
    ("GET", "/v1/inbox-items/x/conversation"),
    ("GET", "/v1/inbox-items/x/replies"),
    ("GET", "/v1/inbox-items/x/thread"),
    ("GET", "/v1/reply-jobs/x"),
    ("GET", "/v1/inbox-items/x/actions"),
    ("GET", "/v1/newsletters"),
    ("GET", "/v1/newsletters/x"),
    ("GET", "/v1/mailings/x"),
    ("GET", "/v1/subscribers"),
    ("GET", "/v1/connections/x/x-inbox"),
    ("GET", "/v1/connections/x/youtube-inbox"),
    ("GET", "/v1/admin/overview"),
    ("GET", "/v1/admin/users"),
    ("GET", "/v1/admin/teams"),
    ("GET", "/v1/admin/failed-posts"),
    ("GET", "/v1/admin/waitlist-invites"),
    ("GET", "/v1/admin/page-reports"),
    ("GET", "/v1/admin/settings/signup"),
    ("GET", "/v1/admin/setup"),
    ("GET", "/v1/admin/short-links/x"),
    ("GET", "/v1/admin/settings/apps"),
    ("GET", "/v1/admin/admins"),
    ("GET", "/v1/admin/server-settings"),
    ("GET", "/v1/connections/meta/pick"),
    ("GET", "/v1/posts/x/page"),
    ("GET", "/v1/connections/x/pinterest/boards"),
    ("GET", "/v1/posts"),
    ("GET", "/v1/posts/x"),
    ("GET", "/v1/post-groups/x"),
    ("GET", "/v1/posts/x/events"),
    ("GET", "/v1/review-links"),
    ("GET", "/v1/review-links/x"),
    ("GET", "/v1/posts/x/short-links"),
    ("GET", "/v1/testimonials"),
    ("GET", "/v1/connections/x/tiktok"),
    ("GET", "/v1/admin/waitlist"),
    ("POST", "/v1/account/export"),
    ("DELETE", "/v1/account"),
    ("POST", "/v1/api-tokens"),
    ("DELETE", "/v1/api-tokens/x"),
    ("POST", "/v1/team/chat-channels"),
    ("PATCH", "/v1/team/chat-channels/x"),
    ("DELETE", "/v1/team/chat-channels/x"),
    ("POST", "/v1/team/chat-channels/x/test"),
    ("POST", "/v1/contact"),
    ("POST", "/v1/team/billing/checkout"),
    ("POST", "/v1/team/billing/credits"),
    ("POST", "/v1/team/billing/portal"),
    ("PATCH", "/v1/team/slug"),
    ("POST", "/v1/teams"),
    ("PUT", "/v1/current-team"),
    ("POST", "/v1/team/utm-preview"),
    ("PATCH", "/v1/team"),
    ("DELETE", "/v1/team"),
    ("PATCH", "/v1/team/members/x"),
    ("DELETE", "/v1/team/members/x"),
    ("POST", "/v1/team/invitations"),
    ("DELETE", "/v1/team/invitations/x"),
    ("POST", "/v1/invitations/x"),
    ("POST", "/v1/waitlist"),
    ("POST", "/v1/waitlist/verify"),
    ("POST", "/v1/waitlist/name"),
    ("PUT", "/v1/team/webhook"),
    ("DELETE", "/v1/team/webhook"),
    ("POST", "/v1/team/webhook/test"),
    ("POST", "/v1/ai/compose"),
    ("PUT", "/v1/team/ai-key"),
    ("DELETE", "/v1/team/ai-key"),
    ("POST", "/v1/team/ai-key/test"),
    ("PUT", "/v1/team/media-drive"),
    ("DELETE", "/v1/team/media-drive/connection"),
    ("POST", "/v1/team/media-drive/files"),
    ("PUT", "/v1/team/ai"),
    ("POST", "/v1/inbox-items/x/suggestions"),
    ("POST", "/v1/team/ai/voice"),
    ("PUT", "/v1/bio"),
    ("DELETE", "/v1/bio"),
    ("POST", "/v1/connections/bluesky"),
    ("PUT", "/v1/connections/x/sets"),
    ("PUT", "/v1/connections/x/default"),
    ("PUT", "/v1/connections/x/plan"),
    ("DELETE", "/v1/connections/x"),
    ("POST", "/v1/feeds"),
    ("PUT", "/v1/feeds/x"),
    ("DELETE", "/v1/feeds/x"),
    ("POST", "/v1/feeds/x/check"),
    ("POST", "/v1/labels"),
    ("PUT", "/v1/labels/x"),
    ("DELETE", "/v1/labels/x"),
    ("PUT", "/v1/posts/x/labels"),
    ("POST", "/v1/media-library"),
    ("PATCH", "/v1/media-library/x"),
    ("DELETE", "/v1/media-library/x"),
    ("POST", "/v1/snippets"),
    ("PUT", "/v1/snippets/x"),
    ("DELETE", "/v1/snippets/x"),
    ("POST", "/v1/lists"),
    ("PATCH", "/v1/lists/x"),
    ("POST", "/v1/lists/x/playlists/x/retry"),
    ("DELETE", "/v1/lists/x"),
    ("POST", "/v1/lists/x/posts"),
    ("DELETE", "/v1/lists/x/posts/x"),
    ("PUT", "/v1/lists/x/order"),
    ("POST", "/v1/connections/meta/pick"),
    ("DELETE", "/v1/connections/meta/pick"),
    ("PUT", "/v1/posts/x/page"),
    ("POST", "/v1/public/pages/x/report"),
    ("POST", "/v1/public/bio/x/report"),
    ("PUT", "/v1/connections/x/pinterest"),
    ("PUT", "/v1/social-sets/x/queue"),
    ("PATCH", "/v1/team/ai/learning/lines/x"),
    ("DELETE", "/v1/team/ai/learning/lines/x"),
    ("POST", "/v1/team/ai/learning/lines/x/rule"),
    ("PUT", "/v1/team/ai/learning/schedule"),
    ("POST", "/v1/team/ai/learning/run"),
    ("PUT", "/v1/team/ai/reply-setup"),
    ("PUT", "/v1/social-sets/x/reply-setup"),
    ("DELETE", "/v1/social-sets/x/reply-setup"),
    ("POST", "/v1/review-links"),
    ("DELETE", "/v1/review-links/x"),
    ("POST", "/v1/public/review/x/unlock"),
    ("POST", "/v1/public/review/x/posts/x/decision"),
    ("POST", "/v1/public/review/x/posts/x/messages"),
    ("POST", "/v1/review-links/x/posts/x/messages"),
    ("POST", "/v1/social-sets"),
    ("PATCH", "/v1/social-sets/x"),
    ("DELETE", "/v1/social-sets/x"),
    ("POST", "/v1/social-sets/x/restore"),
    ("POST", "/v1/connections/telegram"),
    ("PUT", "/v1/connections/x/telegram-inbox"),
    ("POST", "/v1/testimonials"),
    ("PATCH", "/v1/testimonials/x"),
    ("DELETE", "/v1/testimonials/x"),
    ("POST", "/v1/public/testimonials/x/report"),
    ("POST", "/v1/views"),
    ("PUT", "/v1/views/x"),
    ("DELETE", "/v1/views/x"),
    ("POST", "/v1/automations"),
    ("PUT", "/v1/automations/x"),
    ("POST", "/v1/automations/x/enable"),
    ("POST", "/v1/automations/x/disable"),
    ("DELETE", "/v1/automations/x"),
    ("POST", "/v1/automations/x/runs/x/retry"),
    ("POST", "/v1/automations/test"),
    ("POST", "/v1/automations/estimate"),
    ("POST", "/v1/broadcasts"),
    ("PUT", "/v1/broadcasts/x"),
    ("DELETE", "/v1/broadcasts/x"),
    ("POST", "/v1/broadcasts/x/preview"),
    ("POST", "/v1/broadcasts/x/send"),
    ("POST", "/v1/broadcasts/x/cancel"),
    ("POST", "/v1/broadcasts/x/resume"),
    ("PATCH", "/v1/contacts/x"),
    ("DELETE", "/v1/contacts/x"),
    ("POST", "/v1/contacts/import"),
    ("POST", "/v1/inboxes"),
    ("PUT", "/v1/inboxes/x"),
    ("DELETE", "/v1/inboxes/x"),
    ("PATCH", "/v1/inbox-items/x"),
    ("PATCH", "/v1/inbox-items/bulk"),
    ("POST", "/v1/inbox-items/x/reply"),
    ("POST", "/v1/inbox-items/x/reply-jobs"),
    ("POST", "/v1/inbox-items/x/check"),
    ("POST", "/v1/inbox/refresh"),
    ("POST", "/v1/inbox-items/x/gone"),
    ("POST", "/v1/inbox-items/x/moderate"),
    ("POST", "/v1/inbox-items/x/reaction"),
    ("POST", "/v1/inbox-items/bulk-moderate"),
    ("POST", "/v1/inbox-items/x/actions"),
    ("POST", "/v1/newsletters"),
    ("PUT", "/v1/newsletters/x"),
    ("PUT", "/v1/mailings/x"),
    ("DELETE", "/v1/newsletters/x"),
    ("DELETE", "/v1/mailings/x"),
    ("POST", "/v1/newsletters/x/test"),
    ("POST", "/v1/mailings/x/test"),
    ("POST", "/v1/newsletters/x/send"),
    ("POST", "/v1/mailings/x/send"),
    ("POST", "/v1/newsletters/x/cancel"),
    ("POST", "/v1/mailings/x/cancel"),
    ("POST", "/v1/newsletters/x/resume"),
    ("POST", "/v1/mailings/x/resume"),
    ("POST", "/v1/posts"),
    ("POST", "/v1/post-groups"),
    ("PUT", "/v1/posts/x"),
    ("POST", "/v1/posts/x/publish"),
    ("PUT", "/v1/posts/x/repeat"),
    ("DELETE", "/v1/posts/x/repeat"),
    ("DELETE", "/v1/posts/x"),
    ("POST", "/v1/post-groups/x/takedown"),
    ("POST", "/v1/posts/x/retry"),
    ("POST", "/v1/posts/x/cover/retry"),
    ("POST", "/v1/post-groups/x/retry"),
    ("POST", "/v1/posts/x/approve"),
    ("POST", "/v1/posts/x/reject"),
    ("POST", "/v1/post-groups/x/approve"),
    ("POST", "/v1/post-groups/x/reject"),
    ("POST", "/v1/posts/x/metrics/refresh"),
    ("POST", "/v1/public/pages/x/subscribe"),
    ("POST", "/v1/public/newsletter/verify"),
    ("POST", "/v1/public/newsletter/unsubscribe"),
    ("DELETE", "/v1/subscribers/x"),
    ("POST", "/v1/tasks"),
    ("PATCH", "/v1/tasks/x"),
    ("DELETE", "/v1/tasks/x"),
    ("PUT", "/v1/connections/x/x-inbox"),
    ("POST", "/v1/connections/x/x-inbox/resume"),
    ("POST", "/v1/inbox-items/x/x-action"),
    ("PUT", "/v1/connections/x/youtube-inbox"),
    ("POST", "/v1/connections/x/youtube-inbox/resume"),
    ("POST", "/v1/admin/waitlist/x/approve"),
    ("POST", "/v1/admin/waitlist/x/resend-invite"),
    ("POST", "/v1/admin/waitlist-invites"),
    ("DELETE", "/v1/admin/waitlist/x"),
    ("PUT", "/v1/admin/pages/x/takedown"),
    ("PUT", "/v1/admin/short-links/x"),
    ("PUT", "/v1/admin/walls/x/takedown"),
    ("PUT", "/v1/admin/bio/x/takedown"),
    ("PUT", "/v1/admin/teams/x/short-links"),
    ("PUT", "/v1/admin/teams/x/plan"),
    ("DELETE", "/v1/admin/teams/x/plan"),
    ("POST", "/v1/admin/teams/x/credits"),
    ("PUT", "/v1/admin/settings/signup"),
    ("PUT", "/v1/admin/setup"),
    ("PUT", "/v1/admin/config-warnings/x"),
    ("PUT", "/v1/admin/settings/apps/x"),
    ("PUT", "/v1/admin/settings/apps/x/flag"),
    ("DELETE", "/v1/admin/settings/apps/x"),
    ("POST", "/v1/admin/admins"),
    ("DELETE", "/v1/admin/admins/x"),
    ("PUT", "/v1/admin/server-settings"),
    ("DELETE", "/v1/admin/server-settings/x"),
    ("POST", "/v1/admin/server-settings/email/test"),
    ("POST", "/v1/admin/diagnostics"),
    ("POST", "/v1/admin/server-settings/storage/test"),
    ("POST", "/v1/admin/server-settings/monitoring/test"),
    ("PUT", "/v1/admin/teams/x/storage-budget"),
    ("POST", "/v1/uploads"),
    ("POST", "/v1/uploads/parts"),
    (
        "PUT",
        "/v1/uploads/00000000-0000-0000-0000-000000000000/parts/x",
    ),
    (
        "POST",
        "/v1/uploads/00000000-0000-0000-0000-000000000000/finish",
    ),
    ("DELETE", "/v1/uploads/00000000-0000-0000-0000-000000000000"),
    ("PATCH", "/auth/me"),
    ("POST", "/auth/terms"),
    ("POST", "/auth/link"),
    ("POST", "/auth/link/me"),
    ("POST", "/auth/magic"),
    ("GET", "/auth/magic/x"),
    ("POST", "/auth/logout"),
    ("POST", "/auth/review-login"),
    ("GET", "/auth/providers"),
    ("GET", "/auth/google/start"),
    ("GET", "/auth/google/callback"),
    ("GET", "/review-login/x"),
    ("GET", "/auth/passkeys"),
    ("DELETE", "/auth/passkeys/x"),
    ("POST", "/auth/passkeys/register/start"),
    ("POST", "/auth/passkeys/register/finish"),
    ("POST", "/auth/passkeys/login/start"),
    ("POST", "/auth/passkeys/login/finish"),
    ("GET", "/connections/threads/redirect"),
    ("GET", "/connect/threads/callback"),
    ("GET", "/connections/linkedin/redirect"),
    ("GET", "/connect/linkedin/callback"),
    ("GET", "/connections/linkedin-pages/redirect"),
    ("GET", "/connect/linkedin-pages/callback"),
    ("GET", "/connections/youtube/redirect"),
    ("GET", "/connect/youtube/callback"),
    ("GET", "/connections/drive/redirect"),
    ("GET", "/connect/drive/callback"),
    ("GET", "/connections/pinterest/redirect"),
    ("GET", "/connect/pinterest/callback"),
    ("GET", "/connections/mastodon/redirect"),
    ("GET", "/connect/mastodon/callback/x"),
    ("GET", "/connections/tiktok/redirect"),
    ("GET", "/connect/tiktok/callback"),
    ("GET", "/connections/x/redirect"),
    ("GET", "/connect/x/callback"),
    ("GET", "/connections/meta/redirect"),
    ("GET", "/connect/meta/callback"),
    ("GET", "/webhooks/meta"),
    ("POST", "/webhooks/meta"),
    ("GET", "/webhooks/threads"),
    ("POST", "/webhooks/threads"),
    ("POST", "/webhooks/telegram/x"),
    ("POST", "/webhooks/stripe"),
    ("POST", "/webhooks/self-check"),
    ("GET", "/media/src/x"),
    ("GET", "/media/x"),
    ("GET", "/pictures/x"),
    ("GET", "/.well-known/oauth-protected-resource"),
    ("GET", "/.well-known/oauth-protected-resource/mcp"),
    ("GET", "/.well-known/oauth-authorization-server"),
    ("GET", "/.well-known/openai-apps-challenge"),
    ("POST", "/oauth/register"),
    ("POST", "/oauth/token"),
    ("GET", "/oauth/clients/x"),
    ("POST", "/oauth/authorize"),
    ("GET", "/mcp"),
    ("POST", "/mcp"),
    ("PUT", "/mcp"),
    ("PATCH", "/mcp"),
    ("DELETE", "/mcp"),
];

#[tokio::test]
async fn the_table_routes_are_answered_by_laravel() {
    let s = server().await;
    for (method, path) in TABLE_ROUTES {
        let res = s
            .method(method.parse().expect("method"), path)
            .add_header("origin", "http://localhost:3000")
            .await;
        assert!(
            res.headers().get("x-request-id").is_some(),
            "{method} {path} was not answered by a route ({})",
            res.status_code()
        );
    }
}

/// The list above is the table, no more and no less: a route cannot move without a line here.
#[tokio::test]
async fn the_table_is_what_this_file_expects() {
    let filled = |path: &str| {
        path.split('/')
            .map(|part| if part.starts_with('{') { "x" } else { part })
            .collect::<Vec<_>>()
            .join("/")
    };
    let mut in_table: Vec<String> = app::routes::all()
        .into_iter()
        .map(|(method, path)| format!("{method} {}", filled(path)))
        .collect();
    let mut expected: Vec<String> = TABLE_ROUTES
        .iter()
        .map(|(m, p)| {
            format!(
                "{m} {}",
                p.replace("/00000000-0000-0000-0000-000000000000", "/x")
            )
        })
        .collect();
    in_table.sort();
    expected.sort();
    assert_eq!(in_table, expected);
}

/// Every operation the OpenAPI document lists has a route: a documented route that
/// is not in the route lists (`routes`) has no route.
#[tokio::test]
async fn every_documented_route_is_answered_by_laravel() {
    use utoipa::openapi::path::PathItem;

    let s = server().await;
    let doc = openapi::openapi();
    let mut checked = 0;
    for (path, item) in &doc.paths.paths {
        let base = match &item.servers {
            Some(servers) if servers.iter().any(|s| s.url == "/") => "",
            _ => "/v1",
        };
        let url = format!("{base}{path}")
            .split('/')
            .map(|part| if part.starts_with('{') { "x" } else { part })
            .collect::<Vec<_>>()
            .join("/");
        let PathItem {
            get,
            put,
            post,
            delete,
            patch,
            ..
        } = item;
        for (method, there) in [
            ("GET", get),
            ("PUT", put),
            ("POST", post),
            ("DELETE", delete),
            ("PATCH", patch),
        ] {
            if there.is_none() {
                continue;
            }
            checked += 1;
            let res = s
                .method(method.parse().expect("method"), &url)
                .add_header("origin", "http://localhost:3000")
                .await;
            assert!(
                res.headers().get("x-request-id").is_some(),
                "{method} {url} is documented but has no route"
            );
        }
    }
    assert!(checked > 250, "only {checked} documented operations");
}

/// The rate limit of a public route is per client address, taken from `X-Forwarded-For` behind a proxy
/// (`TRUST_PROXY`). Laravel removes that header from a request whose socket address it does not know, so
/// the front must give it back: 130 callers with an address each must not share one limit of 120 a minute.
#[tokio::test]
async fn every_forwarded_address_has_its_own_limit_on_a_moved_route() {
    let mut config = Config::from_env().expect("test config");
    config.trust_proxy = true;
    let db = connect_when_ready(&config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    let state = AppState::new(db, &config);
    let s = TestServer::new(
        bootstrap::front(state, &config)
            .await
            .expect("front router"),
    );
    let b = uuid::Uuid::now_v7().into_bytes();
    for i in 0..130u8 {
        let ip = format!("10.{}.{}.{}", b[13], b[14].wrapping_add(i), b[15]);
        let res = s
            .get("/v1/public/short-links/abcdef0")
            .add_header("x-forwarded-for", ip)
            .await;
        assert_eq!(res.status_code(), 404, "caller {i}");
    }
}

/// What an unknown path and a wrong method answer, recorded from the old router before it was removed:
/// a bare `404`, and a bare `405` that names the methods the path does take in `Allow`. (The old router
/// answered `403` to a wrong method on an admin path, because its admin check ran before the method was
/// matched, and listed methods of a neighbouring path in `Allow` for `/auth/me` and `/auth/terms`; both
/// were accidents of how its routes were merged, and the exact answer here replaces them.)
#[tokio::test]
async fn unknown_paths_and_wrong_methods_answer_bare_404_and_405() {
    use std::collections::{BTreeMap, BTreeSet};

    let s = server().await;
    for path in [
        "/nope",
        "/v1/nope",
        "/auth/nope/x",
        "/auth/me/",
        "/v1/team/nope",
    ] {
        let res = s.get(path).await;
        assert_eq!(res.status_code(), 404, "GET {path}");
        assert_eq!(res.text(), "", "GET {path} has no body");
        assert!(res.headers().get("allow").is_none(), "GET {path}");
        assert_eq!(s.post(path).await.status_code(), 404, "POST {path}");
    }

    let mut takes: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (method, path) in app::moved_routes() {
        let url = path
            .split('/')
            .map(|part| if part.starts_with('{') { "x" } else { part })
            .collect::<Vec<_>>()
            .join("/");
        let methods = takes.entry(url).or_default();
        if method == "GET" {
            methods.insert("HEAD".into());
        }
        methods.insert(method);
    }
    assert!(takes.len() > 200, "{} paths", takes.len());
    let mut checked = 0;
    for (url, methods) in &takes {
        // `/mcp` takes every method and says nothing else; a path with all five has no wrong one.
        let Some(wrong) = ["PUT", "PATCH", "DELETE", "POST", "GET"]
            .into_iter()
            .find(|m| !methods.contains(*m))
        else {
            continue;
        };
        let res = s.method(wrong.parse().expect("method"), url).await;
        assert_eq!(res.status_code(), 405, "{wrong} {url}");
        assert_eq!(res.text(), "", "{wrong} {url} has no body");
        let allow: BTreeSet<String> = res
            .header("allow")
            .to_str()
            .expect("allow is text")
            .split(',')
            .map(|m| m.trim().to_owned())
            .collect();
        assert_eq!(&allow, methods, "{wrong} {url}");
        checked += 1;
    }
    assert!(checked > 200, "only {checked} wrong methods checked");
}

/// Work that is not a request (a scheduler round, a test that calls a service) runs in the
/// application's scope through `AppState::within`, so the Laravel models work in it.
#[tokio::test]
async fn work_outside_a_request_runs_in_the_application_scope() {
    use laravel::context::Context;

    let config = Config::from_env().expect("test config");
    let db = connect_when_ready(&config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    let state = AppState::new(db, &config);
    // Before the application is built there is no scope, and the work runs as it is.
    assert!(state.within(async { Context::current().is_none() }).await);
    let _router = bootstrap::front(state.clone(), &config)
        .await
        .expect("front builds");
    assert!(Context::current().is_none());
    let (inside, rows) = state
        .within(async {
            (
                Context::current().is_some(),
                app::models::MediaLibraryItem::query().count().await,
            )
        })
        .await;
    assert!(inside, "no context inside `within`");
    assert!(rows.is_ok(), "a model query failed in the scope");
    // Inside a scope `within` keeps the caller's context.
    let nested = state
        .within(async { state.within(async { Context::current().is_some() }).await })
        .await;
    assert!(nested);
}

/// The application keeps a copy of the state with no way back to itself, so dropping the state
/// and the router closes the application and its pools (no cycle, no connection left open).
#[tokio::test]
async fn dropping_the_state_and_the_router_frees_the_application() {
    let config = Config::from_env().expect("test config");
    let db = connect_when_ready(&config, Duration::from_secs(30), Duration::from_secs(1))
        .await
        .expect("database");
    let state = AppState::new(db, &config);
    let weak = std::sync::Arc::downgrade(&state.cipher);
    let router = bootstrap::front(state.clone(), &config)
        .await
        .expect("front builds");
    assert!(
        state.laravel.get().is_some(),
        "front hands the application to the state"
    );
    assert!(state.detached().laravel.get().is_none());
    drop((router, state, config));
    assert!(
        weak.upgrade().is_none(),
        "the application outlived its state"
    );
}

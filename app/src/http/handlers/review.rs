//! Client review links: a team member picks some drafts or scheduled
//! posts and shares a link with a client who has no account. The client opens the page, sees the
//! posts as they will go out, and answers each with "approved" or "changes" and a comment.
//!
//! The link is a 256 bit random token kept only as its SHA-256 (`review_links.token_hash`). Its
//! posts are named when it is made (`review_items`) and never change. Everything a visitor can do
//! is one `INSERT` of an answer into `review_decisions` or of a comment into `review_messages`:
//! nothing here writes to `posts`, so a link
//! cannot publish, edit, approve for the team or move a post. An answer carries a fingerprint of
//! the post as the client saw it (`FINGERPRINT`); once the post is edited the fingerprint no longer
//! matches and the answer stops counting (the page asks again, the team's `client_review` is gone).
//! A client's answer is advice, not the team's approval (`posts.approval` is untouched): a member
//! can make a link, so letting it approve would let a member release a post their team holds back
//! for an owner or admin.
use std::collections::HashMap;

use crate::database::{
    ConnectionTrait, DbBackend, DbErr, QueryResult, Statement, TransactionTrait,
};
use argon2::{
    password_hash::{phc::PasswordHash, PasswordHasher, PasswordVerifier},
    Argon2,
};
use axum::{
    extract::Path,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Duration, FixedOffset, Utc};
use socialreins_core::token;
use uuid::Uuid;

use crate::http::extract::State;
use crate::http::handlers::api_tokens::{refuses_set_token, Actor};
use crate::http::handlers::auth::{internal, Body};
use crate::http::handlers::idempotency::IDEMPOTENCY;
use crate::http::handlers::library::lock;
use crate::http::handlers::waitlist::error;
use crate::http::requests::review::{DecisionInput, MessageInput, NewLinkInput, UnlockInput};
use crate::http::requests::Invalid;
use crate::http::resources::review::{
    ClientReview, Decided, NewReviewLink, PublicReview, PublicReviewPost, ReviewLink,
    ReviewLinkDetail, ReviewMessage, ReviewPost, Unlocked,
};
use crate::http::resources::waitlist::Error;
use crate::services::rate_limit::ClientIp;
use crate::state::AppState;

/// Most posts one link names.
/// Links a team keeps open (not revoked, not expired) at once.
const MAX_OPEN_LINKS: i64 = 50;
/// Answers one post keeps from one link; a client who keeps changing their mind stops here.
const MAX_ANSWERS_PER_POST: i64 = 20;
/// Comments each side, the client and the team, writes on one post of one link.
const MAX_MESSAGES_PER_SIDE: i64 = 100;
/// The answers of `POST /public/review/{token}/posts/{item}/decision` are small; this covers 1000
/// characters of any script in a JSON body.
pub(crate) const MAX_BODY_BYTES: usize = 8 * 1024;
/// Header carrying a password-protected link's short-lived unlock token.
pub const UNLOCK_HEADER: &str = "x-review-unlock";
/// How long one unlock lasts after the right password.
const UNLOCK_HOURS: i64 = 12;

/// What a client sees of a post, hashed: the same expression on every query, so "the post as the
/// client saw it" means one thing. It leaves out the approval, the status and every label, which
/// change without the post's words, media or time changing. `p` is the posts row.
/// `p.instagram` is added only when set, and `p.short_links` only when on (it changes the links
/// the post goes out with), so posts without them keep the fingerprint they had.
const FINGERPRINT: &str = "md5((jsonb_build_array(p.platform, p.body, p.media, p.media_alt, \
    p.thread, p.first_comment, p.cover, extract(epoch from p.scheduled_at), p.tiktok, p.youtube, \
    p.pinterest, p.account_ids, p.utm) || CASE WHEN p.instagram IS NULL THEN '[]'::jsonb \
    ELSE jsonb_build_array(p.instagram) END || CASE WHEN p.short_links IS TRUE \
    THEN '[\"short_links\"]'::jsonb ELSE '[]'::jsonb END)::text)";

/// The statement publish now runs with its claim of post `$1`: the time becomes now without the
/// post being edited, so the answers that matched it go on matching.
pub(crate) fn keep_answers() -> String {
    let after = FINGERPRINT.replace("p.scheduled_at", "now()");
    format!(
        "UPDATE review_decisions d SET seen = {after} FROM posts p \
         WHERE p.id = $1 AND d.post_id = p.id AND d.seen = {FINGERPRINT}"
    )
}

/// The post is still up for review: not published, failed, queued or deleted, and its set is live.
const OPEN: &str = "(p.status IN ('draft', 'scheduled') AND p.social_set_id IN \
    (SELECT id FROM social_sets WHERE deleted_at IS NULL))";

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn stmt(sql: &str, values: Vec<crate::database::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// A refusal for a visitor: never cached, never leaks a referrer.
fn private(mut res: Response) -> Response {
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    res
}

fn link_of(r: &QueryResult) -> Result<ReviewLink, DbErr> {
    let revoked_at: Option<DateTime<FixedOffset>> = r.try_get("", "revoked_at")?;
    let expires_at: DateTime<FixedOffset> = r.try_get("", "expires_at")?;
    let status = if revoked_at.is_some() {
        "revoked"
    } else if expires_at <= Utc::now() {
        "expired"
    } else {
        "open"
    };
    Ok(ReviewLink {
        id: r.try_get("", "id")?,
        name: r.try_get("", "name")?,
        created_by: r.try_get("", "created_by")?,
        created_at: r.try_get("", "created_at")?,
        expires_at,
        revoked_at,
        status: status.to_owned(),
        posts: r.try_get("", "posts")?,
        approved: r.try_get("", "approved")?,
        changes: r.try_get("", "changes")?,
        password_protected: r.try_get("", "password_protected")?,
    })
}

/// The newest answer of each item, joined to its post: the one that counts is the latest, and only
/// while its fingerprint still matches the post.
const LATEST: &str = "LEFT JOIN LATERAL (SELECT d.decision, d.comment, d.created_at, d.seen \
    FROM review_decisions d WHERE d.item_id = i.id ORDER BY d.created_at DESC, d.id DESC LIMIT 1) \
    d ON true";

/// A link with its counts, for `team` (`id` none: every link, newest first, at most 100).
async fn links_of(
    db: &impl ConnectionTrait,
    team: Uuid,
    id: Option<Uuid>,
) -> Result<Vec<ReviewLink>, DbErr> {
    let sql = format!(
        "SELECT l.id, l.name, l.created_by, l.created_at, l.expires_at, l.revoked_at, \
         (l.password_hash IS NOT NULL) AS password_protected, count(i.id) AS posts, \
         count(*) FILTER (WHERE d.decision = 'approved' AND d.seen = {FINGERPRINT}) AS approved, \
         count(*) FILTER (WHERE d.decision = 'changes' AND d.seen = {FINGERPRINT}) AS changes \
         FROM review_links l LEFT JOIN review_items i ON i.link_id = l.id \
         LEFT JOIN posts p ON p.id = i.post_id {LATEST} \
         WHERE l.team_id = $1 AND ($2::uuid IS NULL OR l.id = $2) \
         GROUP BY l.id ORDER BY l.created_at DESC, l.id LIMIT 100"
    );
    let rows = db
        .query_all_raw(stmt(&sql, vec![team.into(), id.into()]))
        .await?;
    rows.iter().map(link_of).collect()
}

/// The client's current answer for each of `posts`, newest over every link, only while it matches
/// the post as it stands. One query.
pub(crate) async fn reviews_of(
    db: &impl ConnectionTrait,
    posts: &[Uuid],
) -> Result<HashMap<Uuid, ClientReview>, DbErr> {
    let mut map = HashMap::new();
    if posts.is_empty() {
        return Ok(map);
    }
    let sql = format!(
        "SELECT DISTINCT ON (d.post_id) d.post_id, d.decision, d.comment, d.created_at \
         FROM review_decisions d JOIN posts p ON p.id = d.post_id \
         WHERE d.post_id = ANY($1) AND d.seen = {FINGERPRINT} \
         ORDER BY d.post_id, d.created_at DESC, d.id DESC"
    );
    for r in db
        .query_all_raw(stmt(&sql, vec![posts.to_vec().into()]))
        .await?
    {
        map.insert(
            r.try_get("", "post_id")?,
            ClientReview {
                decision: r.try_get("", "decision")?,
                comment: r.try_get("", "comment")?,
                at: r.try_get("", "created_at")?,
            },
        );
    }
    Ok(map)
}

/// Makes a link. Any member (a read-only or set-scoped token is refused). `422 invalid_link`
/// names the bad `field`, `invalid_posts` is a post that is not a draft or scheduled post of the
/// team, `too_many_links` is 50 open links, `429` is 30 new links an hour. The answer carries the
/// token, once.
#[utoipa::path(post, path = "/review-links", tag = "review",
    security(("session" = []), ("api_token" = [])), request_body = NewLinkInput,
    responses((status = 201, body = NewReviewLink), (status = 401, body = Error),
        (status = 403, body = Error), (status = 422, body = Error), (status = 429, body = Error)))]
pub async fn create(
    State(app): State<AppState>,
    a: Actor,
    Body(input): Body<NewLinkInput>,
) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let link = match input.validated() {
        Ok(link) => link,
        Err(invalid) => return invalid.into_response(),
    };
    let (name, days, ids, password) = (link.name, link.days, link.post_ids, link.password);
    if !app.limiters.review_make.hit(&app.db, a.key()).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let password_hash = match password {
        Some(p) => match hash_password(&p) {
            Ok(h) => Some(h),
            Err(e) => return internal(e, "review password hash"),
        },
        None => None,
    };
    let team = a.team.id;
    let secret = token::new();
    let id = Uuid::now_v7();
    // A link made with an API token is its maker's too, so it ends when they leave the team.
    let maker = a
        .user_id
        .or_else(|| a.token.as_ref().and_then(|t| t.created_by));
    let made = async {
        let txn = app.db.begin().await?;
        lock(&txn, "review_links", team).await?;
        let open: i64 = txn
            .query_one_raw(stmt(
                "SELECT count(*) AS n FROM review_links WHERE team_id = $1 \
                 AND revoked_at IS NULL AND expires_at > now()",
                vec![team.into()],
            ))
            .await?
            .map(|r| r.try_get("", "n"))
            .transpose()?
            .unwrap_or(0);
        if open >= MAX_OPEN_LINKS {
            return Ok(Err(reply(
                StatusCode::UNPROCESSABLE_ENTITY,
                "too_many_links",
            )));
        }
        // Only this team's drafts and scheduled posts in live sets; another team's id is missing.
        let count = format!(
            "SELECT count(*) AS n FROM posts p WHERE p.team_id = $1 AND p.id = ANY($2) AND \
             p.status IN ('draft', 'scheduled') AND p.social_set_id IN \
             (SELECT id FROM social_sets WHERE deleted_at IS NULL AND team_id = $1){}",
            a.without_youtube("p.platform")
        );
        let found = txn
            .query_one_raw(stmt(&count, vec![team.into(), ids.clone().into()]))
            .await?
            .map(|r| r.try_get::<i64>("", "n"))
            .transpose()?
            .unwrap_or(0);
        if found != ids.len() as i64 {
            return Ok(Err(
                Invalid::field("invalid_link", "post_ids").into_response()
            ));
        }
        let expires = Utc::now() + Duration::days(days);
        txn.execute_raw(stmt(
            "INSERT INTO review_links (id, team_id, token_hash, name, created_by, expires_at, \
             password_hash) VALUES ($1, $2, $3, $4, $5, $6, $7)",
            vec![
                id.into(),
                team.into(),
                token::hash(&secret).into(),
                name.into(),
                maker.into(),
                expires.fixed_offset().into(),
                password_hash.into(),
            ],
        ))
        .await?;
        txn.execute_raw(stmt(
            "INSERT INTO review_items (id, link_id, post_id) \
             SELECT gen_random_uuid(), $1, p FROM unnest($2::uuid[]) AS p",
            vec![id.into(), ids.into()],
        ))
        .await?;
        let link = links_of(&txn, team, Some(id)).await?.pop();
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(link))
    };
    match made.await {
        Ok(Ok(Some(link))) => {
            let body = NewReviewLink {
                link,
                token: secret,
            };
            (StatusCode::CREATED, private(Json(body).into_response())).into_response()
        }
        Ok(Ok(None)) => internal("link vanished", "review link make"),
        Ok(Err(res)) => res,
        Err(e) => internal(e, "review link make"),
    }
}

/// The team's links, newest first (at most 100), with how many posts each names and how the
/// client has answered. Any member.
#[utoipa::path(get, path = "/review-links", tag = "review",
    security(("session" = []), ("api_token" = [])),
    responses((status = 200, body = Vec<ReviewLink>), (status = 401, body = Error),
        (status = 403, body = Error)))]
pub async fn index(State(app): State<AppState>, a: Actor) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    match links_of(&app.db, a.team.id, None).await {
        Ok(list) => Json(list).into_response(),
        Err(e) => internal(e, "review link list"),
    }
}

/// One link and, for each of its posts, the client's answer as the post stands now and the
/// conversation with the client. `404` for another team's link.
#[utoipa::path(get, path = "/review-links/{id}", tag = "review",
    security(("session" = []), ("api_token" = [])), params(("id" = Uuid, Path)),
    responses((status = 200, body = ReviewLinkDetail), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error)))]
pub async fn show(State(app): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let found = async {
        let Some(link) = links_of(&app.db, a.team.id, Some(id)).await?.pop() else {
            return Ok(None);
        };
        let sql = format!(
            "SELECT i.id AS item_id, p.id, p.number, p.platform, left(p.body, 200) AS body, p.status, \
             p.scheduled_at, d.decision, d.comment, d.created_at AS decided_at, \
             (d.seen IS NOT NULL AND d.seen = {FINGERPRINT}) AS current \
             FROM review_items i JOIN posts p ON p.id = i.post_id {LATEST} \
             WHERE i.link_id = $1{} ORDER BY p.scheduled_at NULLS LAST, p.created_at, p.id",
            a.without_youtube("p.platform")
        );
        let mut said = conversations(&app.db, id, true).await?;
        let mut items = Vec::new();
        for r in app.db.query_all_raw(stmt(&sql, vec![id.into()])).await? {
            let current: bool = r.try_get("", "current")?;
            let decision: Option<String> = r.try_get("", "decision")?;
            let answered = decision.is_some();
            items.push(ReviewPost {
                post_id: r.try_get("", "id")?,
                number: r.try_get("", "number")?,
                platform: r.try_get("", "platform")?,
                body: r.try_get("", "body")?,
                status: r.try_get("", "status")?,
                scheduled_at: r.try_get("", "scheduled_at")?,
                decision: decision.filter(|_| current),
                comment: r
                    .try_get::<Option<String>>("", "comment")?
                    .filter(|_| current),
                decided_at: r
                    .try_get::<Option<DateTime<FixedOffset>>>("", "decided_at")?
                    .filter(|_| current),
                stale: answered && !current,
                messages: said
                    .remove(&r.try_get::<Uuid>("", "item_id")?)
                    .unwrap_or_default(),
            });
        }
        Ok::<_, DbErr>(Some(ReviewLinkDetail { link, items }))
    };
    match found.await {
        Ok(Some(d)) => Json(d).into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "review link read"),
    }
}

/// Revokes a link at once: its address answers `404` from now on. The answers already given are
/// kept. Any member; revoking twice is `204` both times; `404` for another team's link.
#[utoipa::path(delete, path = "/review-links/{id}", tag = "review",
    security(("session" = []), ("api_token" = [])), params(("id" = Uuid, Path),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    responses((status = 204), (status = 401, body = Error), (status = 403, body = Error),
        (status = 404, body = Error)))]
pub async fn revoke(State(app): State<AppState>, a: Actor, Path(id): Path<Uuid>) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let sql = "UPDATE review_links SET revoked_at = COALESCE(revoked_at, now()) \
               WHERE id = $1 AND team_id = $2 RETURNING id";
    match app
        .db
        .query_one_raw(stmt(sql, vec![id.into(), a.team.id.into()]))
        .await
    {
        Ok(Some(_)) => StatusCode::NO_CONTENT.into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "review link revoke"),
    }
}

/// A token as made: 64 lower-case hex characters. Anything else is not looked up.
fn token_ok(t: &str) -> bool {
    t.len() == 64
        && t.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// An open link (not revoked, not expired) with the one password check it needs.
struct OpenLink {
    id: Uuid,
    name: String,
    expires_at: DateTime<FixedOffset>,
    password_hash: Option<String>,
}

/// The open link behind `secret`: not revoked, not expired. The stored hash is compared again in
/// constant time, so the lookup is only a way to find the row.
async fn open_link(db: &impl ConnectionTrait, secret: &str) -> Result<Option<OpenLink>, DbErr> {
    if !token_ok(secret) {
        return Ok(None);
    }
    let want = token::hash(secret);
    let row = db
        .query_one_raw(stmt(
            "SELECT id, name, expires_at, token_hash, password_hash FROM review_links \
             WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > now()",
            vec![want.clone().into()],
        ))
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let got: String = row.try_get("", "token_hash")?;
    if !token::same(&got, &want) {
        return Ok(None);
    }
    Ok(Some(OpenLink {
        id: row.try_get("", "id")?,
        name: row.try_get("", "name")?,
        expires_at: row.try_get("", "expires_at")?,
        password_hash: row.try_get("", "password_hash")?,
    }))
}

/// An argon2id PHC string for a password set on a review link.
fn hash_password(password: &str) -> Result<String, argon2::password_hash::Error> {
    Ok(Argon2::default()
        .hash_password(password.as_bytes())?
        .to_string())
}

fn password_matches(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|hash| {
        Argon2::default()
            .verify_password(password.as_bytes(), &hash)
            .is_ok()
    })
}

/// A sealed token for a link and an expiry, at most 12 hours from now and never past the link's
/// own expiry. The visitor sends it back as `X-Review-Unlock`.
fn unlock_token(app: &AppState, link: &OpenLink) -> Option<String> {
    let now = Utc::now().timestamp();
    let expiry = (now + UNLOCK_HOURS * 3600).min(link.expires_at.timestamp());
    if expiry <= now {
        return None;
    }
    let plain = format!("review|{}|{expiry}", link.id);
    Some(URL_SAFE_NO_PAD.encode(app.cipher.encrypt(plain.as_bytes())))
}

fn unlock_ok(app: &AppState, link: &OpenLink, value: Option<&str>) -> bool {
    let Some(value) = value else {
        return false;
    };
    let Ok(sealed) = URL_SAFE_NO_PAD.decode(value.trim()) else {
        return false;
    };
    let Some(plain) = app.cipher.decrypt(&sealed) else {
        return false;
    };
    let Ok(text) = String::from_utf8(plain) else {
        return false;
    };
    let Some(rest) = text.strip_prefix("review|") else {
        return false;
    };
    let Some((id, expiry)) = rest.split_once('|') else {
        return false;
    };
    id == link.id.to_string()
        && expiry
            .parse::<i64>()
            .is_ok_and(|expiry| expiry > Utc::now().timestamp())
}

/// Public: unlocks a password-protected link for 12 hours (not past its own expiry). `404` for
/// an unknown, revoked or expired link; `422 no_password` when it takes none; `401 wrong_password`;
/// `429` past 10 tries a minute from an address or 30 an hour for a link.
#[utoipa::path(post, path = "/public/review/{token}/unlock", tag = "review",
    params(("token" = String, Path)), request_body = UnlockInput,
    responses((status = 200, body = Unlocked), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error), (status = 429, body = Error)))]
pub async fn unlock(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(secret): Path<String>,
    Body(input): Body<UnlockInput>,
) -> Response {
    private(unlock_in(&app, ip, &secret, input).await)
}

async fn unlock_in(
    app: &AppState,
    ip: Option<std::net::IpAddr>,
    secret: &str,
    input: UnlockInput,
) -> Response {
    if !app.limiters.review_unlock.allow(&app.db, ip).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let link = match open_link(&app.db, secret).await {
        Ok(Some(link)) => link,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "review unlock"),
    };
    if !app.limiters.review_link_unlock.hit(&app.db, link.id).await {
        return reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let Some(hash) = link.password_hash.as_deref() else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "no_password");
    };
    let password = match input.validated() {
        Ok(password) => password,
        Err(invalid) => return invalid.into_response(),
    };
    if !password_matches(hash, password) {
        return reply(StatusCode::UNAUTHORIZED, "wrong_password");
    }
    match unlock_token(app, &link) {
        Some(unlock) => Json(Unlocked { unlock }).into_response(),
        None => reply(StatusCode::NOT_FOUND, "not_found"),
    }
}

/// Public: the posts of a link. `404` for any token that is unknown, malformed, revoked or
/// expired (the same answer for all). A password-protected link answers `401 password_required`
/// until the client sends its unlock token as `X-Review-Unlock`. Never cached, no referrer, not
/// indexed. `429` past 60 reads a minute for an address or 600 an hour for the link.
#[utoipa::path(get, path = "/public/review/{token}", tag = "review",
    params(("token" = String, Path)),
    responses((status = 200, body = PublicReview,
            headers(("Cache-Control" = String, description = "`no-store`"))),
        (status = 401, body = Error), (status = 404, body = Error), (status = 429, body = Error)))]
pub async fn public(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(secret): Path<String>,
) -> Response {
    if !app.limiters.review_read.allow(&app.db, ip).await {
        return private(reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let supplied = headers
        .get(UNLOCK_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let found = async {
        let Some(link) = open_link(&app.db, &secret).await? else {
            return Ok(Err(StatusCode::NOT_FOUND));
        };
        if !app.limiters.review_link_read.hit(&app.db, link.id).await {
            return Ok(Err(StatusCode::TOO_MANY_REQUESTS));
        }
        if link.password_hash.is_some() && !unlock_ok(&app, &link, supplied.as_deref()) {
            return Ok(Err(StatusCode::UNAUTHORIZED));
        }
        let name = link.name;
        let expires_at = link.expires_at;
        let sql = format!(
            "SELECT i.id, {OPEN} AS open, p.platform, p.body, p.media, p.media_alt, p.thread, \
             p.first_comment, p.scheduled_at, {FINGERPRINT} AS version, d.decision, d.comment, \
             d.created_at AS decided_at, d.seen \
             FROM review_items i JOIN posts p ON p.id = i.post_id {LATEST} \
             WHERE i.link_id = $1 ORDER BY p.scheduled_at NULLS LAST, p.created_at, p.id"
        );
        let mut said = conversations(&app.db, link.id, false).await?;
        let mut posts = Vec::new();
        for r in app
            .db
            .query_all_raw(stmt(&sql, vec![link.id.into()]))
            .await?
        {
            let id: Uuid = r.try_get("", "id")?;
            let open: bool = r.try_get("", "open")?;
            let version: String = r.try_get("", "version")?;
            let seen: Option<String> = r.try_get("", "seen")?;
            let current = seen.as_deref() == Some(version.as_str());
            if !open {
                posts.push(PublicReviewPost {
                    id,
                    open: false,
                    platform: None,
                    body: None,
                    media: vec![],
                    media_alt: vec![],
                    thread: vec![],
                    first_comment: None,
                    scheduled_at: None,
                    version: None,
                    decision: None,
                    comment: None,
                    decided_at: None,
                    changed: false,
                    messages: vec![],
                });
                continue;
            }
            let json = |c: &str| -> Result<serde_json::Value, DbErr> {
                Ok(r.try_get::<Option<serde_json::Value>>("", c)?
                    .unwrap_or(serde_json::Value::Null))
            };
            posts.push(PublicReviewPost {
                id,
                open: true,
                platform: Some(r.try_get("", "platform")?),
                body: Some(r.try_get("", "body")?),
                media: serde_json::from_value(json("media")?).unwrap_or_default(),
                media_alt: serde_json::from_value(json("media_alt")?).unwrap_or_default(),
                thread: serde_json::from_value(json("thread")?).unwrap_or_default(),
                first_comment: r.try_get("", "first_comment")?,
                scheduled_at: r.try_get("", "scheduled_at")?,
                version: Some(version),
                decision: r
                    .try_get::<Option<String>>("", "decision")?
                    .filter(|_| current),
                comment: r
                    .try_get::<Option<String>>("", "comment")?
                    .filter(|_| current),
                decided_at: r
                    .try_get::<Option<DateTime<FixedOffset>>>("", "decided_at")?
                    .filter(|_| current),
                changed: seen.is_some() && !current,
                messages: said.remove(&id).unwrap_or_default(),
            });
        }
        Ok::<_, DbErr>(Ok(PublicReview {
            name,
            expires_at,
            posts,
        }))
    };
    private(match found.await {
        Ok(Ok(page)) => Json(page).into_response(),
        Ok(Err(status)) => reply(
            status,
            match status {
                StatusCode::NOT_FOUND => "not_found",
                StatusCode::UNAUTHORIZED => "password_required",
                _ => "rate_limited",
            },
        ),
        Err(e) => internal(e, "review read"),
    })
}

/// Public: the client's answer on one post of a link (`item` is the `id` the page gave it). It is
/// recorded only while the post is still open and `version` is the post as it stands, else `409
/// changed` (the page loads it again). `404` for anything that is not an open link's own post. At
/// most 20 answers a post (`429 too_many_answers`), 20 a minute for an address and 60 an hour for
/// the link. Nothing is written but the answer.
#[utoipa::path(post, path = "/public/review/{token}/posts/{item}/decision", tag = "review",
    params(("token" = String, Path), ("item" = Uuid, Path)), request_body = DecisionInput,
    responses((status = 200, body = Decided), (status = 401, body = Error),
        (status = 404, body = Error), (status = 409, body = Error), (status = 422, body = Error),
        (status = 429, body = Error)))]
pub async fn decide(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((secret, item)): Path<(String, Uuid)>,
    Body(input): Body<DecisionInput>,
) -> Response {
    let unlock = headers
        .get(UNLOCK_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    private(decide_in(&app, ip, &secret, item, input, unlock.as_deref()).await)
}

/// The open link a visitor writes to, once the limits and its password let them; else the refusal.
#[allow(clippy::result_large_err)]
async fn visitor_link(
    app: &AppState,
    ip: Option<std::net::IpAddr>,
    secret: &str,
    unlock: Option<&str>,
) -> Result<OpenLink, Response> {
    if !app.limiters.review_decide.allow(&app.db, ip).await {
        return Err(reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    let link = match open_link(&app.db, secret).await {
        Ok(Some(link)) => link,
        Ok(None) => return Err(reply(StatusCode::NOT_FOUND, "not_found")),
        Err(e) => return Err(internal(e, "review visitor")),
    };
    if link.password_hash.is_some() && !unlock_ok(app, &link, unlock) {
        return Err(reply(StatusCode::UNAUTHORIZED, "password_required"));
    }
    if !app.limiters.review_link_decide.hit(&app.db, link.id).await {
        return Err(reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited"));
    }
    Ok(link)
}

async fn decide_in(
    app: &AppState,
    ip: Option<std::net::IpAddr>,
    secret: &str,
    item: Uuid,
    input: DecisionInput,
    unlock: Option<&str>,
) -> Response {
    let link_id = match visitor_link(app, ip, secret, unlock).await {
        Ok(link) => link.id,
        Err(res) => return res,
    };
    let comment = match input.validated() {
        Ok(comment) => comment,
        Err(invalid) => return invalid.into_response(),
    };
    // The post must be this link's own and still open, and the version the one the client saw.
    // The answers are counted in the same statement, so one post cannot be flooded.
    let sql = format!(
        "WITH target AS (SELECT i.id AS item_id, p.id AS post_id, {OPEN} AS open, \
           {FINGERPRINT} AS version, \
           (SELECT count(*) FROM review_decisions d WHERE d.item_id = i.id) AS answers \
         FROM review_items i JOIN posts p ON p.id = i.post_id \
         WHERE i.id = $1 AND i.link_id = $2), \
         made AS (INSERT INTO review_decisions (id, link_id, item_id, post_id, decision, comment, seen) \
           SELECT $3, $2, item_id, post_id, $4, $5, version FROM target \
           WHERE open AND version = $6 AND answers < $7 \
           RETURNING id, created_at), \
         notified AS (INSERT INTO review_notices (decision_id, team_id) \
           SELECT m.id, l.team_id FROM made m JOIN review_links l ON l.id = $2 \
           ON CONFLICT (decision_id) DO NOTHING) \
         SELECT (SELECT created_at FROM made) AS created_at, \
           (SELECT id FROM made) AS decision_id, t.open, t.version, t.answers \
         FROM target t"
    );
    let values = vec![
        item.into(),
        link_id.into(),
        Uuid::now_v7().into(),
        input.decision.clone().into(),
        comment.clone().into(),
        input.version.clone().into(),
        MAX_ANSWERS_PER_POST.into(),
    ];
    let row = match app.db.query_one_raw(stmt(&sql, values)).await {
        Ok(row) => row,
        Err(e) => return internal(e, "review decide"),
    };
    let Some(row) = row else {
        return reply(StatusCode::NOT_FOUND, "not_found");
    };
    let read = || -> Result<_, DbErr> {
        Ok((
            row.try_get::<Option<DateTime<FixedOffset>>>("", "created_at")?,
            row.try_get::<Option<Uuid>>("", "decision_id")?,
            row.try_get::<bool>("", "open")?,
            row.try_get::<String>("", "version")?,
            row.try_get::<i64>("", "answers")?,
        ))
    };
    let (at, decision_id, open, version, answers) = match read() {
        Ok(v) => v,
        Err(e) => return internal(e, "review decide"),
    };
    if let Some(at) = at {
        // The link and the time are the record; no address, agent or token is kept.
        tracing::info!(link = %link_id, item = %item, decision = %input.decision, "review answer");
        if let Some(decision_id) = decision_id {
            crate::services::chat::queue_review_answer(&app.db, decision_id).await;
        }
        let body = Decided {
            decision: input.decision,
            comment,
            decided_at: at,
        };
        return Json(body).into_response();
    }
    if !open {
        reply(StatusCode::NOT_FOUND, "not_found")
    } else if version != input.version {
        reply(StatusCode::CONFLICT, "changed")
    } else if answers >= MAX_ANSWERS_PER_POST {
        reply(StatusCode::TOO_MANY_REQUESTS, "too_many_answers")
    } else {
        reply(StatusCode::CONFLICT, "changed")
    }
}

/// What was said on each item of a link, oldest first: the client's answers (every one, also on a
/// version edited since) and the comments of both sides. `names` adds who wrote for the team.
async fn conversations(
    db: &impl ConnectionTrait,
    link: Uuid,
    names: bool,
) -> Result<HashMap<Uuid, Vec<ReviewMessage>>, DbErr> {
    let rows = db
        .query_all_raw(stmt(
            "SELECT d.item_id, false AS from_team, NULL::text AS name, d.decision, \
               d.comment AS text, d.created_at, d.id FROM review_decisions d \
             WHERE d.item_id IN (SELECT id FROM review_items WHERE link_id = $1) \
             UNION ALL \
             SELECT m.item_id, m.from_team, u.name, NULL, m.body, m.created_at, m.id \
             FROM review_messages m LEFT JOIN users u ON u.id = m.user_id \
             WHERE m.item_id IN (SELECT id FROM review_items WHERE link_id = $1) \
             ORDER BY created_at, id",
            vec![link.into()],
        ))
        .await?;
    let mut map: HashMap<Uuid, Vec<ReviewMessage>> = HashMap::new();
    for r in rows {
        let from_team: bool = r.try_get("", "from_team")?;
        map.entry(r.try_get("", "item_id")?)
            .or_default()
            .push(ReviewMessage {
                from: side(from_team),
                name: r.try_get::<Option<String>>("", "name")?.filter(|_| names),
                decision: r.try_get("", "decision")?,
                text: r.try_get("", "text")?,
                at: r.try_get("", "created_at")?,
            });
    }
    Ok(map)
}

fn side(from_team: bool) -> String {
    if from_team { "team" } else { "client" }.to_owned()
}

/// Who writes a comment, and how they name the post: a visitor by the link's own item id, a
/// member by the post's id and only on a link of their team.
enum Writer {
    Client {
        item: Uuid,
    },
    Member {
        post: Uuid,
        team: Uuid,
        user: Option<Uuid>,
    },
}

/// Public: a comment of the client on one post of a link, without an answer. `404` for anything
/// that is not an open link's own post still up for review. At most 1000 characters (`422
/// comment_required`, `invalid_comment`) and 100 comments a post (`429 too_many_messages`); it
/// counts toward the same 20 a minute for an address and 60 an hour for the link as answers. The
/// link's maker and the team's owners and admins are mailed.
#[utoipa::path(post, path = "/public/review/{token}/posts/{item}/messages", tag = "review",
    params(("token" = String, Path), ("item" = Uuid, Path)), request_body = MessageInput,
    responses((status = 201, body = ReviewMessage), (status = 401, body = Error),
        (status = 404, body = Error), (status = 422, body = Error), (status = 429, body = Error)))]
pub async fn comment(
    State(app): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path((secret, item)): Path<(String, Uuid)>,
    Body(input): Body<MessageInput>,
) -> Response {
    let unlock = headers.get(UNLOCK_HEADER).and_then(|v| v.to_str().ok());
    private(match visitor_link(&app, ip, &secret, unlock).await {
        Ok(link) => say(&app, link.id, Writer::Client { item }, input).await,
        Err(res) => res,
    })
}

/// The team's reply to the client on one post of a link, read by the client on the link's page
/// (they are not mailed: no address is known). Any member; a read-only or set-scoped token is
/// refused. `404` for another team's link or a post that is not on it, `409 closed` once the link
/// ended or the post left review. At most 1000 characters and 100 replies a post (`429
/// too_many_messages`).
#[utoipa::path(post, path = "/review-links/{id}/posts/{post}/messages", tag = "review",
    security(("session" = []), ("api_token" = [])), params(("id" = Uuid, Path),
        ("post" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY)),
    request_body = MessageInput,
    responses((status = 201, body = ReviewMessage), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 409, body = Error),
        (status = 422, body = Error), (status = 429, body = Error)))]
pub async fn reply_to_client(
    State(app): State<AppState>,
    a: Actor,
    Path((id, post)): Path<(Uuid, Uuid)>,
    Body(input): Body<MessageInput>,
) -> Response {
    if let Some(res) = refuses_set_token(&a) {
        return res;
    }
    let writer = Writer::Member {
        post,
        team: a.team.id,
        user: a
            .user_id
            .or_else(|| a.token.as_ref().and_then(|t| t.created_by)),
    };
    say(&app, id, writer, input).await
}

/// Writes one comment on a post of `link`, only while the link and the post are open and the side
/// is under its cap, all in one statement. A client's comment queues its mail in the same one.
async fn say(app: &AppState, link: Uuid, writer: Writer, input: MessageInput) -> Response {
    let text = match input.validated() {
        Ok(text) => text,
        Err(invalid) => return invalid.into_response(),
    };
    let (key, target, team, user) = match writer {
        Writer::Client { item } => ("i.id", item, None, None),
        Writer::Member { post, team, user } => ("i.post_id", post, Some(team), user),
    };
    let from_team = team.is_some();
    let sql = format!(
        "WITH target AS (SELECT i.id AS item_id, l.team_id, \
           ({OPEN} AND l.revoked_at IS NULL AND l.expires_at > now()) AS open, \
           (SELECT count(*) FROM review_messages m WHERE m.item_id = i.id \
             AND m.from_team = $4::boolean) AS sent \
         FROM review_items i JOIN posts p ON p.id = i.post_id \
         JOIN review_links l ON l.id = i.link_id \
         WHERE {key} = $1 AND i.link_id = $2 \
           AND ($5::uuid IS NULL OR l.team_id = $5::uuid)), \
         made AS (INSERT INTO review_messages (id, link_id, item_id, from_team, user_id, body) \
           SELECT $3::uuid, $2, item_id, $4::boolean, $6::uuid, $7::text FROM target \
           WHERE open AND sent < $8 RETURNING id, created_at), \
         notified AS (INSERT INTO review_message_notices (message_id, team_id) \
           SELECT m.id, t.team_id FROM made m, target t WHERE NOT $4::boolean) \
         SELECT (SELECT created_at FROM made) AS created_at, t.open, \
           (SELECT name FROM users WHERE id = $6::uuid) AS name FROM target t"
    );
    let id = Uuid::now_v7();
    let values = vec![
        target.into(),
        link.into(),
        id.into(),
        from_team.into(),
        team.into(),
        user.into(),
        text.clone().into(),
        MAX_MESSAGES_PER_SIDE.into(),
    ];
    let row = match app.db.query_one_raw(stmt(&sql, values)).await {
        Ok(Some(row)) => row,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "review comment"),
    };
    let read = || -> Result<_, DbErr> {
        Ok((
            row.try_get::<Option<DateTime<FixedOffset>>>("", "created_at")?,
            row.try_get::<bool>("", "open")?,
            row.try_get::<Option<String>>("", "name")?,
        ))
    };
    match read() {
        Ok((Some(at), _, name)) => {
            if !from_team {
                crate::services::chat::queue_review_comment(&app.db, id).await;
            }
            let body = ReviewMessage {
                from: side(from_team),
                name,
                decision: None,
                text: Some(text),
                at,
            };
            (StatusCode::CREATED, Json(body)).into_response()
        }
        Ok((None, true, _)) => reply(StatusCode::TOO_MANY_REQUESTS, "too_many_messages"),
        Ok((None, false, _)) if from_team => reply(StatusCode::CONFLICT, "closed"),
        Ok((None, false, _)) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "review comment"),
    }
}

#[cfg(test)]
mod tests {
    use super::{hash_password, password_matches, token_ok};

    /// A password set before an upgrade of the hashing library must still open its link.
    #[test]
    fn a_review_password_opens_with_a_new_hash_and_an_older_one() {
        let new = hash_password("password").unwrap();
        assert!(new.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{new}");
        assert_ne!(new, hash_password("password").unwrap());
        let old = "$argon2id$v=19$m=65536,t=2,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc";
        for hash in [new.as_str(), old] {
            assert!(password_matches(hash, "password"));
            assert!(!password_matches(hash, "sassword"));
        }
        assert!(!password_matches("not a hash", "password"));
    }

    #[test]
    fn a_token_is_64_lower_case_hex() {
        assert!(token_ok(&"a1".repeat(32)));
        assert!(!token_ok(&"A1".repeat(32)));
        assert!(!token_ok(&"a1".repeat(31)));
        assert!(!token_ok(&format!("{}g", "a".repeat(63))));
        assert!(!token_ok(""));
    }
}

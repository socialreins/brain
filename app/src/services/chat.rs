//! Team alerts to Slack, Discord and Telegram. A team connects a channel with an incoming webhook
//! URL (on Telegram the `sendMessage` address of a bot of its own, with the chat in it)
//! (`http::handlers::chat_channels`) and picks the events it posts. Each source (a target's status
//! change in `webhooks::with_event`, an approval in `post_mail`, a token in `expiry`, the daily
//! digest in `inbox_mail`) queues a neutral row in `chat_deliveries` with `queue`; the webhook
//! tick (`webhooks::tick`) sends due rows through the same client, public-address check and
//! backoff (`webhooks::retry_in`), formatting each for the channel's platform at send time. The
//! URL is sealed like every secret and never answered, and a message carries no token: post
//! errors and snippets go through `operator_digest::clean`, and a snippet of a comment or note
//! is only stored when the channel asked for snippets.
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, Value};
use reqwest::Url;
use serde_json::{json, Value as Json};
use uuid::Uuid;

use crate::state::AppState;

use crate::services::webhooks;

use crate::jobs::expiry::label;

use crate::mail::operator_digest::clean;

/// The events a channel can post, as the API names them.
pub const EVENTS: [&str; 7] = [
    "post_failed",
    "post_published",
    "account_reconnect",
    "approval_requested",
    "approval_decided",
    "review_answered",
    "inbox_digest",
];
/// Channels a team can connect.
pub const MAX_CHANNELS: i64 = 5;
/// Deliveries read per tick; each channel's are sent one after the other.
const BATCH: i64 = 50;
/// Characters of a snippet, of an error and of a name.
const SNIPPET: usize = 80;
const REASON: usize = 200;

pub fn valid_kind(kind: &str) -> bool {
    matches!(kind, "slack" | "discord" | "telegram")
}

/// Only the platform's own hosts take a channel's URL: a team cannot point an alert at another
/// service. (`allow_private`, tests only, lifts this for a mock receiver.)
pub fn host_ok(kind: &str, url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
    match kind {
        "slack" => host == "hooks.slack.com" && url.path().starts_with("/services/"),
        "discord" => {
            [
                "discord.com",
                "discordapp.com",
                "ptb.discord.com",
                "canary.discord.com",
            ]
            .contains(&host.as_str())
                && url.path().starts_with("/api/webhooks/")
        }
        "telegram" => {
            host == "api.telegram.org" && bot_token(url).is_some() && chat_of(url).is_some()
        }
        _ => false,
    }
}

/// The bot token in `/bot<token>/sendMessage`, the one Telegram method an alert may call.
fn bot_token(url: &Url) -> Option<&str> {
    let token = url
        .path()
        .strip_prefix("/bot")?
        .strip_suffix("/sendMessage")?;
    let (id, secret) = token.split_once(':')?;
    let ok = (1..=20).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_digit())
        && secret.len() >= 30
        && secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    ok.then_some(token)
}

/// The chat in the URL's query, which holds nothing else: an id (`-100...` for a group) or a
/// public `@name`.
fn chat_of(url: &Url) -> Option<String> {
    let mut query = url.query_pairs();
    let (key, chat) = query.next()?;
    if key != "chat_id" || query.next().is_some() {
        return None;
    }
    let digits = chat.strip_prefix('-').unwrap_or(&chat);
    let id = (1..=20).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
    let name = chat.strip_prefix('@').is_some_and(|n| {
        (4..=32).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    });
    (id || name).then(|| chat.into_owned())
}

/// A Telegram message as it is sent: the chat moves from the URL's query into the body.
pub fn telegram_request(mut url: Url, body: String) -> (Url, String) {
    let Some(chat) = chat_of(&url) else {
        return (url, body);
    };
    let Ok(mut json) = serde_json::from_str::<Json>(&body) else {
        return (url, body);
    };
    json["chat_id"] = chat.into();
    url.set_query(None);
    (url, json.to_string())
}

/// Whether the platform's answer says the channel is gone for good. Telegram also answers `401`
/// for a token that was taken back and `403` for a bot that was blocked or removed from the chat.
pub fn is_gone(kind: &str, status: u16) -> bool {
    matches!(status, 404 | 410) || (kind == "telegram" && matches!(status, 401 | 403))
}

/// The last 4 characters of the URL's path (of the token, on Telegram): all the API shows of the
/// secret part.
pub fn last4(url: &Url) -> String {
    let path = bot_token(url).unwrap_or_else(|| url.path().trim_end_matches('/'));
    let n = path.chars().count();
    path.chars().skip(n.saturating_sub(4)).collect()
}

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// Queues `event` for every channel of `team` that picked it, in the caller's transaction. One
/// row per channel and `key`, so a source that runs twice posts once. `lean` is the payload;
/// a channel with snippets on gets `full` instead, when there is one.
pub async fn queue(
    db: &impl ConnectionTrait,
    team: Uuid,
    event: &str,
    key: &str,
    lean: Json,
    full: Option<Json>,
) -> Result<(), DbErr> {
    let stmt = sql(
        "INSERT INTO chat_deliveries (id, channel_id, event, dedupe_key, payload) \
         SELECT gen_random_uuid(), c.id, $2, $3, \
           jsonb_build_object('event', $2::text, 'team', t.name, 'code', COALESCE(t.slug, t.code)) \
           || CASE WHEN c.snippets AND $5::jsonb IS NOT NULL THEN $5::jsonb ELSE $4::jsonb END \
         FROM chat_channels c JOIN teams t ON t.id = c.team_id \
         WHERE c.team_id = $1 AND c.dead_at IS NULL AND $2 = ANY(c.events) \
         ON CONFLICT (channel_id, dedupe_key) DO NOTHING",
        vec![
            team.into(),
            event.into(),
            key.into(),
            lean.into(),
            full.into(),
        ],
    );
    db.execute_raw(stmt).await.map(|_| ())
}

/// Queues an approval event about `post`: `approval_requested` (the author asked) or
/// `approval_decided` (`decided_by` decided, with `note`, which only a channel with snippets
/// sees).
///
/// A chat failure must never break an approval: it runs in a savepoint (when the caller is in a
/// transaction), and an error is logged and dropped.
pub async fn queue_approval(
    db: &impl ConnectionTrait,
    post: Uuid,
    decided: Option<(bool, Option<Uuid>, Option<&str>)>,
) {
    // On a pool there is no transaction to poison, so the work runs as it is.
    let done = match db.savepoint().await {
        Some(sp) => {
            let done = try_queue_approval(&sp, post, decided).await;
            let ended = if done.is_ok() {
                sp.commit().await
            } else {
                sp.rollback().await
            };
            done.and(ended)
        }
        None => try_queue_approval(db, post, decided).await,
    };
    if let Err(e) = &done {
        tracing::warn!(error = %e, %post, "approval chat alert not queued");
    }
}

async fn try_queue_approval(
    db: &impl ConnectionTrait,
    post: Uuid,
    decided: Option<(bool, Option<Uuid>, Option<&str>)>,
) -> Result<(), DbErr> {
    let found = db
        .query_one_raw(sql(
            "SELECT p.team_id, p.number, p.platform, p.approval = 'pending' AS pending, \
             COALESCE(u.name, '') AS author \
             FROM posts p LEFT JOIN users u ON u.id = p.created_by WHERE p.id = $1",
            vec![post.into()],
        ))
        .await?;
    let Some(p) = found else { return Ok(()) };
    // A request only counts while the post still waits (as `post_mail::queue_awaiting` does).
    if decided.is_none() && !p.try_get::<bool>("", "pending")? {
        return Ok(());
    }
    let team: Uuid = p.try_get("", "team_id")?;
    let number: i64 = p.try_get("", "number")?;
    let platform: String = p.try_get("", "platform")?;
    let author: String = p.try_get("", "author")?;
    // The round: a request while the post already waits stays in it, one after a decision opens
    // the next; a decision closes it.
    let round: i32 = db
        .query_one_raw(sql(
            "INSERT INTO chat_approval_rounds (post_id, round, waiting) VALUES ($1, 1, $2) \
             ON CONFLICT (post_id) DO UPDATE SET waiting = $2, \
               round = chat_approval_rounds.round \
                 + CASE WHEN $2 AND NOT chat_approval_rounds.waiting THEN 1 ELSE 0 END \
             RETURNING round",
            vec![post.into(), decided.is_none().into()],
        ))
        .await?
        .map(|r| r.try_get("", "round"))
        .transpose()?
        .unwrap_or(1);
    let (event, key, lean, full) = match decided {
        None => (
            "approval_requested",
            format!("awaiting:{post}:{round}"),
            json!({"post_number": number, "platform": platform, "by": author}),
            None,
        ),
        Some((approved, by, note)) => {
            let by = match by {
                Some(id) => db
                    .query_one_raw(sql("SELECT name FROM users WHERE id = $1", vec![id.into()]))
                    .await?
                    .map(|r| r.try_get::<String>("", "name"))
                    .transpose()?
                    .unwrap_or_default(),
                None => String::new(),
            };
            let lean = json!({"post_number": number, "platform": platform, "by": by,
                "approved": approved});
            let full = note.map(|n| {
                json!({"post_number": number, "platform": platform,
                "by": by, "approved": approved, "note": n})
            });
            (
                "approval_decided",
                format!("decision:{post}:{round}:{approved}"),
                lean,
                full,
            )
        }
    };
    queue(db, team, event, &key, lean, full).await
}

/// What the client did on a review link.
#[derive(Clone, Copy, Debug)]
enum Said {
    Answer(Uuid),
    Comment(Uuid),
}

/// Queues a `review_answered` event for a client's answer on a review link.
pub async fn queue_review_answer(db: &impl ConnectionTrait, decision: Uuid) {
    queue_review(db, Said::Answer(decision)).await;
}

/// Queues a `review_answered` event for a client's comment, whose `decision` is `comment`.
pub async fn queue_review_comment(db: &impl ConnectionTrait, message: Uuid) {
    queue_review(db, Said::Comment(message)).await;
}

/// The link's token never enters the payload, and the client's comment goes only to channels
/// with snippets on.
///
/// A chat failure must never break an answer: it runs in a savepoint (when the caller is in a
/// transaction), and an error is logged and dropped.
async fn queue_review(db: &impl ConnectionTrait, said: Said) {
    let done = match db.savepoint().await {
        Some(sp) => {
            let done = try_queue_review(&sp, said).await;
            let ended = if done.is_ok() {
                sp.commit().await
            } else {
                sp.rollback().await
            };
            done.and(ended)
        }
        None => try_queue_review(db, said).await,
    };
    if let Err(e) = &done {
        tracing::warn!(error = %e, ?said, "review chat alert not queued");
    }
}

async fn try_queue_review(db: &impl ConnectionTrait, said: Said) -> Result<(), DbErr> {
    let (query, id) = match said {
        Said::Answer(id) => (
            "SELECT l.team_id, l.id AS link_id, l.name AS link, d.decision, d.comment, \
             p.number, p.platform FROM review_decisions d JOIN review_links l ON l.id = d.link_id \
             JOIN posts p ON p.id = d.post_id WHERE d.id = $1",
            id,
        ),
        Said::Comment(id) => (
            "SELECT l.team_id, l.id AS link_id, l.name AS link, 'comment' AS decision, \
             m.body AS comment, p.number, p.platform FROM review_messages m \
             JOIN review_links l ON l.id = m.link_id JOIN review_items i ON i.id = m.item_id \
             JOIN posts p ON p.id = i.post_id WHERE m.id = $1",
            id,
        ),
    };
    let found = db.query_one_raw(sql(query, vec![id.into()])).await?;
    let Some(r) = found else { return Ok(()) };
    let team: Uuid = r.try_get("", "team_id")?;
    let link_id: Uuid = r.try_get("", "link_id")?;
    let link: String = r.try_get("", "link")?;
    let kind: String = r.try_get("", "decision")?;
    let comment: Option<String> = r.try_get("", "comment")?;
    let number: i64 = r.try_get("", "number")?;
    let platform: String = r.try_get("", "platform")?;
    let lean = json!({
        "post_number": number,
        "platform": platform,
        "link": link,
        "link_id": link_id,
        "decision": kind,
    });
    let full = comment.filter(|c| !c.is_empty()).map(|c| {
        json!({
            "post_number": number,
            "platform": platform,
            "link": link,
            "link_id": link_id,
            "decision": kind,
            "comment": c,
        })
    });
    queue(
        db,
        team,
        "review_answered",
        &format!("review:{id}"),
        lean,
        full,
    )
    .await
}

/// What a message says, before it is dressed for a platform.
struct Message {
    title: String,
    lines: Vec<String>,
    link: String,
    team: String,
    /// Slack and Discord both show a bar of this colour.
    color: u32,
}

const RED: u32 = 0xdc2626;
const GREEN: u32 = 0x16a34a;
const AMBER: u32 = 0xd97706;
const BLUE: u32 = 0x2563eb;

/// `text` as one line of at most `max` characters, tokens and handles removed.
fn short(text: &str, max: usize) -> String {
    let one = clean(&text.split_whitespace().collect::<Vec<_>>().join(" "));
    if one.chars().count() <= max {
        one
    } else {
        format!("{}…", one.chars().take(max).collect::<String>().trim_end())
    }
}

fn text<'a>(p: &'a Json, key: &str) -> &'a str {
    p[key].as_str().unwrap_or_default()
}

fn message(p: &Json, web: &str) -> Message {
    let code = text(p, "code");
    let team = short(text(p, "team"), SNIPPET);
    let number = p["post_number"].as_i64().unwrap_or_default();
    let post_link = format!("{web}/t/{code}/posts/{number}");
    let platform = label(text(p, "platform")).to_owned();
    let by = short(text(p, "by"), SNIPPET);
    let (title, lines, link, color) = match text(p, "event") {
        "post_failed" => {
            let reasons = text(p, "error")
                .split("; ")
                .map(|r| r.split_once(": ").map_or(r, |(_, why)| why))
                .map(|r| short(r, REASON))
                .filter(|r| !r.is_empty())
                .take(1)
                .collect::<Vec<_>>();
            (
                format!("Post #{number} failed on {platform}"),
                if reasons.is_empty() {
                    vec!["Open the post to see why.".to_owned()]
                } else {
                    reasons
                },
                post_link,
                RED,
            )
        }
        "post_published" => (
            format!("Post #{number} published on {platform}"),
            vec![],
            post_link,
            GREEN,
        ),
        "approval_requested" => (
            format!("Post #{number} is waiting for approval"),
            if by.is_empty() {
                vec![]
            } else {
                vec![format!("Asked by {by}")]
            },
            post_link,
            AMBER,
        ),
        "approval_decided" => {
            let approved = p["approved"].as_bool().unwrap_or(false);
            let mut lines = Vec::new();
            if !by.is_empty() {
                lines.push(format!("By {by}"));
            }
            if let Some(n) = p["note"].as_str() {
                lines.push(short(n, REASON));
            }
            (
                if approved {
                    format!("Post #{number} approved")
                } else {
                    format!("Changes requested on post #{number}")
                },
                lines,
                post_link,
                if approved { GREEN } else { AMBER },
            )
        }
        "account_reconnect" => {
            let account = short(text(p, "account"), SNIPPET);
            let who = if account.is_empty() {
                String::new()
            } else {
                format!(" ({account})")
            };
            let line = match p["ends"].as_str() {
                Some(end) => format!("The {platform} account{who} stops working on {end}."),
                None => format!(
                    "The {platform} account{who} no longer works. Posts to it fail until you reconnect."
                ),
            };
            (
                format!("Reconnect your {platform} account"),
                vec![line],
                format!("{web}/app/connections"),
                AMBER,
            )
        }
        "review_answered" => {
            let decision = text(p, "decision");
            let link = short(text(p, "link"), SNIPPET);
            let mut lines = Vec::new();
            if !link.is_empty() {
                lines.push(format!("Review link: {link}"));
            }
            if let Some(comment) = p["comment"].as_str() {
                lines.push(short(comment, REASON));
            }
            (
                match decision {
                    "approved" => format!("Client approved post #{number} on {platform}"),
                    "comment" => format!("Client commented on post #{number} on {platform}"),
                    _ => format!("Client requested changes to post #{number} on {platform}"),
                },
                lines,
                // A comment is answered where the conversation is, on the Client review page.
                if decision == "comment" {
                    format!("{web}/t/{code}/review?link={}", text(p, "link_id"))
                } else {
                    post_link
                },
                match decision {
                    "approved" => GREEN,
                    "comment" => BLUE,
                    _ => AMBER,
                },
            )
        }
        "inbox_digest" => {
            let total = p["count"].as_i64().unwrap_or_default();
            let unassigned = p["unassigned"].as_i64().unwrap_or_default();
            let mut lines = vec![format!("{unassigned} assigned to nobody.")];
            for item in p["items"].as_array().into_iter().flatten() {
                lines.push(format!(
                    "{}: {}",
                    label(text(item, "platform")),
                    short(text(item, "text"), SNIPPET)
                ));
            }
            (
                format!(
                    "{total} comment{} and mention{} waiting for an answer",
                    if total == 1 { "" } else { "s" },
                    if total == 1 { "" } else { "s" },
                ),
                lines,
                format!("{web}/t/{code}/comments?answer=unanswered"),
                BLUE,
            )
        }
        _ => (
            "SocialReins connected".to_owned(),
            vec!["This channel will get the alerts you picked.".to_owned()],
            web.to_owned(),
            BLUE,
        ),
    };
    Message {
        title,
        lines,
        link,
        team,
        color,
    }
}

/// The message a channel gets when it is connected or tested.
pub fn test_payload() -> Json {
    json!({"event": "test"})
}

/// Telegram's HTML: the same three, and the quote for a link's address.
fn html_escape(s: &str) -> String {
    slack_escape(s).replace('"', "&quot;")
}

/// Slack escapes `&`, `<` and `>` (so no `<!channel>` or link can be smuggled in).
fn slack_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The JSON a channel of `kind` is sent for `payload`.
pub fn body(kind: &str, payload: &Json, web: &str) -> Json {
    let m = message(payload, web);
    let footer = if m.team.is_empty() {
        "SocialReins".to_owned()
    } else {
        format!("SocialReins · {}", m.team)
    };
    if kind == "telegram" {
        let mut main = format!(
            "<b><a href=\"{}\">{}</a></b>",
            html_escape(&m.link),
            html_escape(&m.title)
        );
        for l in m.lines.iter().chain([&footer]) {
            main.push('\n');
            main.push_str(&html_escape(l));
        }
        json!({
            "text": main,
            "parse_mode": "HTML",
            "link_preview_options": {"is_disabled": true},
        })
    } else if kind == "slack" {
        let mut main = format!("*<{}|{}>*", m.link, slack_escape(&m.title));
        for l in &m.lines {
            main.push('\n');
            main.push_str(&slack_escape(l));
        }
        json!({
            "text": slack_escape(&m.title),
            "attachments": [{"color": format!("#{:06x}", m.color), "blocks": [
                {"type": "section", "text": {"type": "mrkdwn", "text": main}},
                {"type": "context", "elements": [
                    {"type": "mrkdwn", "text": slack_escape(&footer)}]},
            ]}],
        })
    } else {
        json!({
            "embeds": [{
                "title": m.title,
                "url": m.link,
                "description": m.lines.join("\n"),
                "color": m.color,
                "footer": {"text": footer},
            }],
            "allowed_mentions": {"parse": []},
        })
    }
}

/// Sends the due deliveries: the oldest due one of each channel (a chat service rate limits a
/// webhook, and a broken channel must not fill the batch and starve the others), channels at
/// once. An `is_gone` answer means the webhook is gone: the channel is marked dead and what waited
/// for it dropped. A `429` waits for `Retry-After` without spending an attempt (for a day, then
/// it counts). Run by `webhooks::tick`, under its lock.
pub async fn tick(app: &AppState) -> Result<(), DbErr> {
    app.within(tick_in_scope(app)).await
}

async fn tick_in_scope(app: &AppState) -> Result<(), DbErr> {
    let due = app
        .db
        .query_all_raw(sql(
            "SELECT * FROM (SELECT d.id, d.channel_id, d.payload, d.attempts, c.kind, c.url, \
               d.next_attempt_at, d.created_at, \
               d.created_at > now() - interval '1 day' AS fresh, \
               row_number() OVER (PARTITION BY d.channel_id \
                 ORDER BY d.next_attempt_at, d.created_at, d.id) AS rn \
             FROM chat_deliveries d JOIN chat_channels c ON c.id = d.channel_id \
             WHERE c.dead_at IS NULL AND d.delivered_at IS NULL AND d.attempts < $1 \
               AND d.next_attempt_at <= now()) due \
             WHERE rn = 1 ORDER BY next_attempt_at, created_at, id LIMIT $2",
            vec![webhooks::MAX_ATTEMPTS.into(), BATCH.into()],
        ))
        .await?;
    let mut runs = Vec::new();
    for r in due {
        let id: Uuid = r.try_get("", "id")?;
        let channel: Uuid = r.try_get("", "channel_id")?;
        let payload: Json = r.try_get("", "payload")?;
        let attempts: i32 = r.try_get("", "attempts")?;
        let kind: String = r.try_get("", "kind")?;
        let sealed: Vec<u8> = r.try_get("", "url")?;
        let fresh: bool = r.try_get("", "fresh")?;
        let app = app.clone();
        runs.push(crate::http::task::spawn(async move {
            let url = app
                .cipher
                .decrypt(&sealed)
                .and_then(|b| String::from_utf8(b).ok());
            let sent = match url {
                Some(u) => {
                    let body = body(&kind, &payload, &app.site.web_url).to_string();
                    app.webhooks.post_chat(&kind, &u, body).await
                }
                None => Err("secret_unreadable"),
            };
            let done = match sent {
                Ok(r) if is_gone(&kind, r.status) => gone(&app, channel).await,
                Ok(r) if r.status == 429 && fresh => wait(&app, id, r.retry_after).await,
                other => {
                    let code = other.map(|r| r.status);
                    webhooks::record(&app, "chat_deliveries", id, attempts + 1, code).await
                }
            };
            if let Err(e) = done {
                tracing::error!(error = %e, delivery = %id, "chat outcome not saved");
            }
        }));
    }
    for run in runs {
        let _ = run.await;
    }
    Ok(())
}

/// The platform says the webhook does not exist: stop sending to it and drop what waits.
async fn gone(app: &AppState, channel: Uuid) -> Result<(), DbErr> {
    tracing::warn!(%channel, "chat webhook is gone: channel marked as needing a reconnect");
    app.db
        .execute_raw(sql(
            "WITH dead AS (UPDATE chat_channels SET dead_at = now() WHERE id = $1) \
             DELETE FROM chat_deliveries WHERE channel_id = $1 AND delivered_at IS NULL",
            vec![channel.into()],
        ))
        .await
        .map(|_| ())
}

/// A 429: try again after `Retry-After` (a minute without one, at most an hour), no attempt used.
async fn wait(app: &AppState, id: Uuid, retry_after: Option<u64>) -> Result<(), DbErr> {
    let secs = retry_after.unwrap_or(60).clamp(1, 3600) as i64;
    app.db
        .execute_raw(sql(
            "UPDATE chat_deliveries SET last_status = 429, last_error = 'rate_limited', \
             next_attempt_at = now() + make_interval(secs => $2) WHERE id = $1",
            vec![id.into(), secs.into()],
        ))
        .await
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEB: &str = "https://app.example.com";

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn only_the_platforms_own_hosts() {
        let ok = [
            ("slack", "https://hooks.slack.com/services/T0/B0/abcdWXYZ"),
            ("discord", "https://discord.com/api/webhooks/1/abc"),
            ("discord", "https://canary.discord.com/api/webhooks/1/abc"),
        ];
        for (k, u) in ok {
            assert!(host_ok(k, &url(u)), "{u}");
        }
        for (k, u) in [
            ("slack", "https://example.com/services/T0/B0/x"),
            ("slack", "https://hooks.slack.com.evil.test/services/T/B/x"),
            ("slack", "https://hooks.slack.com/other"),
            ("discord", "https://discord.com/other"),
            ("discord", "https://evil.test/api/webhooks/1/abc"),
            ("slack", "https://discord.com/api/webhooks/1/abc"),
            ("teams", "https://hooks.slack.com/services/T0/B0/x"),
        ] {
            assert!(!host_ok(k, &url(u)), "{u}");
        }
        assert_eq!(
            last4(&url("https://hooks.slack.com/services/T0/B0/abcdWXYZ")),
            "WXYZ"
        );
    }

    #[test]
    fn telegram_takes_a_bot_s_send_message_address_with_one_chat() {
        let token = format!("123456:{}WXYZ", "a".repeat(31));
        let at = |rest: &str| url(&format!("https://api.telegram.org/bot{token}/{rest}"));
        for chat in ["-1001234567890", "42", "@acme_alerts"] {
            assert!(
                host_ok("telegram", &at(&format!("sendMessage?chat_id={chat}"))),
                "{chat}"
            );
        }
        for bad in [
            "sendMessage",
            "sendMessage?chat_id=",
            "sendMessage?chat_id=a%20b",
            "sendMessage?chat_id=1&text=hi",
            "deleteWebhook?chat_id=1",
            "x/../getMe?chat_id=1",
        ] {
            assert!(!host_ok("telegram", &at(bad)), "{bad}");
        }
        assert!(!host_ok(
            "telegram",
            &url("https://api.telegram.org/bot1:short/sendMessage?chat_id=1")
        ));
        assert!(!host_ok(
            "telegram",
            &url(&format!(
                "https://evil.test/bot{token}/sendMessage?chat_id=1"
            ))
        ));
        assert_eq!(last4(&at("sendMessage?chat_id=1")), "WXYZ");

        let (to, sent) = telegram_request(at("sendMessage?chat_id=-100"), r#"{"text":"a"}"#.into());
        assert_eq!(to.query(), None);
        assert_eq!(
            serde_json::from_str::<Json>(&sent).unwrap(),
            json!({"text": "a", "chat_id": "-100"})
        );
    }

    #[test]
    fn telegram_message_is_escaped_html_and_a_blocked_bot_is_gone() {
        let p = json!({"event": "post_failed", "team": "A<b>", "code": "acme",
            "post_number": 12, "platform": "x", "error": "X: rate <limit> & more"});
        let b = body("telegram", &p, WEB);
        let text = b["text"].as_str().unwrap();
        assert!(
            text.starts_with("<b><a href=\"https://app.example.com/t/acme/posts/12\">Post #12 failed on X</a></b>\n"),
            "{text}"
        );
        assert!(text.contains("rate &lt;limit&gt; &amp; more"), "{text}");
        assert!(text.ends_with("SocialReins · A&lt;b&gt;"), "{text}");
        assert_eq!(b["parse_mode"], "HTML");
        assert!(is_gone("telegram", 401) && is_gone("telegram", 403) && is_gone("slack", 404));
        assert!(!is_gone("slack", 403) && !is_gone("telegram", 400));
    }

    #[test]
    fn slack_message_is_escaped_and_linked() {
        let p = json!({"event": "post_failed", "team": "Acme <!channel>", "code": "acme",
            "post_number": 12, "platform": "x", "error": "X: <!everyone> rate & limit"});
        let b = body("slack", &p, WEB);
        let s = b.to_string();
        assert!(
            s.contains("<https://app.example.com/t/acme/posts/12|Post #12 failed on X>"),
            "{s}"
        );
        assert!(!s.contains("<!"), "{s}");
        assert!(s.contains("&amp;"), "{s}");
        assert_eq!(b["attachments"][0]["blocks"][0]["type"], "section");
    }

    #[test]
    fn discord_message_is_an_embed_that_pings_nobody() {
        let p = json!({"event": "approval_requested", "team": "Acme", "code": "acme",
            "post_number": 3, "platform": "bluesky", "by": "Sam"});
        let b = body("discord", &p, WEB);
        assert_eq!(b["allowed_mentions"]["parse"], json!([]));
        let e = &b["embeds"][0];
        assert_eq!(e["title"], "Post #3 is waiting for approval");
        assert_eq!(e["url"], "https://app.example.com/t/acme/posts/3");
        assert_eq!(e["description"], "Asked by Sam");
        assert_eq!(e["footer"]["text"], "SocialReins · Acme");
    }

    #[test]
    fn errors_and_snippets_lose_tokens_links_and_handles() {
        // Built in pieces so a secret scanner does not mistake the fake for a real one.
        let secret = format!("{}-1234567890-abcdefghijkl", "xoxb");
        let secret = secret.as_str();
        let p = json!({"event": "post_failed", "team": "T", "code": "t", "post_number": 1,
            "platform": "x", "error": format!("X: Bearer {secret} refused for @sam at https://u:p@api.x.com/2/tweets?access_token=zzz")});
        let s = body("discord", &p, WEB).to_string();
        for leak in [secret, "@sam", "u:p", "access_token", "zzz"] {
            assert!(!s.contains(leak), "{leak} in {s}");
        }
        let long = "word ".repeat(100);
        assert!(short(&long, SNIPPET).chars().count() <= SNIPPET + 1);
    }

    #[test]
    fn digest_lists_snippets_only_when_the_payload_has_them() {
        let lean = json!({"event": "inbox_digest", "team": "Acme", "code": "acme",
            "count": 4, "unassigned": 2});
        let mut full = lean.clone();
        full["items"] = json!([{"platform": "facebook", "text": "Where is my order?"}]);
        let a = body("slack", &lean, WEB).to_string();
        let b = body("slack", &full, WEB).to_string();
        assert!(
            a.contains("4 comments and mentions waiting") && !a.contains("my order"),
            "{a}"
        );
        assert!(b.contains("Facebook: Where is my order?"), "{b}");
        assert!(a.contains("/t/acme/comments?answer=unanswered"));
    }

    #[test]
    fn decisions_show_the_note_only_when_given() {
        let mut p = json!({"event": "approval_decided", "team": "Acme", "code": "acme",
            "post_number": 8, "platform": "x", "by": "Kim", "approved": false});
        assert!(!body("discord", &p, WEB).to_string().contains("shorter"));
        p["note"] = json!("make it shorter");
        let b = body("discord", &p, WEB);
        assert_eq!(b["embeds"][0]["title"], "Changes requested on post #8");
        assert!(b.to_string().contains("make it shorter"));
    }

    #[test]
    fn the_test_message_says_connected() {
        for kind in ["slack", "discord", "telegram"] {
            assert!(body(kind, &test_payload(), WEB)
                .to_string()
                .contains("SocialReins connected"));
        }
    }

    #[test]
    fn a_review_answer_names_the_link_and_decision_and_keeps_the_comment_with_snippets() {
        let lean = json!({"event": "review_answered", "team": "Acme", "code": "acme",
            "post_number": 4, "platform": "bluesky", "link": "June", "decision": "changes"});
        let mut full = lean.clone();
        full["comment"] = json!("Move the date to Friday");
        let a = body("slack", &lean, WEB).to_string();
        let b = body("slack", &full, WEB).to_string();
        assert!(
            a.contains("Client requested changes to post #4 on Bluesky"),
            "{a}"
        );
        assert!(a.contains("Review link: June"), "{a}");
        assert!(!a.contains("Friday"), "{a}");
        assert!(b.contains("Move the date to Friday"), "{b}");
        let approved = json!({"event": "review_answered", "team": "Acme", "code": "acme",
            "post_number": 4, "platform": "x", "link": "Launch", "decision": "approved"});
        assert!(body("discord", &approved, WEB)
            .to_string()
            .contains("Client approved post #4 on X"));
        let comment = json!({"event": "review_answered", "team": "Acme", "code": "acme",
            "post_number": 4, "platform": "x", "link": "Launch", "link_id": "l1",
            "decision": "comment"});
        let said = body("slack", &comment, WEB).to_string();
        assert!(said.contains("Client commented on post #4 on X"), "{said}");
        assert!(said.contains("/t/acme/review?link=l1"), "{said}");
    }

    #[test]
    fn every_event_has_a_message() {
        for e in EVENTS {
            let m = message(
                &json!({"event": e, "code": "c", "post_number": 1, "count": 1}),
                WEB,
            );
            assert_ne!(m.title, "SocialReins connected", "{e}");
        }
    }
}

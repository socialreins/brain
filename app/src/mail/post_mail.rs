//! Mail about posts that did not go out: a post that settled as failed or partly
//! failed, that went back to draft for being over an hour late, or whose repeat stopped because
//! its next copy could not be made. Whatever decides that queues a
//! notice (`queue`) in its own transaction; the publish round sends what is queued (`send_due`)
//! in the background, never inside a transaction. Each notice mails the post's author and the
//! team's owners once, at most `PER_DAY` notices a team a day; the rest are only logged. A notice
//! whose mail failed for every recipient (the mail provider is down) goes back and is tried again,
//! `RETRIES` times at growing waits (`send_one`).
//!
//! Approvals mail through the same notices: a member's save that waits for approval tells the
//! team's owners and admins (`queue_awaiting`), and a decision tells the post's author
//! (`queue_decision`). One row per post and kind, made new each round: saving again while it
//! still waits, or deciding again, sends nothing new, but a request after a decision, or a
//! decision after a new request, is mailed again.
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, Value};
use uuid::Uuid;

use crate::state::AppState;

use crate::services::{in_flight, rate_limit};

/// Notices a team is mailed a day.
pub const PER_DAY: i64 = 10;

/// How many more times a notice is tried after a round where no recipient got it.
pub const RETRIES: i32 = 5;

/// Why a post is mailed about.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Every account failed.
    Failed,
    /// Out on some accounts, failed on others.
    Partial,
    /// Over an hour late, back to draft.
    Late,
    /// Its repeat rule could not make the next copy, so the series stopped.
    RepeatEnded,
    /// A member saved it into a state that waits for an owner or admin's approval.
    Awaiting,
    /// An owner or admin approved it.
    Approved,
    /// An owner or admin asked for changes.
    Rejected,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Failed => "failed",
            Kind::Partial => "partial",
            Kind::Late => "late",
            Kind::RepeatEnded => "repeat_ended",
            Kind::Awaiting => "awaiting_approval",
            Kind::Approved => "approved",
            Kind::Rejected => "rejected",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        [
            Kind::Failed,
            Kind::Partial,
            Kind::Late,
            Kind::RepeatEnded,
            Kind::Awaiting,
            Kind::Approved,
            Kind::Rejected,
        ]
        .into_iter()
        .find(|k| k.as_str() == s)
    }
}

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// Queues a notice about `post`, in the caller's transaction. One per post, kind and attempt: a
/// post that fails again after a retry is not mailed twice, but one scheduled again (its time is
/// later than the old notice) and failing or late again is mailed again, the old notice made new.
pub async fn queue(db: &impl ConnectionTrait, post: Uuid, kind: Kind) -> Result<(), DbErr> {
    let stmt = sql(
        "INSERT INTO post_notices (post_id, team_id, kind) \
         SELECT id, team_id, $2 FROM posts WHERE id = $1 \
         ON CONFLICT (post_id, kind) DO UPDATE SET created_at = now(), sent_at = NULL, \
           tries = 0, retry_at = NULL \
         WHERE post_notices.created_at < (SELECT scheduled_at FROM posts WHERE id = $1)",
        vec![post.into(), kind.as_str().into()],
    );
    db.execute_raw(stmt).await.map(|_| ())
}

/// Queues the notice that `post` waits for an owner or admin's approval, in the caller's
/// transaction. One per round: a save of the same post while it still waits sends nothing new,
/// one after a decision asks again.
pub async fn queue_awaiting(db: &impl ConnectionTrait, post: Uuid) -> Result<(), DbErr> {
    let stmt = sql(
        // `clock_timestamp()`, read under the post's row lock, so requests and decisions sort in
        // the order they were made.
        "INSERT INTO post_notices (post_id, team_id, kind, created_at) \
         SELECT id, team_id, $2, clock_timestamp() FROM posts \
         WHERE id = $1 AND approval = 'pending' \
         ON CONFLICT (post_id, kind) DO UPDATE SET created_at = EXCLUDED.created_at, \
           sent_at = NULL, tries = 0, retry_at = NULL \
         WHERE EXISTS (SELECT 1 FROM post_notices d WHERE d.post_id = post_notices.post_id \
           AND d.kind IN ('approved', 'rejected') AND d.created_at >= post_notices.created_at)",
        vec![post.into(), Kind::Awaiting.as_str().into()],
    );
    db.execute_raw(stmt).await?;
    crate::services::chat::queue_approval(db, post, None).await;
    Ok(())
}

/// Ends the approval request of each of `posts` without a decision to mail (a manager's own save
/// approved it, or it went back to draft late), so the next request is mailed again.
pub async fn request_over(db: &impl ConnectionTrait, posts: &[Uuid]) -> Result<(), DbErr> {
    let stmt = sql(
        "DELETE FROM post_notices WHERE post_id = ANY($1) AND kind = $2",
        vec![posts.to_vec().into(), Kind::Awaiting.as_str().into()],
    );
    db.execute_raw(stmt).await.map(|_| ())
}

/// Queues the notice of a decision (`approve`, else changes requested), with the note and who
/// decided, in the caller's transaction. One per round and decision: deciding again sends
/// nothing new until the post was sent for approval again.
pub async fn queue_decision(
    db: &impl ConnectionTrait,
    post: Uuid,
    approve: bool,
    note: Option<&str>,
    by: Option<Uuid>,
) -> Result<(), DbErr> {
    let kind = if approve {
        Kind::Approved
    } else {
        Kind::Rejected
    };
    let stmt = sql(
        "INSERT INTO post_notices (post_id, team_id, kind, note, decided_by, created_at) \
         SELECT id, team_id, $2, $3, $4, clock_timestamp() FROM posts WHERE id = $1 \
         ON CONFLICT (post_id, kind) DO UPDATE SET created_at = EXCLUDED.created_at, \
           sent_at = NULL, tries = 0, retry_at = NULL, note = EXCLUDED.note, \
           decided_by = EXCLUDED.decided_by \
         WHERE EXISTS (SELECT 1 FROM post_notices a WHERE a.post_id = post_notices.post_id \
           AND a.kind = 'awaiting_approval' AND a.created_at > post_notices.created_at)",
        vec![
            post.into(),
            kind.as_str().into(),
            note.map(str::to_owned).into(),
            by.into(),
        ],
    );
    db.execute_raw(stmt).await?;
    crate::services::chat::queue_approval(db, post, Some((approve, by, note))).await;
    Ok(())
}

/// Claims the notices not sent yet (each by one instance, `sent_at` first) and mails them, one
/// at a time. A notice is not mailed twice to anyone who got it; one that reached nobody because
/// the mail provider failed is put back (`send_one`). Other errors are logged and the notice is lost.
pub async fn send_due(app: &AppState) {
    let Some(_held) = in_flight::begin() else {
        return;
    };
    let claim = sql(
        "UPDATE post_notices SET sent_at = now() WHERE (post_id, kind) IN ( \
           SELECT post_id, kind FROM post_notices WHERE sent_at IS NULL \
           AND (retry_at IS NULL OR retry_at <= now()) \
           ORDER BY created_at LIMIT 50 FOR UPDATE SKIP LOCKED) \
         RETURNING post_id, team_id, kind, tries, sent_at, note, decided_by",
        vec![],
    );
    let rows = match app.db.query_all_raw(claim).await {
        Ok(rows) => rows,
        Err(e) => return tracing::warn!(error = %e, "post notices not claimed"),
    };
    for row in rows {
        let got = (|| {
            let post: Uuid = row.try_get("", "post_id")?;
            let team: Uuid = row.try_get("", "team_id")?;
            let kind: String = row.try_get("", "kind")?;
            let tries: i32 = row.try_get("", "tries")?;
            let claimed: chrono::DateTime<chrono::Utc> = row.try_get("", "sent_at")?;
            let note: Option<String> = row.try_get("", "note")?;
            let decided_by: Option<Uuid> = row.try_get("", "decided_by")?;
            Ok::<_, DbErr>((post, team, kind, (tries, claimed), note, decided_by))
        })();
        let Ok((post, team, kind, (tries, claimed), note, decided_by)) = got else {
            continue;
        };
        // Shutdown started: the next instance mails the rest. Only this round's claim is undone.
        if in_flight::stopping() {
            let back = sql(
                "UPDATE post_notices SET sent_at = NULL \
                 WHERE post_id = $1 AND kind = $2 AND sent_at = $3",
                vec![post.into(), kind.into(), claimed.into()],
            );
            if let Err(e) = app.db.execute_raw(back).await {
                tracing::warn!(error = %e, %post, "post notice not handed back");
            }
            continue;
        }
        let Some(kind) = Kind::parse(&kind) else {
            continue;
        };
        let queued = Queued {
            kind,
            tries,
            claimed,
            note,
            decided_by,
        };
        if let Err(e) = send_one(app, post, team, queued).await {
            tracing::warn!(error = %e, %post, "post notice not sent");
        }
    }
}

/// A claimed notice: what to say and what it was queued with.
struct Queued {
    kind: Kind,
    /// Rounds where nobody got it, so far.
    tries: i32,
    /// The claim this round made (`post_notices.sent_at`) to give back only this one.
    claimed: chrono::DateTime<chrono::Utc>,
    /// A decision's note, as it was when decided.
    note: Option<String>,
    /// The owner or admin who decided, whom a decision does not mail.
    decided_by: Option<Uuid>,
}

async fn send_one(app: &AppState, post: Uuid, team: Uuid, queued: Queued) -> Result<(), DbErr> {
    let Queued {
        kind,
        tries,
        claimed,
        note,
        decided_by,
    } = queued;
    let cap = [(format!("post-mail:team:{team}"), PER_DAY)];
    let Some(hit) = rate_limit::daily_reserve(&app.db, &cap).await? else {
        tracing::info!(%post, %team, "post notice over the team's daily cap: not mailed");
        return Ok(());
    };
    let found = app
        .db
        .query_one_raw(sql(
            "SELECT p.platform, p.body, p.error, p.scheduled_at, p.number, t.name AS team_name, \
             COALESCE(u.name, '') AS author, COALESCE(t.slug, t.code) AS code FROM posts p \
             JOIN teams t ON t.id = p.team_id LEFT JOIN users u ON u.id = p.created_by \
             WHERE p.id = $1",
            vec![post.into()],
        ))
        .await?;
    let Some(p) = found else {
        return Ok(());
    };
    let platform: String = p.try_get("", "platform")?;
    let body: String = p.try_get("", "body")?;
    let error: Option<String> = p.try_get("", "error")?;
    let code: String = p.try_get("", "code")?;
    let number: i64 = p.try_get("", "number")?;
    let team_name: String = p.try_get("", "team_name")?;
    let author: String = p.try_get("", "author")?;
    let to = recipients(app, post, team, kind, decided_by).await?;
    let link = format!("{}/t/{code}/posts/{number}", app.site.web_url);
    let (subject, text) = match kind {
        Kind::Awaiting => compose_awaiting(&team_name, &author, number, &body, &link),
        Kind::Approved | Kind::Rejected => compose_decision(
            kind == Kind::Approved,
            &platform,
            number,
            &body,
            note.as_deref(),
            &link,
        ),
        _ => compose(kind, &platform, &body, error.as_deref(), &link),
    };
    let (mut sent, mut failed, mut down) = (0, 0, true);
    for email in to {
        match app
            .within(crate::mail::send(
                &email,
                &subject,
                text.clone(),
                &app.site.web_url,
            ))
            .await
        {
            Ok(()) => sent += 1,
            Err(e) => {
                failed += 1;
                // A refused address or key will not be fixed by trying again.
                down &= crate::mail::transient(&e);
                tracing::warn!(error = %e, %post, "post notice mail not sent");
            }
        }
    }
    // Nobody got it and the mail provider is down (or slow): give the notice back and try again
    // in a while (5, 10, 15 ... minutes). If anyone got it, it is done: the rest would only get
    // it twice. Only the claim made by this round is given back (`sent_at`): a notice queued
    // again meanwhile and claimed by another round is theirs.
    if sent == 0 && failed > 0 && down {
        let back = sql(
            "UPDATE post_notices SET sent_at = NULL, tries = tries + 1, \
             retry_at = now() + make_interval(mins => 5 * ($4 + 1)) \
             WHERE post_id = $1 AND kind = $2 AND tries < $3 AND sent_at = $5",
            vec![
                post.into(),
                kind.as_str().into(),
                RETRIES.into(),
                tries.into(),
                claimed.into(),
            ],
        );
        if app.db.execute_raw(back).await?.rows_affected() == 1 {
            rate_limit::daily_refund(&app.db, &hit).await;
        }
    }
    Ok(())
}

/// Who a notice mails: the author and the owners for a failed, late or stopped post; the team's
/// owners and admins for one waiting for approval, never its author; the author alone for a
/// decision, never the owner or admin who made it. A member who left the team is not mailed.
async fn recipients(
    app: &AppState,
    post: Uuid,
    team: Uuid,
    kind: Kind,
    decided_by: Option<Uuid>,
) -> Result<Vec<String>, DbErr> {
    let stmt = match kind {
        Kind::Awaiting => sql(
            "SELECT DISTINCT u.email FROM team_user m JOIN users u ON u.id = m.user_id \
             WHERE m.team_id = $1 AND m.role IN ('owner', 'admin') \
             AND m.user_id IS DISTINCT FROM (SELECT created_by FROM posts WHERE id = $2) \
             ORDER BY u.email",
            vec![team.into(), post.into()],
        ),
        Kind::Approved | Kind::Rejected => sql(
            "SELECT u.email FROM team_user m JOIN users u ON u.id = m.user_id \
             WHERE m.team_id = $1 \
             AND m.user_id = (SELECT created_by FROM posts WHERE id = $2) \
             AND m.user_id IS DISTINCT FROM $3 ORDER BY u.email",
            vec![team.into(), post.into(), decided_by.into()],
        ),
        _ => sql(
            "SELECT DISTINCT u.email FROM team_user m JOIN users u ON u.id = m.user_id \
             WHERE m.team_id = $1 AND (m.role = 'owner' OR m.user_id = \
               (SELECT created_by FROM posts WHERE id = $2)) ORDER BY u.email",
            vec![team.into(), post.into()],
        ),
    };
    app.db
        .query_all_raw(stmt)
        .await?
        .iter()
        .map(|r| r.try_get("", "email"))
        .collect()
}

/// A post saved into a state that waits for an owner or admin: the team, who wrote it, its
/// number, the first line of its text and the link.
fn compose_awaiting(
    team: &str,
    author: &str,
    number: i64,
    body: &str,
    link: &str,
) -> (String, String) {
    let author = if author.is_empty() {
        "A member"
    } else {
        author
    };
    let snippet = one_line(body, 120);
    let quoted = if snippet.is_empty() {
        format!("Post #{number}.\n\n")
    } else {
        format!("Post #{number}: \"{snippet}\"\n\n")
    };
    (
        format!("A post in {team} is waiting for approval"),
        format!(
            "{author} saved a post in {team} that waits for an owner or admin to approve it \
             before it goes out.\n\n{quoted}Open the post:\n\n{link}\n"
        ),
    )
}

/// A decision on a post: the author hears it, with the reviewer's note when there is one.
fn compose_decision(
    approve: bool,
    platform: &str,
    number: i64,
    body: &str,
    note: Option<&str>,
    link: &str,
) -> (String, String) {
    let network = crate::jobs::expiry::label(platform);
    let snippet = one_line(body, 120);
    let quoted = if snippet.is_empty() {
        String::new()
    } else {
        format!("Post #{number}: \"{snippet}\"\n\n")
    };
    let note = note.map(|n| one_line(n, 500)).filter(|n| !n.is_empty());
    let note = note.map_or(String::new(), |n| format!("Note:\n\n{n}\n\n"));
    let (subject, lead) = if approve {
        (
            format!("Your {network} post was approved"),
            format!("Your {network} post was approved. It will go out at its scheduled time."),
        )
    } else {
        (
            format!("Changes requested on your {network} post"),
            format!(
                "An owner or admin asked for changes on your {network} post. It will not go \
                 out until it is approved."
            ),
        )
    };
    (
        subject,
        format!("{lead}\n\n{quoted}{note}Open the post:\n\n{link}\n"),
    )
}

/// The subject and text of a notice. `error` names each failed account and why (`publish::settle`),
/// or the late reason.
fn compose(
    kind: Kind,
    platform: &str,
    body: &str,
    error: Option<&str>,
    link: &str,
) -> (String, String) {
    let network = crate::jobs::expiry::label(platform);
    let snippet = one_line(body, 120);
    let quoted = if snippet.is_empty() {
        String::new()
    } else {
        format!("\"{snippet}\"\n\n")
    };
    // The post's own `error` is about its publish, not about the series.
    let error = error.filter(|_| kind != Kind::RepeatEnded);
    let why = error.unwrap_or("No reason was given.");
    // `settle` joins the accounts with "; ": one line each. Each starts with "- " and is one
    // line, so text from a platform or a post never reads as a link the mail makes a button of.
    let lines = why
        .split("; ")
        .take(10)
        .map(|l| format!("- {}", one_line(l, 300)))
        .collect::<Vec<_>>()
        .join("\n");
    // A target cut off mid-publish (a restart, a crash) is not known to have failed: it may have
    // posted. Saying "did not go out" would be wrong, and posting it again could post it twice.
    let unsure = error.is_some_and(|e| e.contains("Unknown, check the account"));
    let (subject, lead) = match kind {
        Kind::Failed if unsure => (
            format!("Check your {network} post"),
            format!(
                "Your {network} post may or may not have gone out: publishing was cut off. \
                 Look at the account before you post it again, so it is not posted twice."
            ),
        ),
        Kind::Partial if unsure => (
            format!("Check your {network} post"),
            format!(
                "Your {network} post went out on some accounts, and on others publishing was cut \
                 off, so it may or may not have gone out there. Look at those accounts before you \
                 post it again."
            ),
        ),
        Kind::Failed => (
            format!("Your {network} post failed"),
            format!("Your {network} post did not go out on any account."),
        ),
        Kind::Partial => (
            format!("Your {network} post partly failed"),
            format!("Your {network} post went out, but not on every account."),
        ),
        Kind::Late => (
            format!("Your {network} post was not posted"),
            format!(
                "Your {network} post was not posted: it was more than an hour late, so it went \
                 back to your drafts."
            ),
        ),
        Kind::RepeatEnded => (
            format!("Your repeating {network} post stopped repeating"),
            format!(
                "The next copy of your repeating {network} post could not be made, so the \
                 series stopped. Open the post and set it to repeat again."
            ),
        ),
        // Approval notices have their own wording and never reach here.
        Kind::Awaiting | Kind::Approved | Kind::Rejected => (String::new(), String::new()),
    };
    let lines = if kind == Kind::RepeatEnded {
        String::new()
    } else {
        format!("{lines}\n\n")
    };
    let text = format!("{lead}\n\n{quoted}{lines}Open the post:\n\n{link}\n");
    (subject, text)
}

/// `text` on one line, its whitespace collapsed, cut at `max` characters.
pub(crate) fn one_line(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(max) {
        Some((i, _)) => format!("{}...", &flat[..i]),
        None => flat,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_names_the_network_each_account_and_the_link() {
        let (subject, text) = compose(
            Kind::Partial,
            "bluesky",
            "Hello\n  world",
            Some("@a.test: Bluesky refused it (InvalidRequest).; @b.test: Timed out"),
            "https://app.test/t/abc234/posts/1",
        );
        assert_eq!(subject, "Your Bluesky post partly failed");
        assert!(text.contains("\"Hello world\""), "{text}");
        assert!(
            text.contains("- @a.test: Bluesky refused it (InvalidRequest).\n- @b.test: Timed out")
        );
        assert!(text.ends_with("https://app.test/t/abc234/posts/1\n"));
        // A link in a platform's message stays text.
        let (_, text) = compose(Kind::Failed, "x", "", Some("https://evil.test\nx"), "l");
        assert!(text.contains("\n- https://evil.test x\n"), "{text}");
        // A publish cut off mid-way is not "did not go out": it may have posted.
        let (subject, text) = compose(
            Kind::Failed,
            "threads",
            "Hi",
            Some(
                "@a: Unknown, check the account: publishing stopped midway and it may have posted.",
            ),
            "l",
        );
        assert_eq!(subject, "Check your Threads post");
        assert!(text.contains("may or may not have gone out"), "{text}");
        assert!(!text.contains("did not go out"), "{text}");
        let (subject, text) = compose(Kind::Late, "x", &"a".repeat(300), None, "l");
        assert_eq!(subject, "Your X post was not posted");
        assert!(text.contains(&format!("\"{}...\"", "a".repeat(120))));
        assert!(!text.contains("failed"));
        assert_eq!(Kind::parse("late"), Some(Kind::Late));
    }

    #[test]
    fn approval_notices_name_the_team_the_writer_and_the_link() {
        let (subject, text) = compose_awaiting(
            "Acme",
            "Rae",
            42,
            "Line one\nsecond",
            "https://app.test/t/abc/posts/42",
        );
        assert_eq!(subject, "A post in Acme is waiting for approval");
        assert!(text.contains("Rae saved a post in Acme"), "{text}");
        assert!(text.contains("Post #42: \"Line one second\""), "{text}");
        assert!(
            text.ends_with("https://app.test/t/abc/posts/42\n"),
            "{text}"
        );
        // A post with no text still names its number, and an unknown author is "A member".
        let (_, text) = compose_awaiting("Acme", "", 3, "  ", "l");
        assert!(text.contains("A member saved a post in Acme"), "{text}");
        assert!(text.contains("Post #3.\n\n"), "{text}");

        let (subject, text) = compose_decision(true, "bluesky", 7, "Hi", None, "l");
        assert_eq!(subject, "Your Bluesky post was approved");
        assert!(text.contains("Post #7: \"Hi\""), "{text}");
        assert!(!text.contains("Note:"), "{text}");

        let (subject, text) = compose_decision(false, "x", 8, "Hi", Some("Say less"), "l");
        assert_eq!(subject, "Changes requested on your X post");
        assert!(text.contains("Note:\n\nSay less\n\n"), "{text}");
        assert!(text.ends_with("l\n"), "{text}");
        assert_eq!(Kind::parse("awaiting_approval"), Some(Kind::Awaiting));
        assert_eq!(Kind::parse("rejected"), Some(Kind::Rejected));
    }
}

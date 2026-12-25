//! Mail when a client answers a review link or comments on a post of it. The answer's insert
//! queues one `review_notices` row (a comment's one `review_message_notices` row) in the same statement, so a mail provider that is down never fails the client's answer.
//! The scheduler mails what is queued (`send_due`), to whoever made the link and the team's
//! owners and admins. A notice whose mail reached nobody because the provider failed goes back
//! and is tried again, `RETRIES` times at growing waits, as other notices are.
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, Value};
use crate::services::rate_limit;
use crate::state::AppState;

/// Review answer notices a team is mailed a day, and comment notices apart from them, so a long
/// conversation never holds back an answer.
pub const PER_DAY: i64 = 30;

/// How many more times a notice is tried after a round where no recipient got it.
pub const RETRIES: i32 = 5;

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// What a notice is about; each kind has its own queue table of the same shape.
#[derive(Clone, Copy, PartialEq)]
enum About {
    Answer,
    Comment,
}

impl About {
    /// The queue table and its key.
    fn queue(self) -> (&'static str, &'static str) {
        match self {
            Self::Answer => ("review_notices", "decision_id"),
            Self::Comment => ("review_message_notices", "message_id"),
        }
    }

    /// The daily cap's name.
    fn cap(self) -> &'static str {
        match self {
            Self::Answer => "review-mail",
            Self::Comment => "review-comment-mail",
        }
    }

    /// What was said and where, for id `$1` of team `$2`.
    fn found(self) -> &'static str {
        match self {
            Self::Answer => {
                "SELECT d.decision, d.comment, p.platform, p.body, p.number, l.id AS link_id, \
                 l.name AS link_name, t.name AS team_name, COALESCE(t.slug, t.code) AS code \
                 FROM review_decisions d JOIN review_links l ON l.id = d.link_id \
                 JOIN posts p ON p.id = d.post_id JOIN teams t ON t.id = l.team_id \
                 WHERE d.id = $1 AND l.team_id = $2"
            }
            Self::Comment => {
                "SELECT 'comment' AS decision, m.body AS comment, p.platform, p.body, p.number, \
                 l.id AS link_id, l.name AS link_name, t.name AS team_name, \
                 COALESCE(t.slug, t.code) AS code \
                 FROM review_messages m JOIN review_links l ON l.id = m.link_id \
                 JOIN review_items i ON i.id = m.item_id JOIN posts p ON p.id = i.post_id \
                 JOIN teams t ON t.id = l.team_id WHERE m.id = $1 AND l.team_id = $2"
            }
        }
    }
}

/// Claims the answer and comment notices not sent yet (each by one instance, `sent_at` first) and mails
/// them, one at a time. A notice is not mailed twice; one that reached nobody because the mail
/// provider failed is put back (`send_one`). Other errors are logged and the notice is lost.
pub async fn send_due(app: &AppState) {
    // Shutdown waits for a round in progress, and none starts after it.
    let Some(_held) = crate::services::in_flight::begin() else {
        return;
    };
    for about in [About::Answer, About::Comment] {
        send_queue(app, about).await;
    }
}

async fn send_queue(app: &AppState, about: About) {
    let (table, key) = about.queue();
    let claim = sql(
        &format!(
            "UPDATE {table} SET sent_at = now() WHERE {key} IN ( \
               SELECT {key} FROM {table} WHERE sent_at IS NULL \
               AND (retry_at IS NULL OR retry_at <= now()) \
               ORDER BY created_at LIMIT 50 FOR UPDATE SKIP LOCKED) \
             RETURNING {key} AS id, team_id, tries, sent_at"
        ),
        vec![],
    );
    let rows = match app.db.query_all_raw(claim).await {
        Ok(rows) => rows,
        Err(e) => return tracing::warn!(error = %e, "review notices not claimed"),
    };
    for row in rows {
        let got = (|| {
            let id: Uuid = row.try_get("", "id")?;
            let team: Uuid = row.try_get("", "team_id")?;
            let tries: i32 = row.try_get("", "tries")?;
            let claimed: DateTime<Utc> = row.try_get("", "sent_at")?;
            Ok::<_, DbErr>((id, team, tries, claimed))
        })();
        let Ok((id, team, tries, claimed)) = got else {
            continue;
        };
        let queued = Queued {
            about,
            id,
            team,
            tries,
            claimed,
        };
        if let Err(e) = send_one(app, queued).await {
            tracing::warn!(error = %e, %id, "review notice not sent");
        }
    }
}

/// A claimed notice: which answer or comment it is about and the round's claim.
struct Queued {
    about: About,
    id: Uuid,
    team: Uuid,
    /// Rounds where nobody got it, so far.
    tries: i32,
    /// The claim this round made (`review_notices.sent_at`), to give back only this one.
    claimed: DateTime<Utc>,
}

async fn send_one(app: &AppState, queued: Queued) -> Result<(), DbErr> {
    let Queued {
        about,
        id,
        team,
        tries,
        claimed,
    } = queued;
    let cap = [(format!("{}:team:{team}", about.cap()), PER_DAY)];
    let Some(hit) = rate_limit::daily_reserve(&app.db, &cap).await? else {
        tracing::info!(%id, %team, "review notice over the team's daily cap: not mailed");
        return Ok(());
    };
    let found = app
        .db
        .query_one_raw(sql(about.found(), vec![id.into(), team.into()]))
        .await?;
    let Some(row) = found else {
        return Ok(());
    };
    let kind: String = row.try_get("", "decision")?;
    let comment: Option<String> = row.try_get("", "comment")?;
    let platform: String = row.try_get("", "platform")?;
    let body: String = row.try_get("", "body")?;
    let number: i64 = row.try_get("", "number")?;
    let link_id: Uuid = row.try_get("", "link_id")?;
    let link_name: String = row.try_get("", "link_name")?;
    let team_name: String = row.try_get("", "team_name")?;
    let code: String = row.try_get("", "code")?;
    let to = app
        .db
        .query_all_raw(sql(
            "SELECT DISTINCT u.email FROM review_links l \
             JOIN team_user m ON m.team_id = l.team_id JOIN users u ON u.id = m.user_id \
             WHERE l.id = $1 AND l.team_id = $2 \
             AND (m.user_id = l.created_by OR m.role IN ('owner', 'admin')) \
             ORDER BY u.email",
            vec![link_id.into(), team.into()],
        ))
        .await?
        .iter()
        .map(|r| r.try_get::<String>("", "email"))
        .collect::<Result<Vec<_>, _>>()?;
    // A comment is answered where the conversation is, on the Client review page.
    let link = match about {
        About::Answer => format!("{}/t/{code}/posts/{number}", app.site.web_url),
        About::Comment => format!("{}/t/{code}/review?link={link_id}", app.site.web_url),
    };
    let (subject, text) = compose(
        &kind,
        &platform,
        number,
        &body,
        comment.as_deref(),
        &link_name,
        &team_name,
        &link,
    );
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
                tracing::warn!(error = %e, %id, "review notice mail not sent");
            }
        }
    }
    // Nobody got it and the mail provider is down (or slow): give the notice back and try
    // again in a while (5, 10, 15 ... minutes). If anyone got it, it is done: the rest would
    // only get it twice. Only the claim made by this round is given back (`sent_at`).
    if sent == 0 && failed > 0 && down {
        let (table, key) = about.queue();
        let back = sql(
            &format!(
                "UPDATE {table} SET sent_at = NULL, tries = tries + 1, \
                 retry_at = now() + make_interval(mins => 5 * ($4 + 1)) \
                 WHERE {key} = $1 AND team_id = $2 AND tries < $3 AND sent_at = $5"
            ),
            vec![
                id.into(),
                team.into(),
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

/// The subject and text of an answer alert: the link and team, the post and network, what the
/// client said and the link to the post.
#[allow(clippy::too_many_arguments)]
fn compose(
    kind: &str,
    platform: &str,
    number: i64,
    body: &str,
    comment: Option<&str>,
    link_name: &str,
    team_name: &str,
    link: &str,
) -> (String, String) {
    let network = crate::jobs::expiry::label(platform);
    let (subject, verdict) = match kind {
        "approved" => (
            format!("Client approved post #{number} ({network})"),
            format!("They approved post #{number} ({network})."),
        ),
        "comment" => (
            format!("Client commented on post #{number} ({network})"),
            format!("They wrote about post #{number} ({network})."),
        ),
        _ => (
            format!("Client requested changes on post #{number} ({network})"),
            format!("They asked for changes to post #{number} ({network})."),
        ),
    };
    let (did, open) = if kind == "comment" {
        ("commented on", "Read it and reply")
    } else {
        ("answered", "Open the post")
    };
    let link_name = crate::mail::post_mail::one_line(link_name, 80);
    let team_name = crate::mail::post_mail::one_line(team_name, 100);
    let snippet = crate::mail::post_mail::one_line(body, 120);
    let quoted = if snippet.is_empty() {
        String::new()
    } else {
        format!("\"{snippet}\"\n\n")
    };
    let comment = comment
        .filter(|c| !c.trim().is_empty())
        .map_or_else(String::new, |c| {
            format!("Comment from the client:\n\n{c}\n\n")
        });
    (
        subject,
        format!(
            "Your client {did} the review link \"{link_name}\" for {team_name}.\n\n\
             {verdict}\n\n{quoted}{comment}{open}:\n\n{link}\n"
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_names_the_link_team_post_and_link() {
        let (subject, text) = compose(
            "approved",
            "bluesky",
            42,
            "Line one\nsecond",
            None,
            "June",
            "Acme",
            "https://app.test/t/abc/posts/42",
        );
        assert_eq!(subject, "Client approved post #42 (Bluesky)");
        assert!(text.contains("review link \"June\" for Acme."), "{text}");
        assert!(text.contains("They approved post #42 (Bluesky)."), "{text}");
        assert!(text.contains("\"Line one second\""), "{text}");
        assert!(!text.contains("Comment from the client"), "{text}");
        assert!(
            text.ends_with("https://app.test/t/abc/posts/42\n"),
            "{text}"
        );
    }

    #[test]
    fn changes_include_the_comment_and_a_blank_post_still_says_what_changed() {
        let (subject, text) = compose(
            "changes",
            "x",
            7,
            "  ",
            Some("Shorten the intro\nKeep the link"),
            "Launch",
            "Acme",
            "https://app.test/t/abc/posts/7",
        );
        assert_eq!(subject, "Client requested changes on post #7 (X)");
        assert!(
            text.contains("They asked for changes to post #7 (X)."),
            "{text}"
        );
        assert!(
            text.contains("Comment from the client:\n\nShorten the intro\nKeep the link\n\n"),
            "{text}"
        );
        assert!(!text.contains("\"\""), "{text}");
        assert!(text.ends_with("https://app.test/t/abc/posts/7\n"), "{text}");
    }

    #[test]
    fn a_comment_links_to_the_conversation() {
        let (subject, text) = compose(
            "comment",
            "x",
            7,
            "Hi",
            Some("Why Friday?"),
            "Launch",
            "Acme",
            "https://app.test/t/abc/review?link=l1",
        );
        assert_eq!(subject, "Client commented on post #7 (X)");
        assert!(
            text.contains("commented on the review link \"Launch\""),
            "{text}"
        );
        assert!(
            text.ends_with("Read it and reply:\n\nhttps://app.test/t/abc/review?link=l1\n"),
            "{text}"
        );
    }
}

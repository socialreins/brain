//! Mail about the inbox. A comment, mention or DM given to a teammate queues an `inbox_notices`
//! row in the change's own transaction (`queue_assigned`), and the scheduler mails it in the
//! background (`send_due`), so a mail provider that is down never fails the change. The new
//! assignee hears what it is (the network and the first line), who gave it to them, the team and
//! a link to the item. Giving it to yourself queues nothing, unassigning queues nothing, and a
//! change that keeps the same assignee queues nothing new.
//!
//! Besides an assignment, a team gets a waiting digest (`digest`) as often as it chose
//! (`teams.comment_digest`): `weekly` (the default), `daily` or `off`. It is queued at
//! `DIGEST_HOUR` UTC, one row a team a day in `inbox_digests`, mailed from the same queue. It
//! goes to the team's owners and admins, and only when there is at least one unanswered comment
//! or mention (still open: one marked Done is not waiting, as on the Comments page) from the
//! last 24 hours (`daily`) or 7 days (`weekly`, queued at most once in 7 days): the count, the
//! oldest few with their network, first line and age, how many are assigned to nobody, and a
//! link to Comments with the unanswered filter.
//! A team with none is not mailed, the count is read again when the mail goes out (an item
//! answered meanwhile is not counted, and a team that switched it off meanwhile hears nothing),
//! and a second round the same day sends nothing.
//!
//! A notice or digest whose mail reached nobody (the provider is down) goes back and is tried
//! again, `RETRIES` times at growing waits (`send_one`, `send_digest`), as a post notice is.
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, Value};
use chrono::{DateTime, NaiveDate, Timelike, Utc};
use uuid::Uuid;

use crate::state::AppState;

use crate::services::{in_flight, rate_limit};

/// How many more times a notice is tried after a round where no recipient got it.
pub const RETRIES: i32 = 5;

/// The hour (UTC) the waiting digest is queued.
pub const DIGEST_HOUR: u32 = 8;

/// How many of the oldest waiting items a digest lists; the rest are only counted.
pub const OLDEST: usize = 3;

/// The text of `i` (an `inbox_items` row) as a mail or a chat message may quote it. A LinkedIn
/// member's comment is not copied out of the inbox (`linkedin_inbox`).
pub const QUOTED: &str = "CASE WHEN i.platform = 'linkedin' \
     THEN 'Open it in SocialReins to read this LinkedIn comment.' ELSE i.text END";

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// Queues the notice that `item` now belongs to `assignee`, in the caller's transaction. The
/// change calls it only when the assignee changed to someone new, and never when the person
/// changing it is the assignee themselves. Only a comment, mention or DM is mailed about.
pub async fn queue_assigned(
    db: &impl ConnectionTrait,
    item: Uuid,
    assignee: Uuid,
    assigned_by: Option<Uuid>,
) -> Result<(), DbErr> {
    if assigned_by == Some(assignee) {
        return Ok(());
    }
    let stmt = sql(
        "INSERT INTO inbox_notices (item_id, team_id, assignee_id, assigned_by, kind) \
         SELECT id, team_id, $2, $3, 'assigned' FROM inbox_items \
         WHERE id = $1 AND assigned_to = $2 AND kind IN ('comment', 'mention', 'dm')",
        vec![item.into(), assignee.into(), assigned_by.into()],
    );
    db.execute_raw(stmt).await.map(|_| ())
}

/// Claims the notices not sent yet (each by one instance, `sent_at` first) and mails them, one
/// at a time. A notice is not mailed twice; one that reached nobody because the mail provider
/// failed is put back (`send_one`). Other errors are logged and the notice is lost.
pub async fn send_due(app: &AppState) {
    // Shutdown waits for a round in progress, and none starts after it.
    let Some(_held) = in_flight::begin() else {
        return;
    };
    let claim = sql(
        "UPDATE inbox_notices SET sent_at = now() WHERE id IN ( \
           SELECT id FROM inbox_notices WHERE sent_at IS NULL \
           AND (retry_at IS NULL OR retry_at <= now()) \
           ORDER BY created_at LIMIT 50 FOR UPDATE SKIP LOCKED) \
         RETURNING id, item_id, team_id, assignee_id, assigned_by, tries, sent_at",
        vec![],
    );
    let rows = match app.db.query_all_raw(claim).await {
        Ok(rows) => rows,
        Err(e) => return tracing::warn!(error = %e, "inbox notices not claimed"),
    };
    for row in rows {
        let got = (|| {
            let id: Uuid = row.try_get("", "id")?;
            let item: Uuid = row.try_get("", "item_id")?;
            let team: Uuid = row.try_get("", "team_id")?;
            let assignee: Uuid = row.try_get("", "assignee_id")?;
            let assigned_by: Option<Uuid> = row.try_get("", "assigned_by")?;
            let tries: i32 = row.try_get("", "tries")?;
            let claimed: DateTime<Utc> = row.try_get("", "sent_at")?;
            Ok::<_, DbErr>((id, item, team, assignee, assigned_by, (tries, claimed)))
        })();
        let Ok((id, item, team, assignee, assigned_by, (tries, claimed))) = got else {
            continue;
        };
        let queued = Queued {
            id,
            item,
            assignee,
            assigned_by,
            tries,
            claimed,
        };
        if let Err(e) = send_one(app, team, queued).await {
            tracing::warn!(error = %e, %item, "inbox notice not sent");
        }
    }
}

/// A claimed notice: which item, who is told and who gave it.
struct Queued {
    /// The notice's own id, so only this round's claim is given back.
    id: Uuid,
    item: Uuid,
    assignee: Uuid,
    assigned_by: Option<Uuid>,
    /// Rounds where nobody got it, so far.
    tries: i32,
    /// The claim this round made (`inbox_notices.sent_at`).
    claimed: DateTime<Utc>,
}

async fn send_one(app: &AppState, team: Uuid, queued: Queued) -> Result<(), DbErr> {
    let Queued {
        id,
        item,
        assignee,
        assigned_by,
        tries,
        claimed,
    } = queued;
    let found = app
        .db
        .query_one_raw(sql(
            &format!(
                "SELECT i.kind, i.platform, {QUOTED} AS text, i.number, t.name AS team_name, \
             COALESCE(t.slug, t.code) AS code, COALESCE(b.name, '') AS assigner_name, \
             (SELECT u.email FROM team_user m JOIN users u ON u.id = m.user_id \
               WHERE m.team_id = i.team_id AND m.user_id = i.assigned_to) AS email \
             FROM inbox_items i JOIN teams t ON t.id = i.team_id \
             LEFT JOIN users b ON b.id = $4 \
             WHERE i.id = $1 AND i.team_id = $2 AND i.assigned_to = $3"
            ),
            vec![
                item.into(),
                team.into(),
                assignee.into(),
                assigned_by.into(),
            ],
        ))
        .await?;
    // The item was unassigned or given to someone else since it was queued: nobody is mailed
    // about an assignment that is no longer theirs.
    let Some(found) = found else {
        return Ok(());
    };
    let kind: String = found.try_get("", "kind")?;
    let platform: String = found.try_get("", "platform")?;
    let text: String = found.try_get("", "text")?;
    let number: i64 = found.try_get("", "number")?;
    let team_name: String = found.try_get("", "team_name")?;
    let code: String = found.try_get("", "code")?;
    let assigner_name: String = found.try_get("", "assigner_name")?;
    let email: Option<String> = found.try_get("", "email")?;
    // The person may have left the team since it was queued: then nobody is mailed.
    let Some(email) = email else {
        return Ok(());
    };
    let link = item_link(&app.site.web_url, &code, &kind, number);
    let assigner = if assigner_name.is_empty() {
        "A teammate"
    } else {
        assigner_name.as_str()
    };
    let (subject, text) = compose_assigned(
        assigner,
        &team_name,
        &kind,
        crate::jobs::expiry::label(&platform),
        &text,
        &link,
    );
    let (mut sent, mut failed, mut down) = (0, 0, true);
    match app
        .within(crate::mail::send(&email, &subject, text, &app.site.web_url))
        .await
    {
        Ok(()) => sent += 1,
        Err(e) => {
            failed += 1;
            // A refused address or key will not be fixed by trying again.
            down &= crate::mail::transient(&e);
            tracing::warn!(error = %e, %item, "inbox notice mail not sent");
        }
    }
    // Nobody got it and the mail provider is down (or slow): give the notice back and try again
    // in a while (5, 10, 15 ... minutes). Only this round's claim is given back (`sent_at`).
    if sent == 0 && failed > 0 && down {
        let back = sql(
            "UPDATE inbox_notices SET sent_at = NULL, tries = tries + 1, \
             retry_at = now() + make_interval(mins => 5 * ($3 + 1)) \
             WHERE id = $1 AND tries < $2 AND sent_at = $4",
            vec![id.into(), RETRIES.into(), tries.into(), claimed.into()],
        );
        app.db.execute_raw(back).await?;
    }
    Ok(())
}

/// Where an item opens in the web app: Comments for a comment or mention, the inbox for a DM.
fn item_link(web_url: &str, code: &str, kind: &str, number: i64) -> String {
    if kind == "dm" {
        format!("{web_url}/t/{code}/inbox?item={number}")
    } else {
        format!("{web_url}/t/{code}/comments?item={number}")
    }
}

/// One round of the waiting digest: queue today's rows at `DIGEST_HOUR` UTC, then mail what is
/// queued (a provider that was down is tried again here, every round, until `RETRIES` runs out).
pub async fn digest(app: &AppState) -> Result<(), DbErr> {
    queue_digests(app, Utc::now()).await?;
    send_digests(app).await;
    Ok(())
}

/// Queues today's waiting digest, one row a team, for every team with an unanswered comment or
/// mention from the last 24 hours. Runs once a day: the day's bucket in `rate_limit_hits` is the
/// round's record, and `UNIQUE (team_id, day)` means a row that slipped past it still mails
/// nothing new. Days and the 24 hours are counted in UTC, the zone the mail names.
pub async fn queue_digests(app: &AppState, now: DateTime<Utc>) -> Result<(), DbErr> {
    if now.hour() < DIGEST_HOUR {
        return Ok(());
    }
    let day = now.date_naive();
    let caps = [(format!("inbox-digest:{day}"), 1)];
    // The record comes first: a second instance or the next round finds it taken.
    let Some(hit) = rate_limit::daily_reserve(&app.db, &caps).await? else {
        return Ok(());
    };
    // A daily team looks back a day; a weekly one looks back 7 days and is not queued again
    // while a row of the last 6 days exists. A team that switched it off is never queued.
    let stmt = sql(
        "INSERT INTO inbox_digests (team_id, day, days) \
         SELECT DISTINCT i.team_id, $2, CASE t.comment_digest WHEN 'weekly' THEN 7 ELSE 1 END \
         FROM inbox_items i JOIN teams t ON t.id = i.team_id \
         WHERE i.kind IN ('comment', 'mention') AND i.state = 'open' AND i.replied_at IS NULL \
         AND i.received_at <= $1 AND ( \
           (t.comment_digest = 'daily' AND i.received_at >= $1 - interval '1 day') \
           OR (t.comment_digest = 'weekly' AND i.received_at >= $1 - interval '7 days' \
               AND NOT EXISTS (SELECT 1 FROM inbox_digests d \
                               WHERE d.team_id = t.id AND d.day > $2 - 7))) \
         ON CONFLICT (team_id, day) DO NOTHING",
        vec![now.into(), day.into()],
    );
    if let Err(e) = app.db.execute_raw(stmt).await {
        // Nothing was queued: give the day back so the next round tries again.
        rate_limit::daily_refund(&app.db, &hit).await;
        return Err(e);
    }
    Ok(())
}

/// Mails the digests not sent yet, each claimed by one instance (`sent_at` first), one at a
/// time. A row is not mailed twice; one that reached nobody because the mail provider failed is
/// put back (`send_digest`). Other errors are logged and the row is left sent.
pub async fn send_digests(app: &AppState) {
    // Shutdown waits for a round in progress, and none starts after it.
    let Some(_held) = in_flight::begin() else {
        return;
    };
    let claim = sql(
        "UPDATE inbox_digests SET sent_at = now() WHERE id IN ( \
           SELECT id FROM inbox_digests WHERE sent_at IS NULL \
           AND (retry_at IS NULL OR retry_at <= now()) \
           ORDER BY created_at LIMIT 50 FOR UPDATE SKIP LOCKED) \
         RETURNING id, team_id, day, days, tries, sent_at",
        vec![],
    );
    let rows = match app.db.query_all_raw(claim).await {
        Ok(rows) => rows,
        Err(e) => return tracing::warn!(error = %e, "inbox digests not claimed"),
    };
    for row in rows {
        let got = (|| {
            let id: Uuid = row.try_get("", "id")?;
            let team: Uuid = row.try_get("", "team_id")?;
            let day: NaiveDate = row.try_get("", "day")?;
            let days: i32 = row.try_get("", "days")?;
            let tries: i32 = row.try_get("", "tries")?;
            let claimed: DateTime<Utc> = row.try_get("", "sent_at")?;
            Ok::<_, DbErr>((id, team, (day, days), (tries, claimed)))
        })();
        let Ok((id, team, (day, days), (tries, claimed))) = got else {
            continue;
        };
        // Shutdown started: the next instance mails the rest. Only this round's claim is undone.
        if in_flight::stopping() {
            let back = sql(
                "UPDATE inbox_digests SET sent_at = NULL WHERE id = $1 AND sent_at = $2",
                vec![id.into(), claimed.into()],
            );
            if let Err(e) = app.db.execute_raw(back).await {
                tracing::warn!(error = %e, digest = %id, "inbox digest not handed back");
            }
            continue;
        }
        let queued = Digest {
            id,
            team,
            day,
            days,
            tries,
            claimed,
        };
        if let Err(e) = send_digest(app, queued).await {
            tracing::warn!(error = %e, %team, "inbox digest not sent");
        }
    }
}

/// A claimed digest: which team, which day it is about, and the round's claim.
struct Digest {
    /// The row's own id, so only this round's claim is given back.
    id: Uuid,
    team: Uuid,
    day: NaiveDate,
    /// How many days back it looks: 1 for a daily digest, 7 for a weekly one.
    days: i32,
    /// Rounds where nobody got it, so far.
    tries: i32,
    /// The claim this round made (`inbox_digests.sent_at`).
    claimed: DateTime<Utc>,
}

async fn send_digest(app: &AppState, queued: Digest) -> Result<(), DbErr> {
    let Digest {
        id,
        team,
        day,
        days,
        tries,
        claimed,
    } = queued;
    let now = Utc::now();
    // A retry that crossed midnight would describe a day that has gone: send nothing.
    if day != now.date_naive() {
        return Ok(());
    }
    // Switched off since it was queued: nothing to say.
    let how = app
        .db
        .query_one_raw(sql(
            "SELECT comment_digest FROM teams WHERE id = $1",
            vec![team.into()],
        ))
        .await?;
    if how
        .and_then(|r| r.try_get::<String>("", "comment_digest").ok())
        .as_deref()
        == Some("off")
    {
        return Ok(());
    }
    let since = now - chrono::Duration::days(days.into());
    let counted = app
        .db
        .query_one_raw(sql(
            "SELECT count(*)::bigint AS total, \
             count(*) FILTER (WHERE assigned_to IS NULL)::bigint AS unassigned \
             FROM inbox_items WHERE team_id = $1 AND kind IN ('comment', 'mention') \
             AND state = 'open' AND replied_at IS NULL AND received_at >= $2 AND received_at <= $3",
            vec![team.into(), since.into(), now.into()],
        ))
        .await?;
    let Some(counted) = counted else {
        return Ok(());
    };
    let total: i64 = counted.try_get("", "total")?;
    // Everything in the window was answered before the mail went out: nothing to say.
    if total == 0 {
        return Ok(());
    }
    let unassigned: i64 = counted.try_get("", "unassigned")?;
    let team_row = app
        .db
        .query_one_raw(sql(
            "SELECT name, COALESCE(slug, code) AS code FROM teams WHERE id = $1",
            vec![team.into()],
        ))
        .await?;
    let Some(team_row) = team_row else {
        return Ok(());
    };
    let team_name: String = team_row.try_get("", "name")?;
    let code: String = team_row.try_get("", "code")?;
    let rows = app
        .db
        .query_all_raw(sql(
            &format!(
                "SELECT i.platform, {QUOTED} AS text, i.received_at FROM inbox_items i \
             WHERE team_id = $1 AND kind IN ('comment', 'mention') AND state = 'open' \
             AND replied_at IS NULL AND received_at >= $2 AND received_at <= $3 \
             ORDER BY received_at, id LIMIT $4"
            ),
            vec![
                team.into(),
                since.into(),
                now.into(),
                (OLDEST as i64).into(),
            ],
        ))
        .await?;
    let mut oldest: Vec<(String, String, DateTime<Utc>)> = Vec::new();
    for row in &rows {
        let platform: String = row.try_get("", "platform")?;
        let text: String = row.try_get("", "text")?;
        let at: DateTime<Utc> = row.try_get("", "received_at")?;
        oldest.push((crate::jobs::expiry::label(&platform).to_owned(), text, at));
    }
    let to = app
        .db
        .query_all_raw(sql(
            "SELECT u.email FROM team_user m JOIN users u ON u.id = m.user_id \
             WHERE m.team_id = $1 AND m.role IN ('owner', 'admin') ORDER BY u.email",
            vec![team.into()],
        ))
        .await?
        .iter()
        .map(|r| r.try_get("", "email"))
        .collect::<Result<Vec<String>, DbErr>>()?;
    // Slack, Discord and Telegram channels: the count always, the first lines only where asked for. The
    // key makes a retry of the mail post nothing new.
    let lean = serde_json::json!({"count": total, "unassigned": unassigned});
    let mut full = lean.clone();
    full["items"] = oldest
        .iter()
        .map(|(platform, text, _)| serde_json::json!({"platform": platform.to_lowercase(), "text": text}))
        .collect();
    if let Err(e) = crate::services::chat::queue(
        &app.db,
        team,
        "inbox_digest",
        &format!("digest:{day}"),
        lean,
        Some(full),
    )
    .await
    {
        tracing::warn!(error = %e, %team, "inbox digest chat alert not queued");
    }
    let (subject, text) = compose_digest(
        &app.site.web_url,
        &team_name,
        &code,
        (total, unassigned),
        &oldest,
        now,
        i64::from(days),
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
                down &= crate::mail::transient(&e);
                tracing::warn!(error = %e, %team, "inbox digest mail not sent");
            }
        }
    }
    // Nobody got it and the mail provider is down (or slow): give the row back and try again in
    // a while (5, 10, 15 ... minutes). If anyone got it, it is done: the rest would only get it
    // twice. Only the claim made by this round is given back (`sent_at`).
    if sent == 0 && failed > 0 && down {
        let back = sql(
            "UPDATE inbox_digests SET sent_at = NULL, tries = tries + 1, \
             retry_at = now() + make_interval(mins => 5 * ($3 + 1)) \
             WHERE id = $1 AND tries < $2 AND sent_at = $4",
            vec![id.into(), RETRIES.into(), tries.into(), claimed.into()],
        );
        app.db.execute_raw(back).await?;
    }
    Ok(())
}

/// The subject and text of an assignment: who gave it, what it is, its network and first line,
/// the team and the link to the item.
fn compose_assigned(
    assigner: &str,
    team: &str,
    kind: &str,
    network: &str,
    text: &str,
    link: &str,
) -> (String, String) {
    let what = match kind {
        "dm" => "direct message",
        "mention" => "mention",
        _ => "comment",
    };
    let snippet = crate::mail::post_mail::one_line(text, 120);
    let quoted = if snippet.is_empty() {
        "The item has no text.\n\n".to_owned()
    } else {
        format!("\"{snippet}\"\n\n")
    };
    (
        format!("{assigner} assigned you a {what} on {network}"),
        format!(
            "{assigner} assigned you a {what} on {network} in {team}.\n\n{quoted}Open it:\n\n\
             {link}\n"
        ),
    )
}

/// The subject and text of a waiting digest: the count, the oldest few with their network, first
/// line and age, how many are assigned to nobody, the link to Comments with the unanswered
/// filter, and the zone the times are counted in, said plainly.
fn compose_digest(
    web_url: &str,
    team: &str,
    code: &str,
    (total, unassigned): (i64, i64),
    oldest: &[(String, String, DateTime<Utc>)],
    now: DateTime<Utc>,
    days: i64,
) -> (String, String) {
    let (span, how) = if days > 1 {
        ("7 days", "weekly")
    } else {
        ("24 hours", "daily")
    };
    let thing = if total == 1 {
        "unanswered comment or mention"
    } else {
        "unanswered comments and mentions"
    };
    let mut text = format!(
        "{team} has {total} {thing} from the last {span}.\n\n\
         This is the {how} 08:00 UTC waiting digest. Ages below are counted in UTC. Change how \
         often you get it, or switch it off, in Team settings: {web_url}/t/{code}/team\n\n"
    );
    if !oldest.is_empty() {
        text.push_str("Oldest:\n");
        for (network, body, at) in oldest {
            let snippet = crate::mail::post_mail::one_line(body, 120);
            let snippet = if snippet.is_empty() {
                "(no text)".to_owned()
            } else {
                format!("\"{snippet}\"")
            };
            text.push_str(&format!(
                "- {network}: {snippet}, {}\n",
                age_words(now, *at)
            ));
        }
        text.push('\n');
    }
    let nobody = if unassigned == 1 {
        "1 of them is assigned to nobody.".to_owned()
    } else {
        format!("{unassigned} of them are assigned to nobody.")
    };
    text.push_str(&format!(
        "{nobody}\n\nOpen Comments with the unanswered filter:\n\n\
         {web_url}/t/{code}/comments?answer=unanswered\n"
    ));
    (format!("{total} waiting {thing} in {team}"), text)
}

/// How long ago an item arrived, in whole hours (in whole days from two days on); under an hour
/// is said plainly.
fn age_words(now: DateTime<Utc>, at: DateTime<Utc>) -> String {
    let hours = now.signed_duration_since(at).num_hours().max(0);
    match hours {
        0 => "under an hour old".to_owned(),
        1 => "1 hour old".to_owned(),
        n if n >= 48 => format!("{} days old", n / 24),
        n => format!("{n} hours old"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_assignment_names_the_network_the_first_line_and_the_link() {
        let (subject, text) = compose_assigned(
            "Rae",
            "Acme",
            "comment",
            "Bluesky",
            "Is this\n  in stock?",
            "https://app.test/t/abc234/comments?item=9",
        );
        assert_eq!(subject, "Rae assigned you a comment on Bluesky");
        assert!(
            text.contains("Rae assigned you a comment on Bluesky in Acme."),
            "{text}"
        );
        assert!(text.contains("\"Is this in stock?\""), "{text}");
        assert!(
            text.ends_with("https://app.test/t/abc234/comments?item=9\n"),
            "{text}"
        );
        let (subject, text) = compose_assigned(
            "A teammate",
            "Acme",
            "dm",
            "Instagram",
            "  ",
            "https://app.test/t/abc234/inbox?item=2",
        );
        assert_eq!(
            subject,
            "A teammate assigned you a direct message on Instagram"
        );
        assert!(text.contains("The item has no text."), "{text}");
        assert_eq!(
            item_link("https://app.test", "abc234", "dm", 2),
            "https://app.test/t/abc234/inbox?item=2"
        );
        assert_eq!(
            item_link("https://app.test", "abc234", "mention", 2),
            "https://app.test/t/abc234/comments?item=2"
        );
    }

    #[test]
    fn a_digest_names_the_count_the_oldest_the_unassigned_and_the_zone() {
        let now: DateTime<Utc> = "2026-11-29T08:00:00Z".parse().unwrap();
        let oldest = vec![
            (
                "Bluesky".to_owned(),
                "Is this in stock?".to_owned(),
                "2026-11-29T05:00:00Z".parse().unwrap(),
            ),
            (
                "X".to_owned(),
                "Any update?".to_owned(),
                "2026-11-28T20:30:00Z".parse().unwrap(),
            ),
        ];
        let (subject, text) = compose_digest(
            "https://app.test",
            "Acme",
            "abc234",
            (4, 3),
            &oldest,
            now,
            1,
        );
        assert_eq!(
            subject,
            "4 waiting unanswered comments and mentions in Acme"
        );
        assert!(
            text.contains("Acme has 4 unanswered comments and mentions"),
            "{text}"
        );
        assert!(
            text.contains("- Bluesky: \"Is this in stock?\", 3 hours old"),
            "{text}"
        );
        assert!(
            text.contains("- X: \"Any update?\", 11 hours old"),
            "{text}"
        );
        assert!(text.contains("3 of them are assigned to nobody."), "{text}");
        assert!(text.contains("08:00 UTC"), "{text}");
        assert!(
            text.ends_with("https://app.test/t/abc234/comments?answer=unanswered\n"),
            "{text}"
        );

        let one = vec![(
            "Threads".to_owned(),
            "Hello".to_owned(),
            "2026-11-29T07:30:00Z".parse().unwrap(),
        )];
        let (subject, text) =
            compose_digest("https://app.test", "Acme", "abc234", (1, 1), &one, now, 7);
        assert_eq!(subject, "1 waiting unanswered comment or mention in Acme");
        assert!(text.contains("under an hour old"), "{text}");
        assert!(text.contains("1 of them is assigned to nobody."), "{text}");
        // A weekly one says so, looks back 7 days and counts old items in days.
        assert!(text.contains("from the last 7 days"), "{text}");
        assert!(text.contains("weekly 08:00 UTC"), "{text}");
        assert!(text.contains("/t/abc234/team"), "{text}");
        assert_eq!(
            age_words(now, "2026-11-26T07:00:00Z".parse().unwrap()),
            "3 days old"
        );
    }
}

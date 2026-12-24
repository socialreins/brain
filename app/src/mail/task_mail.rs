//! Mail about tasks. A task saved with a new assignee queues a `task_notices` row in the save's
//! own transaction (`queue_assigned`), and the scheduler mails the queued ones in the background
//! (`send_due`), so a mail provider that is down never fails the save. The assignee hears the
//! task's title, the team, its due date, who gave it to them and a link to the team's tasks page.
//! Assigning a task to yourself queues nothing, and so does saving it again with the same
//! assignee; completing or deleting a task mails nobody.
//!
//! Besides an assignment, each person with open tasks due today or overdue gets one reminder a
//! day (`digest`): queued at `DIGEST_HOUR` UTC, one row a person a day in `task_digests`, mailed
//! from the same queue and grouped by team. 08:00 in each reader's own zone is not possible from
//! one round, so the job runs at 08:00 UTC and the mail says which zone it counts days in. A
//! person with tasks in two teams gets one mail, a task that is done, undated or due later is
//! never listed, and a second round the same day sends nothing.
//!
//! A notice whose mail reached nobody (the provider is down) goes back and is tried again,
//! `RETRIES` times at growing waits (`send_one`, `send_digest`), as a post notice is.
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, Value};
use chrono::{DateTime, NaiveDate, Timelike, Utc};
use uuid::Uuid;

use crate::state::AppState;

use crate::services::{in_flight, rate_limit};

/// Task notices a team is mailed a day.
pub const PER_DAY: i64 = 10;

/// How many more times a notice is tried after a round where no recipient got it.
pub const RETRIES: i32 = 5;

/// The hour (UTC) the daily reminder is queued.
pub const DIGEST_HOUR: u32 = 8;

/// Tasks one reminder lists; the rest are counted, never dropped silently.
pub const LISTED: usize = 200;

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// Queues the notice that `task` now belongs to `assignee`, in the caller's `db::transaction`. The save
/// calls it only when the assignee changed to someone new, and never when the person changing it
/// is the assignee themselves.
pub async fn queue_assigned(
    task: Uuid,
    assignee: Uuid,
    assigned_by: Option<Uuid>,
) -> laravel::Result<()> {
    laravel::db::query!(
        "INSERT INTO task_notices (task_id, team_id, assignee_id, assigned_by, kind) \
         SELECT id, team_id, {assignee}, {assigned_by}, 'assigned' FROM tasks \
         WHERE id = {task} AND assignee_id = {assignee}"
    )
    .insert()
    .await
    .map(|_| ())
}

/// Claims the notices not sent yet (each by one instance, `sent_at` first) and mails them, one at
/// a time. A notice is not mailed twice; one that reached nobody because the mail provider failed
/// is put back (`send_one`). Other errors are logged and the notice is lost.
pub async fn send_due(app: &AppState) {
    // Shutdown waits for a round in progress, and none starts after it.
    let Some(_held) = in_flight::begin() else {
        return;
    };
    let claim = sql(
        "UPDATE task_notices SET sent_at = now() WHERE id IN ( \
           SELECT id FROM task_notices WHERE sent_at IS NULL \
           AND (retry_at IS NULL OR retry_at <= now()) \
           ORDER BY created_at LIMIT 50 FOR UPDATE SKIP LOCKED) \
         RETURNING id, task_id, team_id, assignee_id, assigned_by, tries, sent_at",
        vec![],
    );
    let rows = match app.db.query_all_raw(claim).await {
        Ok(rows) => rows,
        Err(e) => return tracing::warn!(error = %e, "task notices not claimed"),
    };
    for row in rows {
        let got = (|| {
            let id: Uuid = row.try_get("", "id")?;
            let task: Uuid = row.try_get("", "task_id")?;
            let team: Uuid = row.try_get("", "team_id")?;
            let assignee: Uuid = row.try_get("", "assignee_id")?;
            let assigned_by: Option<Uuid> = row.try_get("", "assigned_by")?;
            let tries: i32 = row.try_get("", "tries")?;
            let claimed: DateTime<Utc> = row.try_get("", "sent_at")?;
            Ok::<_, DbErr>((id, task, team, assignee, assigned_by, (tries, claimed)))
        })();
        let Ok((id, task, team, assignee, assigned_by, (tries, claimed))) = got else {
            continue;
        };
        let queued = Queued {
            id,
            task,
            assignee,
            assigned_by,
            tries,
            claimed,
        };
        if let Err(e) = send_one(app, team, queued).await {
            tracing::warn!(error = %e, %task, "task notice not sent");
        }
    }
}

/// A claimed notice: which task, who is told and who gave it.
struct Queued {
    /// The notice's own id, so only this round's claim is given back.
    id: Uuid,
    task: Uuid,
    assignee: Uuid,
    assigned_by: Option<Uuid>,
    /// Rounds where nobody got it, so far.
    tries: i32,
    /// The claim this round made (`task_notices.sent_at`).
    claimed: DateTime<Utc>,
}

async fn send_one(app: &AppState, team: Uuid, queued: Queued) -> Result<(), DbErr> {
    let Queued {
        id,
        task,
        assignee,
        assigned_by,
        tries,
        claimed,
    } = queued;
    let cap = [(format!("task-mail:team:{team}"), PER_DAY)];
    let Some(hit) = rate_limit::daily_reserve(&app.db, &cap).await? else {
        tracing::info!(%task, %team, "task notice over the team's daily cap: not mailed");
        return Ok(());
    };
    let found = app
        .db
        .query_one_raw(sql(
            "SELECT k.title, k.due_at, t.name AS team_name, COALESCE(t.slug, t.code) AS code, \
             COALESCE(b.name, '') AS assigner_name, \
             COALESCE((SELECT time_zone FROM queue_schedules q WHERE q.team_id = t.id \
               ORDER BY q.updated_at DESC LIMIT 1), 'UTC') AS zone \
             FROM tasks k JOIN teams t ON t.id = k.team_id \
             JOIN users a ON a.id = $3 LEFT JOIN users b ON b.id = $4 WHERE k.id = $1",
            vec![
                task.into(),
                team.into(),
                assignee.into(),
                assigned_by.into(),
            ],
        ))
        .await?;
    let Some(k) = found else {
        return Ok(());
    };
    let title: String = k.try_get("", "title")?;
    let due_at: Option<DateTime<Utc>> = k.try_get("", "due_at")?;
    let team_name: String = k.try_get("", "team_name")?;
    let code: String = k.try_get("", "code")?;
    let assigner_name: String = k.try_get("", "assigner_name")?;
    let zone: String = k.try_get("", "zone")?;
    // The person may have left the team since it was queued: then nobody is mailed.
    let email = app
        .db
        .query_one_raw(sql(
            "SELECT u.email FROM team_user m JOIN users u ON u.id = m.user_id \
             WHERE m.team_id = $1 AND m.user_id = $2",
            vec![team.into(), assignee.into()],
        ))
        .await?;
    let Some(email) = email else {
        return Ok(());
    };
    let email: String = email.try_get("", "email")?;
    let link = format!("{}/t/{code}/tasks", app.site.web_url);
    let assigner = if assigner_name.is_empty() {
        "A teammate"
    } else {
        assigner_name.as_str()
    };
    let (subject, text) = compose(
        assigner,
        &team_name,
        &title,
        due_at.map(|at| due_words(at, &zone)),
        &link,
    );
    let (mut sent, mut failed, mut down) = (0, 0, true);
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
            tracing::warn!(error = %e, %task, "task notice mail not sent");
        }
    }
    // Nobody got it and the mail provider is down (or slow): give the notice back and try again
    // in a while (5, 10, 15 ... minutes). Only this round's claim is given back (`sent_at`).
    if sent == 0 && failed > 0 && down {
        let back = sql(
            "UPDATE task_notices SET sent_at = NULL, tries = tries + 1, \
             retry_at = now() + make_interval(mins => 5 * ($3 + 1)) \
             WHERE id = $1 AND tries < $2 AND sent_at = $4",
            vec![id.into(), RETRIES.into(), tries.into(), claimed.into()],
        );
        if app.db.execute_raw(back).await?.rows_affected() == 1 {
            rate_limit::daily_refund(&app.db, &hit).await;
        }
    }
    Ok(())
}

/// One round of the daily reminder: queue today's rows at `DIGEST_HOUR` UTC, then mail what is
/// queued (a provider that was down is tried again here, every round, until `RETRIES` runs out).
pub async fn digest(app: &AppState) -> Result<(), DbErr> {
    queue_digests(app, Utc::now()).await?;
    send_digests(app).await;
    Ok(())
}

/// Queues today's reminder, one row a person, for everyone with an open task due today or
/// overdue. Runs once a day: the day's bucket in `rate_limit_hits` is the round's record, and
/// `UNIQUE (user_id, day)` means a row that slipped past it still mails nothing new. Days are
/// counted in UTC, the zone the mail names.
pub async fn queue_digests(app: &AppState, now: DateTime<Utc>) -> Result<(), DbErr> {
    if now.hour() < DIGEST_HOUR {
        return Ok(());
    }
    let day = now.date_naive();
    let caps = [(format!("task-digest:{day}"), 1)];
    // The record comes first: a second instance or the next round finds it taken.
    let Some(hit) = rate_limit::daily_reserve(&app.db, &caps).await? else {
        return Ok(());
    };
    let end = midnight(day.succ_opt().unwrap_or(day));
    let stmt = sql(
        "INSERT INTO task_digests (user_id, day) \
         SELECT DISTINCT k.assignee_id, $2 FROM tasks k \
         JOIN team_user m ON m.team_id = k.team_id AND m.user_id = k.assignee_id \
         WHERE k.status = 'open' AND k.assignee_id IS NOT NULL \
         AND k.due_at IS NOT NULL AND k.due_at < $1 \
         ON CONFLICT (user_id, day) DO NOTHING",
        vec![end.into(), day.into()],
    );
    if let Err(e) = app.db.execute_raw(stmt).await {
        // Nothing was queued: give the day back so the next round tries again.
        rate_limit::daily_refund(&app.db, &hit).await;
        return Err(e);
    }
    Ok(())
}

/// Midnight at the start of `day`, in UTC (the zone the reminder counts days in).
fn midnight(day: NaiveDate) -> DateTime<Utc> {
    DateTime::from_naive_utc_and_offset(day.and_hms_opt(0, 0, 0).unwrap_or_default(), Utc)
}

/// Mails the reminders not sent yet, each claimed by one instance (`sent_at` first), one at a
/// time. A row is not mailed twice; one that reached nobody because the mail provider failed is
/// put back (`send_digest`). Other errors are logged and the row is left sent.
pub async fn send_digests(app: &AppState) {
    // Shutdown waits for a round in progress, and none starts after it.
    let Some(_held) = in_flight::begin() else {
        return;
    };
    let claim = sql(
        "UPDATE task_digests SET sent_at = now() WHERE id IN ( \
           SELECT id FROM task_digests WHERE sent_at IS NULL \
           AND (retry_at IS NULL OR retry_at <= now()) \
           ORDER BY created_at LIMIT 50 FOR UPDATE SKIP LOCKED) \
         RETURNING id, user_id, day, tries, sent_at",
        vec![],
    );
    let rows = match app.db.query_all_raw(claim).await {
        Ok(rows) => rows,
        Err(e) => return tracing::warn!(error = %e, "task digests not claimed"),
    };
    for row in rows {
        let got = (|| {
            let id: Uuid = row.try_get("", "id")?;
            let user: Uuid = row.try_get("", "user_id")?;
            let day: NaiveDate = row.try_get("", "day")?;
            let tries: i32 = row.try_get("", "tries")?;
            let claimed: DateTime<Utc> = row.try_get("", "sent_at")?;
            Ok::<_, DbErr>((id, user, day, (tries, claimed)))
        })();
        let Ok((id, user, day, (tries, claimed))) = got else {
            continue;
        };
        // Shutdown started: the next instance mails the rest. Only this round's claim is undone.
        if in_flight::stopping() {
            let back = sql(
                "UPDATE task_digests SET sent_at = NULL WHERE id = $1 AND sent_at = $2",
                vec![id.into(), claimed.into()],
            );
            if let Err(e) = app.db.execute_raw(back).await {
                tracing::warn!(error = %e, digest = %id, "task digest not handed back");
            }
            continue;
        }
        let queued = Digest {
            id,
            user,
            day,
            tries,
            claimed,
        };
        if let Err(e) = send_digest(app, queued).await {
            tracing::warn!(error = %e, %user, "task digest not sent");
        }
    }
}

/// A claimed reminder: who is told, which day it is about, and the round's claim.
struct Digest {
    /// The row's own id, so only this round's claim is given back.
    id: Uuid,
    user: Uuid,
    day: NaiveDate,
    /// Rounds where nobody got it, so far.
    tries: i32,
    /// The claim this round made (`task_digests.sent_at`).
    claimed: DateTime<Utc>,
}

async fn send_digest(app: &AppState, queued: Digest) -> Result<(), DbErr> {
    let Digest {
        id,
        user,
        day,
        tries,
        claimed,
    } = queued;
    // A retry that crossed midnight would say "today" about a day that has gone: send nothing.
    if day != Utc::now().date_naive() {
        return Ok(());
    }
    let end = midnight(day.succ_opt().unwrap_or(day));
    let rows = app
        .db
        .query_all_raw(sql(
            "SELECT k.title, k.due_at, t.name AS team_name, COALESCE(t.slug, t.code) AS code \
             FROM tasks k JOIN teams t ON t.id = k.team_id \
             JOIN team_user m ON m.team_id = k.team_id AND m.user_id = k.assignee_id \
             WHERE k.assignee_id = $1 AND k.status = 'open' AND k.due_at IS NOT NULL \
             AND k.due_at < $2 ORDER BY t.name, k.due_at, k.title LIMIT $3",
            vec![user.into(), end.into(), ((LISTED + 1) as i64).into()],
        ))
        .await?;
    // Open tasks due today or overdue, grouped by team in name order: one mail, not one a team.
    // A task whose due time moved past today stays out, and one whose team the person left goes
    // with the join, so the list is always what the mail says it is.
    let mut teams: Vec<DigestTeam> = Vec::new();
    for row in rows.iter().take(LISTED) {
        let name: String = row.try_get("", "team_name")?;
        let code: String = row.try_get("", "code")?;
        let title: String = row.try_get("", "title")?;
        let due_at: DateTime<Utc> = row.try_get("", "due_at")?;
        match teams.last_mut() {
            Some(last) if last.code == code => last.tasks.push((title, due_at)),
            _ => teams.push(DigestTeam {
                name,
                code,
                tasks: vec![(title, due_at)],
            }),
        }
    }
    let more = rows.len().saturating_sub(LISTED);
    // Nothing is due any more (completed, moved or handed over since it was queued): no mail.
    if teams.is_empty() {
        return Ok(());
    }
    let email = app
        .db
        .query_one_raw(sql(
            "SELECT email FROM users WHERE id = $1",
            vec![user.into()],
        ))
        .await?;
    let Some(email) = email else {
        return Ok(());
    };
    let email: String = email.try_get("", "email")?;
    let (subject, text) = compose_digest(&app.site.web_url, day, &teams, more);
    match app
        .within(crate::mail::send(&email, &subject, text, &app.site.web_url))
        .await
    {
        Ok(()) => {}
        Err(e) => {
            tracing::warn!(error = %e, %user, "task digest mail not sent");
            // Nobody got it and the mail provider is down (or slow): give the row back and try
            // again in a while (5, 10, 15 ... minutes). Only this round's claim is given back.
            if !crate::mail::transient(&e) {
                return Ok(());
            }
            let back = sql(
                "UPDATE task_digests SET sent_at = NULL, tries = tries + 1, \
                 retry_at = now() + make_interval(mins => 5 * ($3 + 1)) \
                 WHERE id = $1 AND tries < $2 AND sent_at = $4",
                vec![id.into(), RETRIES.into(), tries.into(), claimed.into()],
            );
            app.db.execute_raw(back).await?;
        }
    }
    Ok(())
}

/// One team's part of a reminder: the team's name, the code its tasks page is under, and its
/// tasks in due order.
struct DigestTeam {
    name: String,
    code: String,
    tasks: Vec<(String, DateTime<Utc>)>,
}

/// The subject and text of the daily reminder: one section a team with its tasks, each with its
/// due date, and the zone the days are counted in, said plainly.
fn compose_digest(
    web_url: &str,
    day: NaiveDate,
    teams: &[DigestTeam],
    more: usize,
) -> (String, String) {
    let stamp = day.format("%-d %B %Y").to_string();
    let mut text = String::from(
        "Your open tasks due today or overdue.\n\n\
         Days and dates in this mail are UTC, the zone it counts them in. It is sent at 08:00 \
         UTC, at most one a day.\n\n",
    );
    for team in teams {
        text.push_str(&format!(
            "{}:\n",
            crate::mail::post_mail::one_line(&team.name, 100)
        ));
        for (title, due_at) in &team.tasks {
            let title = crate::mail::post_mail::one_line(title, 200);
            let due = due_words(*due_at, "UTC");
            if due_at.date_naive() < day {
                text.push_str(&format!("- \"{title}\", overdue, was due {due}.\n"));
            } else {
                text.push_str(&format!("- \"{title}\", due today, {due}.\n"));
            }
        }
        text.push_str(&format!("Tasks page: {web_url}/t/{}/tasks\n\n", team.code));
    }
    if more > 0 {
        text.push_str(&format!(
            "{more} more open task(s) are on the tasks page.\n\n"
        ));
    }
    text.push_str("Only open tasks due today or overdue are listed.\n");
    (format!("Your tasks due today or overdue, {stamp}"), text)
}

/// The due date in the team's own zone (the set it posts from), else UTC. The web app sends the
/// end of the day the person picked, so the day is what the mail names and the time is left out.
fn due_words(at: DateTime<Utc>, zone: &str) -> String {
    let tz = zone.parse::<chrono_tz::Tz>().unwrap_or(chrono_tz::Tz::UTC);
    at.with_timezone(&tz).format("%-d %B %Y").to_string()
}

/// The subject and text of an assignment: who gave it, the team, the task's title, its due date
/// and the link to the tasks page.
fn compose(
    assigner: &str,
    team: &str,
    title: &str,
    due: Option<String>,
    link: &str,
) -> (String, String) {
    let title = crate::mail::post_mail::one_line(title, 200);
    let due = due.map_or(String::new(), |d| format!("Due {d}.\n\n"));
    (
        format!("{assigner} gave you a task in {team}"),
        format!(
            "{assigner} gave you a task in {team}.\n\n\"{title}\"\n\n{due}Open the tasks page:\n\n\
             {link}\n"
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notice_names_the_giver_the_team_the_task_its_due_date_and_the_link() {
        let (subject, text) = compose(
            "Rae",
            "Acme",
            "Answer\n  the pricing question",
            Some(due_words(
                "2026-12-12T18:00:00Z".parse::<DateTime<Utc>>().unwrap(),
                "Asia/Dhaka",
            )),
            "https://app.test/t/abc234/tasks",
        );
        assert_eq!(subject, "Rae gave you a task in Acme");
        assert!(
            text.contains("Rae gave you a task in Acme.\n\n\"Answer the pricing question\"\n\n"),
            "{text}"
        );
        assert!(text.contains("Due 13 December 2026.\n\n"), "{text}");
        assert!(
            text.ends_with("https://app.test/t/abc234/tasks\n"),
            "{text}"
        );
        // No due date and no name: the line goes, and a teammate stands in.
        let (subject, text) = compose("A teammate", "Acme", "Call back", None, "l");
        assert_eq!(subject, "A teammate gave you a task in Acme");
        assert!(!text.contains("Due "), "{text}");
        // A zone the team set is where the day is read; one that does not parse is UTC.
        let at: DateTime<Utc> = "2026-12-12T23:30:00Z".parse().unwrap();
        assert_eq!(due_words(at, "Mars/Olympus"), "12 December 2026");
        assert_eq!(due_words(at, "Asia/Dhaka"), "13 December 2026");
    }
}

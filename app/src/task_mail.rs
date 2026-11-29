//! Mail about a task given to someone. A task saved with a new assignee queues a `task_notices`
//! row in the save's own transaction (`queue_assigned`), and the scheduler mails the queued ones
//! in the background (`send_due`), so a mail provider that is down never fails the save. The
//! assignee hears the task's title, the team, its due date, who gave it to them and a link to the
//! team's tasks page. Assigning a task to yourself queues nothing, and so does saving it again
//! with the same assignee; completing or deleting a task mails nobody. A notice whose mail
//! reached nobody (the provider is down) goes back and is tried again, `RETRIES` times at growing
//! waits (`send_one`), as a post notice is.
use chrono::{DateTime, Utc};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, Statement, Value};
use uuid::Uuid;

use crate::{rate_limit, state::AppState};

/// Task notices a team is mailed a day.
pub const PER_DAY: i64 = 10;

/// How many more times a notice is tried after a round where no recipient got it.
pub const RETRIES: i32 = 5;

fn sql(sql: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// Queues the notice that `task` now belongs to `assignee`, in the caller's transaction. The save
/// calls it only when the assignee changed to someone new, and never when the person changing it
/// is the assignee themselves.
pub async fn queue_assigned(
    db: &impl ConnectionTrait,
    task: Uuid,
    assignee: Uuid,
    assigned_by: Option<Uuid>,
) -> Result<(), DbErr> {
    let stmt = sql(
        "INSERT INTO task_notices (task_id, team_id, assignee_id, assigned_by, kind) \
         SELECT id, team_id, $2, $3, 'assigned' FROM tasks WHERE id = $1 AND assignee_id = $2",
        vec![task.into(), assignee.into(), assigned_by.into()],
    );
    db.execute_raw(stmt).await.map(|_| ())
}

/// Claims the notices not sent yet (each by one instance, `sent_at` first) and mails them, one at
/// a time. A notice is not mailed twice; one that reached nobody because the mail provider failed
/// is put back (`send_one`). Other errors are logged and the notice is lost.
pub async fn send_due(app: &AppState) {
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
    let link = format!("{}/t/{code}/tasks", app.web_url);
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
        .mailer
        .send(&email, &subject, text.clone(), &app.web_url)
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
    let title = crate::post_mail::one_line(title, 200);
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

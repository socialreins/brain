//! The learning run and learned lines for AI replies (decision 0037 in ArchBoss, step 3).
//! `crate::reply_learning` has the parts with no database (the evidence, the prompt, how an
//! answer becomes changes, the cost); this module has the tables, the run, the schedule and
//! the endpoints.
//!
//! **Levels.** A run looks at the team's level and at each live set that saved a level of
//! its own (`ai_reply_layers`), one model call a level. The team's level learns from every
//! reply of the team; a set's level from the replies to comments of its accounts and under
//! posts published from it, and its prompt carries the team's lines as `<inherited>` so it
//! writes only what is particular to the set. Only the team's own tables are read
//! (`inbox_replies` with their origin, `ai_reply_suggestion_sets`), as long as they keep
//! their rows.
//!
//! **When it runs.** Never while the team's learning is off (`team_ai.learn`), its AI source
//! is `off`, or its setup is not saved. A level is asked only with enough evidence
//! (`EvidenceCounts::enough`: 5 replies, 3 pieces new since its last finished run); otherwise its run
//! is `skipped_no_evidence` and costs nothing. One run a level at a time (the unique index on
//! `running` rows); a run left `running` by a restart is failed after `STALE_MINUTES`.
//!
//! **What it costs.** Each model call is paid through `automations::ai_pay_as` like one
//! suggestion request (the plan's monthly allowance, then one AI credit; with billing off one
//! of the team's daily calls on our key; nothing on the team's own key), given back when the
//! answer was unusable. A run looks at `RUN_COST_CAP` levels at most, so it never costs more
//! than 10 suggestions' worth; the levels it did not reach come first in the next run. With
//! nothing left to pay the run is `skipped_no_credits`: recorded, shown in `GET /team/ai`
//! (`learning.notice`) and in the level's history, and nothing is charged.
//!
//! **The schedule** (`team_ai.learn_schedule`, `learn_next_at`): Off, Weekly or Daily, per
//! team. `tick` (every 5 minutes, own advisory lock, one instance at a time) takes the due
//! teams; `claim` moves a team's `learn_next_at` a day ahead in one statement, so no team is
//! taken twice, and a run that asked the model moves it a full period ahead. A run that was
//! skipped or failed is so tried again a day later. With billing on, Weekly needs a live
//! plan and Daily the top plan (`plans.learn_daily`); a self-hosted install and a team on its
//! own AI key pick freely (`allowed`).
use std::{sync::LazyLock, time::Duration};

use axum::{
    extract::{Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, FixedOffset, Utc};
use sea_orm::{
    ConnectionTrait, DatabaseConnection, DbBackend, DbErr, QueryResult, Statement, TransactionTrait,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::{router::OpenApiRouter, routes};
use uuid::Uuid;

use super::{
    ai_settings::{row_of, Row},
    auth::{internal, Body, FromWeb},
    billing::plan_limit,
    reply_setup::{self, RuleInput, SetupNeeded, Stored},
    teams::InTeam,
    waitlist::{error, Error},
};
use crate::{
    automations::{ai_pay_as, ai_refund, AiAccess},
    billing::{self, Limit},
    rate_limit::RateLimiter,
    reply_learning::{
        cost, decide, line_ok, parse, prompt, Ask, Changes, Edited, Evidence, EvidenceCounts,
        Existing, LearningCost, Picked, Plan, Typed, Verdict, MAX_NOTES, MAX_PICKS, MAX_REPLIES,
        RUN_COST_CAP,
    },
    reply_rules::{
        combine, Layer, Learned, Level, Rule, MAX_LEARNED, MAX_LEARNED_CHARS, MAX_RULES,
    },
    state::AppState,
};

/// What a team may pick, in the order shown.
pub const SCHEDULES: [&str; 3] = ["off", "weekly", "daily"];
/// How often `tick` looks for due teams.
pub const EVERY_SECS: u64 = 300;
/// Advisory lock key held by the instance that runs the scheduled round.
pub const LEARN_LOCK: i64 = 0x0052_504C_4541_524E;
/// How long a round starts runs for, and the most teams it reads as due.
const ROUND: Duration = Duration::from_secs(240);
const ROUND_TEAMS: i64 = 20;
/// How long one model call of a run may take: its message is far longer than a reply's.
const RUN_TIMEOUT: Duration = Duration::from_secs(90);
/// A run still `running` after this long was cut off (a restart): it is failed.
const STALE_MINUTES: i32 = 30;
/// Lines no longer active kept for a level (so a run knows what not to propose again), and
/// runs kept for a level.
const KEPT_OFF: i64 = 30;
const KEPT_RUNS: i64 = 50;
/// Runs a level's answer lists.
const HISTORY: i64 = 10;
/// "Update now": once in this long, a team.
const NOW_EVERY: Duration = Duration::from_secs(600);
static NOW: LazyLock<RateLimiter> = LazyLock::new(|| RateLimiter::new(NOW_BUCKET, 1, NOW_EVERY));
const NOW_BUCKET: &str = "learn-now";

fn reply(status: StatusCode, code: &str) -> Response {
    error(status, code).into_response()
}

fn stmt(sql: &str, values: Vec<sea_orm::Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, sql, values)
}

/// What started a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    Schedule,
    Manual,
}

impl Trigger {
    fn name(self) -> &'static str {
        match self {
            Self::Schedule => "schedule",
            Self::Manual => "manual",
        }
    }
}

/// One learned line as it is stored.
struct LineRow {
    id: Uuid,
    text: String,
    pinned: bool,
    edited: bool,
    verdict: Option<String>,
    run: Option<Uuid>,
    created_at: DateTime<FixedOffset>,
    updated_at: DateTime<FixedOffset>,
}

const LINE_COLS: &str =
    "x.id, x.text, x.pinned, x.edited, x.verdict, x.run_id, x.created_at, x.updated_at";

fn line(r: &QueryResult) -> Result<LineRow, DbErr> {
    Ok(LineRow {
        id: r.try_get("", "id")?,
        text: r.try_get("", "text")?,
        pinned: r.try_get("", "pinned")?,
        edited: r.try_get("", "edited")?,
        verdict: r.try_get("", "verdict")?,
        run: r.try_get("", "run_id")?,
        created_at: r.try_get("", "created_at")?,
        updated_at: r.try_get("", "updated_at")?,
    })
}

/// The active lines of a level, in their order.
async fn lines_of(db: &impl ConnectionTrait, layer: Uuid) -> Result<Vec<LineRow>, DbErr> {
    let sql = format!(
        "SELECT {LINE_COLS} FROM ai_reply_learned_lines x \
         WHERE x.layer_id = $1 AND x.state = 'active' ORDER BY x.position, x.created_at, x.id"
    );
    let rows = db.query_all_raw(stmt(&sql, vec![layer.into()])).await?;
    rows.iter().map(line).collect()
}

/// The lines of a level that go into a reply prompt: active, and not marked wrong.
pub(super) async fn for_prompt(
    db: &impl ConnectionTrait,
    layer: Uuid,
) -> Result<Vec<Learned>, DbErr> {
    let lines = lines_of(db, layer).await?;
    let sent = lines
        .into_iter()
        .filter(|l| l.verdict.as_deref() != Some("wrong"));
    Ok(sent
        .map(|l| Learned {
            id: l.id,
            text: l.text,
        })
        .collect())
}

/// What a run may not propose again for a level: the lines a person deleted (or made a rule)
/// and the ones a run removed because a person marked them wrong, newest first.
async fn rejected_of(db: &impl ConnectionTrait, layer: Uuid) -> Result<Vec<String>, DbErr> {
    let rows = db
        .query_all_raw(stmt(
            "SELECT text FROM ai_reply_learned_lines WHERE layer_id = $1 \
             AND (state = 'deleted' OR (state = 'removed' AND verdict = 'wrong')) \
             ORDER BY updated_at DESC, id DESC LIMIT $2",
            vec![layer.into(), KEPT_OFF.into()],
        ))
        .await?;
    rows.iter().map(|r| r.try_get("", "text")).collect()
}

/// Which items a level learns from, on `i` (an `inbox_items` row) with the set as `$2`: every
/// item of the team for the team's level (`$2` NULL) and for the default set, else the items
/// of the set's accounts and the ones under posts published from the set.
const SCOPE: &str = "AND ($2::uuid IS NULL \
     OR EXISTS (SELECT 1 FROM social_sets d WHERE d.id = $2 AND d.is_default) \
     OR EXISTS (SELECT 1 FROM social_account_social_set m WHERE m.social_set_id = $2 \
                AND m.social_account_id = i.social_account_id) \
     OR EXISTS (SELECT 1 FROM posts p WHERE p.id = i.post_id AND p.social_set_id = $2))";

fn suggested_at(r: &QueryResult) -> Result<(Vec<String>, Option<usize>), DbErr> {
    let suggested: Option<serde_json::Value> = r.try_get("", "suggested")?;
    let index: Option<i16> = r.try_get("", "suggestion_index")?;
    let texts = suggested
        .as_ref()
        .and_then(serde_json::Value::as_array)
        .map(|a| {
            a.iter()
                .map(|s| s.as_str().unwrap_or_default().to_owned())
                .collect()
        })
        .unwrap_or_default();
    Ok((texts, index.and_then(|i| usize::try_from(i).ok())))
}

/// The evidence of one level: the team's own rows only, the newest of each kind, bounded.
async fn gather(
    db: &impl ConnectionTrait,
    team: Uuid,
    set: Option<Uuid>,
) -> Result<Evidence, DbErr> {
    let mut e = Evidence::default();
    let replies = |origins: &str, join: &str| {
        format!(
            "SELECT r.text, r.origin, r.suggestion_index, r.created_at, i.text AS comment, \
               s.suggested \
             FROM inbox_replies r JOIN inbox_items i ON i.id = r.inbox_item_id \
             {join} JOIN ai_reply_suggestion_sets s ON s.id = r.suggestion_set_id \
               AND s.team_id = i.team_id \
             WHERE i.team_id = $1 AND r.origin IN ({origins}) AND NOT r.elsewhere {SCOPE} \
             ORDER BY r.created_at DESC, r.id DESC LIMIT $3"
        )
    };
    let most = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
    let values = |n: usize| vec![team.into(), set.into(), most(n).into()];
    // Typed by hand, and edited from a suggestion (with it, while its set is still kept).
    let rows = db
        .query_all_raw(stmt(
            &replies("'manual', 'ai_edited'", "LEFT"),
            values(MAX_REPLIES),
        ))
        .await?;
    for r in &rows {
        let (comment, sent, at) = (
            r.try_get::<String>("", "comment")?,
            r.try_get::<String>("", "text")?,
            r.try_get("", "created_at")?,
        );
        let origin: String = r.try_get("", "origin")?;
        let (texts, index) = suggested_at(r)?;
        let suggested = index
            .and_then(|i| texts.get(i).cloned())
            .filter(|_| origin == "ai_edited");
        match suggested {
            Some(suggested) => e.edited.push(Edited {
                comment,
                suggested,
                sent,
                at,
            }),
            None => e.typed.push(Typed { comment, sent, at }),
        }
    }
    // Sent as it was, next to the ones shown with it.
    let rows = db
        .query_all_raw(stmt(&replies("'ai'", ""), values(MAX_PICKS)))
        .await?;
    for r in &rows {
        let (texts, index) = suggested_at(r)?;
        let Some(picked) = index.filter(|i| *i < texts.len()) else {
            continue;
        };
        e.picked.push(Picked {
            comment: r.try_get("", "comment")?,
            picked: texts[picked].clone(),
            skipped: texts
                .iter()
                .enumerate()
                .filter(|(n, _)| *n != picked)
                .map(|(_, t)| t.clone())
                .collect(),
            at: r.try_get("", "created_at")?,
        });
    }
    let sql = format!(
        "SELECT s.feedback, s.created_at FROM ai_reply_suggestion_sets s \
         JOIN inbox_items i ON i.id = s.inbox_item_id \
         WHERE s.team_id = $1 AND i.team_id = $1 AND s.feedback IS NOT NULL {SCOPE} \
         ORDER BY s.created_at DESC, s.id DESC LIMIT $3"
    );
    let rows = db.query_all_raw(stmt(&sql, values(MAX_NOTES))).await?;
    for r in &rows {
        e.notes
            .push((r.try_get("", "feedback")?, r.try_get("", "created_at")?));
    }
    Ok(e)
}

/// The team's level and the levels of its live sets, the sets least recently looked at first
/// (so the ones a run did not reach come first in the next).
async fn levels(
    db: &impl ConnectionTrait,
    team: Uuid,
) -> Result<(Option<Stored>, Vec<Stored>), DbErr> {
    let own = reply_setup::team_level(db, team).await?;
    let sql = format!(
        "SELECT {} FROM ai_reply_layers l JOIN social_sets s ON s.id = l.social_set_id \
         WHERE l.team_id = $1 AND s.team_id = $1 AND s.deleted_at IS NULL \
         ORDER BY (SELECT max(r.started_at) FROM ai_reply_learning_runs r \
                   WHERE r.layer_id = l.id) ASC NULLS FIRST, s.created_at, s.id",
        reply_setup::COLS
    );
    let rows = db.query_all_raw(stmt(&sql, vec![team.into()])).await?;
    let sets = rows
        .iter()
        .map(reply_setup::read)
        .collect::<Result<_, _>>()?;
    Ok((own, sets))
}

/// One level a run asks the model about.
struct Job {
    run: Uuid,
    layer: Uuid,
    set: Option<Uuid>,
    team_layer: Uuid,
    /// The instructions and rules in effect for the level, without learned lines.
    rules: Layer,
    evidence: Evidence,
}

/// The runs one trigger started for a team: the levels with enough evidence, already written
/// as `running`. `finish` asks the model for each.
pub struct Batch {
    pub id: Uuid,
    team: Uuid,
    jobs: Vec<Job>,
}

impl Batch {
    /// How many levels the model is asked about.
    pub fn started(&self) -> usize {
        self.jobs.len()
    }
}

/// How one level's run ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub run: Uuid,
    pub set: Option<Uuid>,
    pub status: &'static str,
}

/// Starts a run for `team`: looks at its levels (at most `RUN_COST_CAP`), records the ones
/// without enough evidence as `skipped_no_evidence` and writes a `running` row for each of
/// the others. Nothing is started, and nothing recorded, while the team's learning or AI
/// source is off or its setup is not saved. No model is asked and nothing is paid here.
pub async fn prepare(
    app: &AppState,
    team: Uuid,
    trigger: Trigger,
    by: Option<Uuid>,
) -> Result<Batch, DbErr> {
    let db = &app.db;
    let mut batch = Batch {
        id: Uuid::now_v7(),
        team,
        jobs: Vec::new(),
    };
    let settings = row_of(db, team).await?;
    if !settings.learn || settings.source == "off" {
        return Ok(batch);
    }
    let (Some(own), sets) = levels(db, team).await? else {
        return Ok(batch);
    };
    if own.setup_at.is_none() {
        return Ok(batch);
    }
    db.execute_raw(stmt(
        "UPDATE ai_reply_learning_runs SET status = 'failed', reason = 'interrupted', \
           finished_at = now() \
         WHERE team_id = $1 AND status = 'running' \
           AND started_at < now() - ($2 * interval '1 minute')",
        vec![team.into(), STALE_MINUTES.into()],
    ))
    .await?;
    let team_saved = reply_setup::saved(&own, false);
    let all = std::iter::once(None).chain(sets.iter().map(Some));
    for set in all.take(RUN_COST_CAP) {
        let level = set.unwrap_or(&own);
        let since = db
            .query_one_raw(stmt(
                "SELECT max(started_at) AS at FROM ai_reply_learning_runs \
                 WHERE layer_id = $1 AND status = 'done'",
                vec![level.id.into()],
            ))
            .await?
            .map(|r| r.try_get::<Option<DateTime<FixedOffset>>>("", "at"))
            .transpose()?
            .flatten();
        let evidence = gather(db, team, level.set).await?;
        let counts = evidence.counts(since);
        let who = (batch.id, team, level.id, by);
        if !counts.enough() {
            skip(db, who, trigger, counts).await?;
            continue;
        }
        let run = Uuid::now_v7();
        // The unique index on `running` rows: a level another run is on is left to it.
        let made = db
            .execute_raw(stmt(
                "INSERT INTO ai_reply_learning_runs \
                   (id, team_id, layer_id, batch_id, trigger, status, evidence, created_by) \
                 VALUES ($1, $2, $3, $4, $5, 'running', $6, $7) ON CONFLICT DO NOTHING",
                vec![
                    run.into(),
                    team.into(),
                    level.id.into(),
                    batch.id.into(),
                    trigger.name().into(),
                    serde_json::json!(counts).into(),
                    by.into(),
                ],
            ))
            .await?;
        if made.rows_affected() == 0 {
            continue;
        }
        let above = set.map(|s| reply_setup::saved(s, false));
        batch.jobs.push(Job {
            run,
            layer: level.id,
            set: level.set,
            team_layer: own.id,
            rules: combine(&team_saved, above.as_ref()),
            evidence,
        });
    }
    Ok(batch)
}

/// Records a level's run as `skipped_no_evidence`. A scheduled run that finds the level's
/// newest row already says so only moves that row to now: a quiet team's history is one
/// line, not one a day.
async fn skip(
    db: &impl ConnectionTrait,
    (batch, team, layer, by): (Uuid, Uuid, Uuid, Option<Uuid>),
    trigger: Trigger,
    counts: EvidenceCounts,
) -> Result<(), DbErr> {
    let evidence = serde_json::json!(counts);
    if trigger == Trigger::Schedule {
        let moved = db
            .execute_raw(stmt(
                "UPDATE ai_reply_learning_runs SET started_at = now(), finished_at = now(), \
                   batch_id = $2, evidence = $3 \
                 WHERE id = (SELECT id FROM ai_reply_learning_runs WHERE layer_id = $1 \
                             ORDER BY started_at DESC, id DESC LIMIT 1) \
                   AND status = 'skipped_no_evidence' AND trigger = 'schedule'",
                vec![layer.into(), batch.into(), evidence.clone().into()],
            ))
            .await?;
        if moved.rows_affected() == 1 {
            return Ok(());
        }
    }
    db.execute_raw(stmt(
        "INSERT INTO ai_reply_learning_runs \
           (id, team_id, layer_id, batch_id, trigger, status, reason, evidence, created_by, \
            finished_at) \
         VALUES ($1, $2, $3, $4, $5, 'skipped_no_evidence', 'not_enough_new_replies', $6, $7, \
           now())",
        vec![
            Uuid::now_v7().into(),
            team.into(),
            layer.into(),
            batch.into(),
            trigger.name().into(),
            evidence.into(),
            by.into(),
        ],
    ))
    .await
    .map(|_| ())
}

/// How a `running` row ends.
#[derive(Default)]
struct End {
    reason: Option<&'static str>,
    changes: Changes,
    tokens: (Option<i64>, Option<i64>),
    cost: i32,
    charged: Option<&'static str>,
    model: Option<String>,
}

async fn end(db: &impl ConnectionTrait, run: Uuid, status: &'static str, e: End) {
    let tokens = |n: Option<i64>| n.and_then(|n| i32::try_from(n).ok());
    let done = db
        .execute_raw(stmt(
            "UPDATE ai_reply_learning_runs SET status = $2, reason = $3, changes = $4, \
               input_tokens = $5, output_tokens = $6, cost = $7, charged = $8, model = $9, \
               finished_at = now() WHERE id = $1 AND status = 'running'",
            vec![
                run.into(),
                status.into(),
                e.reason.map(str::to_owned).into(),
                serde_json::json!(e.changes).into(),
                tokens(e.tokens.0).into(),
                tokens(e.tokens.1).into(),
                e.cost.into(),
                e.charged.map(str::to_owned).into(),
                e.model.into(),
            ],
        ))
        .await;
    if let Err(e) = done {
        tracing::error!(error = %e, %run, status, "learning run not closed");
    }
}

/// Asks the model for each level of `batch` and applies its answer, one level after the
/// other. Never fails: what goes wrong ends that level's run as `failed`, or, when nothing
/// is left to pay with, that level's and the remaining ones as `skipped_no_credits`.
pub async fn finish(app: &AppState, batch: Batch) -> Vec<Outcome> {
    let source = match row_of(&app.db, batch.team).await {
        Ok(r) => r.source,
        Err(e) => {
            tracing::error!(error = %e, team = %batch.team, "ai settings unreadable");
            String::new()
        }
    };
    let mut out = Vec::with_capacity(batch.jobs.len());
    // Set once nothing is left to pay with: the rest of the batch is skipped the same way.
    let mut short: Option<&'static str> = None;
    for job in &batch.jobs {
        let status = match short {
            Some(reason) => {
                let e = End {
                    reason: Some(reason),
                    ..End::default()
                };
                end(&app.db, job.run, "skipped_no_credits", e).await;
                "skipped_no_credits"
            }
            None => {
                let (status, e) = one(app, batch.team, job, &source).await;
                if status == "skipped_no_credits" {
                    short = e.reason;
                }
                end(&app.db, job.run, status, e).await;
                status
            }
        };
        out.push(Outcome {
            run: job.run,
            set: job.set,
            status,
        });
    }
    out
}

/// One level's run: pays, asks, applies. Answers the status and what to record with it.
async fn one(app: &AppState, team: Uuid, job: &Job, source: &str) -> (&'static str, End) {
    let failed = |reason: &'static str| {
        let e = End {
            reason: Some(reason),
            ..End::default()
        };
        ("failed", e)
    };
    let read = async {
        let lines = lines_of(&app.db, job.layer).await?;
        let rejected = rejected_of(&app.db, job.layer).await?;
        let inherited = match job.set {
            Some(_) => for_prompt(&app.db, job.team_layer).await?,
            None => Vec::new(),
        };
        Ok::<_, DbErr>((lines, rejected, inherited))
    };
    let (lines, rejected, inherited) = match read.await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, run = %job.run, "learned lines unreadable");
            return failed("internal");
        }
    };
    let lines: Vec<Existing> = lines
        .into_iter()
        .map(|l| Existing {
            id: l.id,
            text: l.text,
            pinned: l.pinned,
            edited: l.edited,
            verdict: Verdict::read(l.verdict.as_deref()),
        })
        .collect();
    let inherited: Vec<String> = inherited.into_iter().map(|l| l.text).collect();
    let reference = format!("ai:learn:{}", job.run);
    let paid = ai_pay_as(app, team, &reference, billing::AI_LEARNING_RUN).await;
    let AiAccess { target, paid } = match paid {
        Ok(a) => a,
        Err((_, reason @ ("no_ai_credits" | "ai_daily_cap"))) => {
            let e = End {
                reason: Some(reason),
                ..End::default()
            };
            return ("skipped_no_credits", e);
        }
        Err((_, reason)) => return failed(reason),
    };
    let level = if job.set.is_some() {
        Level::Set
    } else {
        Level::Team
    };
    let (system, user) = prompt(&Ask {
        level,
        layer: &job.rules,
        inherited: &inherited,
        lines: &lines,
        rejected: &rejected,
        evidence: &job.evidence,
    });
    let answer = app.ai.ask(&target, &system, &user, Some(RUN_TIMEOUT)).await;
    let answer = match answer {
        Ok(a) => a,
        Err(status) => {
            tracing::warn!(?status, provider = %target.provider, run = %job.run, "learning run not answered");
            ai_refund(app, team, paid, &reference, "ai learning run unanswered").await;
            return failed("ai_failed");
        }
    };
    let Some(proposed) = parse(&answer.text, lines.len()) else {
        tracing::warn!(run = %job.run, "learning run answer unreadable");
        ai_refund(app, team, paid, &reference, "ai learning run unusable").await;
        return failed("bad_answer");
    };
    let plan = decide(&lines, &proposed, (&rejected, &inherited), &job.rules);
    let changes = match apply(&app.db, team, job, plan).await {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(error = %e, run = %job.run, "learned lines not written");
            ai_refund(app, team, paid, &reference, "ai learning run unsaved").await;
            return failed("internal");
        }
    };
    // What the call was charged: nothing on the team's own key, else one AI call.
    let charged = match (source, paid.how()) {
        ("own", _) => "own_key",
        (_, Some(how)) => how,
        (_, None) => "free",
    };
    let e = End {
        reason: None,
        changes,
        tokens: (answer.input_tokens, answer.output_tokens),
        cost: i32::from(paid.how().is_some()),
        charged: Some(charged),
        model: Some(answer.model),
    };
    ("done", e)
}

/// Writes a run's plan in one transaction and answers what really changed. Every statement
/// names the state the plan was made from, so what a person did to a line while the model
/// was writing (pinned it, edited it, deleted it) stands and the run's change is dropped.
async fn apply(
    db: &DatabaseConnection,
    team: Uuid,
    job: &Job,
    plan: Plan,
) -> Result<Changes, DbErr> {
    let txn = db.begin().await?;
    // The level's row: one writer of its lines and rules at a time (`make_rule` takes it too).
    txn.execute_raw(stmt(
        "SELECT id FROM ai_reply_layers WHERE id = $1 FOR UPDATE",
        vec![job.layer.into()],
    ))
    .await?;
    let mut changes = Changes::default();
    for id in plan.remove {
        let gone = txn
            .query_one_raw(stmt(
                "UPDATE ai_reply_learned_lines SET state = 'removed', updated_at = now() \
                 WHERE id = $1 AND layer_id = $2 AND state = 'active' AND (verdict = 'wrong' \
                   OR (NOT pinned AND NOT edited AND verdict IS NULL)) RETURNING text",
                vec![id.into(), job.layer.into()],
            ))
            .await?;
        if let Some(r) = gone {
            changes.removed.push(r.try_get("", "text")?);
        }
    }
    for (id, from, to) in plan.reword {
        let done = txn
            .execute_raw(stmt(
                "UPDATE ai_reply_learned_lines SET text = $3, run_id = $4, updated_at = now() \
                 WHERE id = $1 AND layer_id = $2 AND state = 'active' AND NOT pinned \
                   AND NOT edited AND verdict IS NULL AND text = $5",
                vec![
                    id.into(),
                    job.layer.into(),
                    to.clone().into(),
                    job.run.into(),
                    from.clone().into(),
                ],
            ))
            .await?;
        if done.rows_affected() == 1 {
            changes
                .reworded
                .push(crate::reply_learning::Reworded { from, to });
        }
    }
    // A line marked right stayed: its word is used up, and the next run may look at it again.
    for id in plan.confirmed {
        txn.execute_raw(stmt(
            "UPDATE ai_reply_learned_lines SET verdict = NULL \
             WHERE id = $1 AND layer_id = $2 AND verdict = 'right'",
            vec![id.into(), job.layer.into()],
        ))
        .await?;
    }
    let active = "SELECT count(*) AS n FROM ai_reply_learned_lines \
                  WHERE layer_id = $1 AND state = 'active'";
    let row = txn
        .query_one_raw(stmt(active, vec![job.layer.into()]))
        .await?;
    let count: i64 = row.map_or(Ok(0), |r| r.try_get("", "n"))?;
    let room = MAX_LEARNED.saturating_sub(usize::try_from(count).unwrap_or(MAX_LEARNED));
    for (n, text) in plan.add.into_iter().take(room).enumerate() {
        // After every line there is; the renumbering below gives it its place.
        let position = 1000 + i32::try_from(n).unwrap_or(0);
        txn.execute_raw(stmt(
            "INSERT INTO ai_reply_learned_lines (id, team_id, layer_id, text, position, run_id) \
             VALUES ($1, $2, $3, $4, $5, $6)",
            vec![
                Uuid::now_v7().into(),
                team.into(),
                job.layer.into(),
                text.clone().into(),
                position.into(),
                job.run.into(),
            ],
        ))
        .await?;
        changes.added.push(text);
    }
    txn.execute_raw(stmt(
        "UPDATE ai_reply_learned_lines x SET position = o.n FROM \
           (SELECT id, row_number() OVER (ORDER BY position, created_at, id) AS n \
            FROM ai_reply_learned_lines WHERE layer_id = $1 AND state = 'active') o \
         WHERE x.id = o.id AND x.position <> o.n",
        vec![job.layer.into()],
    ))
    .await?;
    // Only the newest lines no longer active, and the newest runs, are kept.
    txn.execute_raw(stmt(
        "DELETE FROM ai_reply_learned_lines WHERE layer_id = $1 AND state <> 'active' \
           AND id NOT IN (SELECT id FROM ai_reply_learned_lines \
             WHERE layer_id = $1 AND state <> 'active' \
             ORDER BY updated_at DESC, id DESC LIMIT $2)",
        vec![job.layer.into(), KEPT_OFF.into()],
    ))
    .await?;
    txn.execute_raw(stmt(
        "DELETE FROM ai_reply_learning_runs WHERE layer_id = $1 AND status <> 'running' \
           AND id NOT IN (SELECT id FROM ai_reply_learning_runs WHERE layer_id = $1 \
             ORDER BY started_at DESC, id DESC LIMIT $2)",
        vec![job.layer.into(), KEPT_RUNS.into()],
    ))
    .await?;
    txn.commit().await?;
    Ok(changes)
}

/// One whole run for `team`, from the evidence to the lines: `prepare`, then `finish`.
pub async fn run_team(
    app: &AppState,
    team: Uuid,
    trigger: Trigger,
    by: Option<Uuid>,
) -> Result<Vec<Outcome>, DbErr> {
    let batch = prepare(app, team, trigger, by).await?;
    Ok(finish(app, batch).await)
}

/// The schedules `team` may pick, `off` always among them: all of them with billing off (a
/// self-hosted install) and on the team's own AI key; else `weekly` with a live plan and
/// `daily` on a plan that has it (`plans.learn_daily`, the top plan).
pub async fn allowed(app: &AppState, team: Uuid, source: &str) -> Result<Vec<&'static str>, DbErr> {
    if !app.billing_enabled || source == "own" {
        return Ok(SCHEDULES.to_vec());
    }
    let sub = billing::subscription(&app.db, team).await?;
    Ok(match sub.filter(|s| billing::live(&s.status)) {
        Some(s) if s.limits.learn_daily => SCHEDULES.to_vec(),
        Some(_) => vec!["off", "weekly"],
        None => vec!["off"],
    })
}

/// The days between scheduled runs for a team that saved `schedule` and may pick `allowed`:
/// a schedule its plan no longer has falls back to the next one it does, and `None` is no
/// scheduled run at all.
pub fn period_days(schedule: Option<&str>, allowed: &[&str]) -> Option<i32> {
    match schedule {
        Some("daily") if allowed.contains(&"daily") => Some(1),
        Some("daily" | "weekly") if allowed.contains(&"weekly") => Some(7),
        _ => None,
    }
}

/// Takes `team`'s due scheduled run, in one statement: `true` for the one caller that gets
/// it. Its next run is put a day ahead; `tick` moves it a full period once the run asked the
/// model.
pub async fn claim(db: &impl ConnectionTrait, team: Uuid) -> Result<bool, DbErr> {
    let done = db
        .execute_raw(stmt(
            "UPDATE team_ai SET learn_next_at = now() + interval '1 day' \
             WHERE team_id = $1 AND learn AND source <> 'off' AND learn_schedule IS NOT NULL \
               AND (learn_next_at IS NULL OR learn_next_at <= now())",
            vec![team.into()],
        ))
        .await?;
    Ok(done.rows_affected() == 1)
}

/// One scheduled round: the teams whose run is due, the longest waiting first, one after the
/// other until `ROUND` is over (the rest stay due for the next round). Skips while another
/// instance holds the lock, which is transaction-level as in the other ticks, so one idle
/// transaction stays open for the round.
pub async fn tick(app: &AppState) -> Result<(), DbErr> {
    let lock = app.db.begin().await?;
    let row = lock
        .query_one_raw(stmt(
            "SELECT pg_try_advisory_xact_lock($1) AS ok",
            vec![LEARN_LOCK.into()],
        ))
        .await?;
    let locked: bool = row.map_or(Ok(false), |r| r.try_get("", "ok"))?;
    if !locked {
        return Ok(());
    }
    let due = app
        .db
        .query_all_raw(stmt(
            "SELECT team_id, source, learn_schedule FROM team_ai \
             WHERE learn AND source <> 'off' AND learn_schedule IS NOT NULL \
               AND (learn_next_at IS NULL OR learn_next_at <= now()) \
             ORDER BY learn_next_at ASC NULLS FIRST, team_id LIMIT $1",
            vec![ROUND_TEAMS.into()],
        ))
        .await?;
    let until = tokio::time::Instant::now() + ROUND;
    for r in &due {
        if tokio::time::Instant::now() >= until {
            tracing::warn!("learning round out of time, the rest wait for the next");
            break;
        }
        let team: Uuid = r.try_get("", "team_id")?;
        let source: String = r.try_get("", "source")?;
        let schedule: Option<String> = r.try_get("", "learn_schedule")?;
        if let Err(e) = due_run(app, team, &source, schedule.as_deref()).await {
            tracing::warn!(error = %e, %team, "scheduled learning run failed");
        }
    }
    lock.commit().await
}

/// One due team: claimed, run when its plan still has a schedule, and its next run set.
async fn due_run(
    app: &AppState,
    team: Uuid,
    source: &str,
    schedule: Option<&str>,
) -> Result<(), DbErr> {
    if !claim(&app.db, team).await? {
        return Ok(());
    }
    let may = allowed(app, team, source).await?;
    // A plan that no longer has any schedule: nothing runs, and the claim asks again tomorrow.
    let Some(days) = period_days(schedule, &may) else {
        return Ok(());
    };
    let ran = run_team(app, team, Trigger::Schedule, None).await?;
    if ran.iter().any(|o| o.status == "done") {
        app.db
            .execute_raw(stmt(
                "UPDATE team_ai SET learn_next_at = now() + ($2 * interval '1 day') \
                 WHERE team_id = $1 AND learn_schedule IS NOT NULL",
                vec![team.into(), days.into()],
            ))
            .await?;
    }
    Ok(())
}

/// The learning runs of `team` in the calendar month (UTC) of `now` that asked the model, and
/// the AI calls they were charged: the usage view's two numbers.
pub async fn month_usage(
    db: &impl ConnectionTrait,
    team: Uuid,
    now: DateTime<Utc>,
) -> Result<(i64, i64), DbErr> {
    let row = db
        .query_one_raw(stmt(
            "SELECT count(*)::bigint AS runs, COALESCE(sum(cost), 0)::bigint AS calls \
             FROM ai_reply_learning_runs WHERE team_id = $1 AND status = 'done' \
               AND started_at >= date_trunc('month', $2::timestamptz AT TIME ZONE 'UTC') \
                 AT TIME ZONE 'UTC'",
            vec![team.into(), now.into()],
        ))
        .await?;
    match row {
        Some(r) => Ok((r.try_get("", "runs")?, r.try_get("", "calls")?)),
        None => Ok((0, 0)),
    }
}

/// One run of one level, as it is answered.
#[derive(Serialize, ToSchema)]
pub struct LearningRun {
    pub id: Uuid,
    /// The runs one trigger started (the team's level and each set's) share this.
    pub batch_id: Uuid,
    pub level: Level,
    /// The set, when `level` is `set`.
    pub set_id: Option<Uuid>,
    /// `schedule` or `manual` ("Update now").
    pub trigger: String,
    /// `running`, `done`, `skipped_no_credits`, `skipped_no_evidence` or `failed`.
    pub status: String,
    /// Why it was skipped or failed: `not_enough_new_replies`, `no_ai_credits`,
    /// `ai_daily_cap`, `ai_failed` (the model gave no answer), `bad_answer` (an answer that
    /// could not be read), `ai_off`, `no_ai_key`, `interrupted` (a restart) or `internal`.
    pub reason: Option<String>,
    pub started_at: DateTime<FixedOffset>,
    pub finished_at: Option<DateTime<FixedOffset>>,
    /// How much evidence the level had.
    pub evidence: EvidenceCounts,
    /// What the run changed in the level's lines.
    pub changes: Changes,
    /// `changes` holds something.
    pub changed: bool,
    /// The tokens the provider counted for the call, when it says so.
    pub input_tokens: Option<i32>,
    pub output_tokens: Option<i32>,
    /// The AI calls the run was charged: 1, or 0 on the team's own key, when it was skipped
    /// or when it failed (a failed run is given back).
    pub cost: i32,
    /// What paid: `plan` (the monthly allowance), `credit`, `daily_cap` (billing off: one of
    /// the team's daily calls on our key), `own_key` or `free`; null when nothing was asked.
    pub charged: Option<String>,
    pub model: Option<String>,
}

const RUN_COLS: &str = "r.id, r.batch_id, r.trigger, r.status, r.reason, r.evidence, r.changes, \
    r.input_tokens, r.output_tokens, r.cost, r.charged, r.model, r.started_at, r.finished_at, \
    l.social_set_id";

fn run(r: &QueryResult) -> Result<LearningRun, DbErr> {
    let evidence: serde_json::Value = r.try_get("", "evidence")?;
    let changes: serde_json::Value = r.try_get("", "changes")?;
    let changes: Changes = serde_json::from_value(changes).unwrap_or_default();
    let set: Option<Uuid> = r.try_get("", "social_set_id")?;
    Ok(LearningRun {
        id: r.try_get("", "id")?,
        batch_id: r.try_get("", "batch_id")?,
        level: if set.is_some() {
            Level::Set
        } else {
            Level::Team
        },
        set_id: set,
        trigger: r.try_get("", "trigger")?,
        status: r.try_get("", "status")?,
        reason: r.try_get("", "reason")?,
        started_at: r.try_get("", "started_at")?,
        finished_at: r.try_get("", "finished_at")?,
        evidence: serde_json::from_value(evidence).unwrap_or_default(),
        changed: changes.any(),
        changes,
        input_tokens: r.try_get("", "input_tokens")?,
        output_tokens: r.try_get("", "output_tokens")?,
        cost: r.try_get("", "cost")?,
        charged: r.try_get("", "charged")?,
        model: r.try_get("", "model")?,
    })
}

/// A run that changed a level's lines.
const CHANGED: &str = "AND r.status = 'done' AND r.changes <> '{}'::jsonb \
    AND jsonb_array_length(COALESCE(r.changes->'added', '[]')) \
      + jsonb_array_length(COALESCE(r.changes->'removed', '[]')) \
      + jsonb_array_length(COALESCE(r.changes->'reworded', '[]')) > 0";

/// The newest runs of the team, of one level when `layer` names it, with `more` as a further
/// condition on `r`.
async fn runs(
    db: &impl ConnectionTrait,
    (team, layer): (Uuid, Option<Uuid>),
    more: &str,
    limit: i64,
) -> Result<Vec<LearningRun>, DbErr> {
    let sql = format!(
        "SELECT {RUN_COLS} FROM ai_reply_learning_runs r \
         JOIN ai_reply_layers l ON l.id = r.layer_id \
         WHERE r.team_id = $1 AND ($2::uuid IS NULL OR r.layer_id = $2) {more} \
         ORDER BY r.started_at DESC, r.id DESC LIMIT $3"
    );
    let rows = db
        .query_all_raw(stmt(&sql, vec![team.into(), layer.into(), limit.into()]))
        .await?;
    rows.iter().map(run).collect()
}

async fn running(db: &impl ConnectionTrait, team: Uuid) -> Result<bool, DbErr> {
    let row = db
        .query_one_raw(stmt(
            "SELECT 1 AS one FROM ai_reply_learning_runs WHERE team_id = $1 \
             AND status = 'running' AND started_at >= now() - ($2 * interval '1 minute') LIMIT 1",
            vec![team.into(), STALE_MINUTES.into()],
        ))
        .await?;
    Ok(row.is_some())
}

/// The team's schedule, what it may pick and what a run costs.
#[derive(Serialize, ToSchema)]
pub struct Schedule {
    /// `off`, `weekly` or `daily`.
    pub schedule: String,
    /// The schedules this team may pick, `off` always among them. With billing on: `weekly`
    /// on every live plan, `daily` on the top plan; a self-hosted install and a team on its
    /// own AI key pick freely. Another one answers `402 plan_limit`.
    pub allowed: Vec<String>,
    /// When the next scheduled run is due; null while the schedule is off, the team's
    /// learning or AI is off, or a run is due now.
    pub next_run_at: Option<DateTime<FixedOffset>>,
    /// When "Update now" may be used again; null when it may be used now.
    pub update_now_at: Option<DateTime<FixedOffset>>,
    pub cost: LearningCost,
}

async fn schedule_of(app: &AppState, team: Uuid, settings: &Row) -> Result<Schedule, DbErr> {
    let may = allowed(app, team, &settings.source).await?;
    let row = app
        .db
        .query_one_raw(stmt(
            "SELECT count(*)::bigint AS n FROM ai_reply_layers l \
             LEFT JOIN social_sets s ON s.id = l.social_set_id \
             WHERE l.team_id = $1 AND (l.social_set_id IS NULL OR s.deleted_at IS NULL)",
            vec![team.into()],
        ))
        .await?;
    let levels: i64 = row.map_or(Ok(0), |r| r.try_get("", "n"))?;
    let wait = app
        .db
        .query_one_raw(stmt(
            "SELECT window_start + ($2 * interval '1 second') AS at FROM rate_limit_windows \
             WHERE bucket = $1 AND window_start > now() - ($2 * interval '1 second')",
            vec![
                format!("{NOW_BUCKET}:{team}").into(),
                NOW_EVERY.as_secs_f64().into(),
            ],
        ))
        .await?;
    let on = settings.learn && settings.source != "off" && settings.learn_schedule.is_some();
    Ok(Schedule {
        schedule: settings
            .learn_schedule
            .clone()
            .unwrap_or_else(|| "off".into()),
        allowed: may.iter().map(|s| (*s).to_owned()).collect(),
        next_run_at: settings.learn_next_at.filter(|_| on),
        update_now_at: wait.map(|r| r.try_get("", "at")).transpose()?,
        cost: cost(
            usize::try_from(levels).unwrap_or(1),
            &settings.source,
            app.billing_enabled,
        ),
    })
}

/// The learning run in `GET /team/ai`.
#[derive(Serialize, ToSchema)]
pub struct LearningSummary {
    pub schedule: Schedule,
    /// A run of the team is going on.
    pub running: bool,
    /// The team's newest run, of any level.
    pub last_run: Option<LearningRun>,
    /// `skipped_no_credits` or `failed` when the newest finished run ended so, to tell the
    /// owner; null otherwise.
    pub notice: Option<String>,
}

pub(super) async fn summary(
    app: &AppState,
    team: Uuid,
    settings: &Row,
) -> Result<LearningSummary, DbErr> {
    // Read first, as in `learning_of`: not running means `last_run` is the run that ended.
    let running = running(&app.db, team).await?;
    let newest = runs(&app.db, (team, None), "AND r.status <> 'running'", 1).await?;
    let last_run = newest.into_iter().next();
    let notice = last_run
        .as_ref()
        .map(|r| r.status.clone())
        .filter(|s| s == "skipped_no_credits" || s == "failed");
    Ok(LearningSummary {
        schedule: schedule_of(app, team, settings).await?,
        running,
        last_run,
        notice,
    })
}

#[derive(Serialize, ToSchema)]
pub struct LearnedLine {
    pub id: Uuid,
    /// One plain sentence, up to 200 characters.
    pub text: String,
    /// The run keeps it untouched.
    pub pinned: bool,
    /// A person changed its text: the run keeps their wording.
    pub edited: bool,
    /// `right` or `wrong`, a person's word for the next run; null for none. A line marked
    /// wrong is out of the prompt at once and removed by the next run; one marked right is
    /// kept as it is by the next run, which uses the mark up.
    pub verdict: Option<String>,
    /// The line is in the prompt of this level now.
    pub in_prompt: bool,
    /// Why it is not: `learn_off` (the team's learning is off), `marked_wrong`,
    /// `rule` (it goes against the checked rule in `rule`) or `repeated` (a rule or an
    /// earlier line already says it); null when it is.
    pub left_out: Option<String>,
    /// The rule a line with `left_out: "rule"` goes against, in the team's words.
    pub rule: Option<String>,
    /// The run that wrote or last reworded it.
    pub run_id: Option<Uuid>,
    pub created_at: DateTime<FixedOffset>,
    /// When it last changed: written, reworded, edited, pinned or marked.
    pub updated_at: DateTime<FixedOffset>,
}

#[derive(Serialize, ToSchema)]
pub struct LineLimits {
    /// Most learned lines one level holds.
    pub lines: usize,
    /// Longest line, in characters.
    pub line_chars: usize,
}

/// A set with a level of its own, in the team's answer.
#[derive(Serialize, ToSchema)]
pub struct SetLearning {
    pub set_id: Uuid,
    pub name: String,
    /// Its own learned lines.
    pub lines: i64,
    /// When a run last looked at it.
    pub last_run_at: Option<DateTime<FixedOffset>>,
}

#[derive(Serialize, ToSchema)]
pub struct Learning {
    pub level: Level,
    /// The set, when `level` is `set`.
    pub set_id: Option<Uuid>,
    /// The team's learning switch (`/team/ai`). Off: no run starts and no learned line is
    /// sent; the lines are kept and shown.
    pub learn: bool,
    /// The team saved its setup for AI replies: no run starts before.
    pub setup: bool,
    /// This level has a saved level of its own. A set without one has no learned lines of
    /// its own and no run looks at it: it follows the team.
    pub has_level: bool,
    /// The level's learned lines, in the order the prompt has them.
    pub lines: Vec<LearnedLine>,
    pub limits: LineLimits,
    /// A run of the team is going on (ask again in a few seconds).
    pub running: bool,
    /// The level's newest run.
    pub last_run: Option<LearningRun>,
    /// The level's newest run that changed its lines: "when they last changed and what".
    pub last_change: Option<LearningRun>,
    /// The level's newest runs, at most 10, newest first.
    pub history: Vec<LearningRun>,
    /// The team only: the schedule, the schedules it may pick and what a run costs.
    pub schedule: Option<Schedule>,
    /// The team only: the sets with a level of their own.
    pub sets: Vec<SetLearning>,
}

/// The answer for the team's level, or for the live set `set`.
async fn learning_of(app: &AppState, team: Uuid, set: Option<Uuid>) -> Result<Learning, DbErr> {
    let db = &app.db;
    // Read before the lines: an answer that says no run is going on then holds what the last
    // run wrote, so a client that asks until `running` is false ends on the new lines.
    let running = running(db, team).await?;
    let settings = row_of(db, team).await?;
    let mut own = reply_setup::team_level(db, team).await?;
    let mut above = match set {
        Some(id) => reply_setup::set_level(db, team, id).await?,
        None => None,
    };
    reply_setup::with_learned(db, &mut own, &mut above).await?;
    let setup = own.as_ref().is_some_and(|t| t.setup_at.is_some());
    // The layer as the prompt builds it, to say which lines are in it and which rule keeps
    // one out.
    let layer = combine(
        &own.as_ref()
            .map(|t| reply_setup::saved(t, true))
            .unwrap_or_default(),
        above.as_ref().map(|s| reply_setup::saved(s, true)).as_ref(),
    );
    let level = match set {
        Some(_) => above.as_ref(),
        None => own.as_ref(),
    };
    let stored = match level {
        Some(level) => lines_of(db, level.id).await?,
        None => Vec::new(),
    };
    let mut lines = Vec::with_capacity(stored.len());
    for l in stored {
        let sent = layer.lines.iter().any(|x| x.learned == Some(l.id));
        let rule = layer.learned_off.iter().find(|x| x.id == l.id);
        let left_out = if !settings.learn {
            Some("learn_off")
        } else if l.verdict.as_deref() == Some("wrong") {
            Some("marked_wrong")
        } else if rule.is_some() {
            Some("rule")
        } else if !sent {
            Some("repeated")
        } else {
            None
        };
        lines.push(LearnedLine {
            id: l.id,
            text: l.text,
            pinned: l.pinned,
            edited: l.edited,
            verdict: l.verdict,
            in_prompt: left_out.is_none(),
            left_out: left_out.map(str::to_owned),
            rule: rule
                .filter(|_| left_out == Some("rule"))
                .map(|x| x.rule.clone()),
            run_id: l.run,
            created_at: l.created_at,
            updated_at: l.updated_at,
        });
    }
    let layer_id = level.map(|l| l.id);
    let (history, last_change) = match layer_id {
        Some(id) => (
            runs(db, (team, Some(id)), "", HISTORY).await?,
            runs(db, (team, Some(id)), CHANGED, 1).await?,
        ),
        None => (Vec::new(), Vec::new()),
    };
    let mut sets = Vec::new();
    let mut schedule = None;
    if set.is_none() {
        schedule = Some(schedule_of(app, team, &settings).await?);
        let rows = db
            .query_all_raw(stmt(
                "SELECT s.id, s.name, \
                   (SELECT count(*) FROM ai_reply_learned_lines x \
                    WHERE x.layer_id = l.id AND x.state = 'active')::bigint AS lines, \
                   (SELECT max(r.started_at) FROM ai_reply_learning_runs r \
                    WHERE r.layer_id = l.id) AS last_run_at \
                 FROM ai_reply_layers l JOIN social_sets s ON s.id = l.social_set_id \
                 WHERE l.team_id = $1 AND s.deleted_at IS NULL \
                 ORDER BY s.is_default DESC, s.created_at, s.id",
                vec![team.into()],
            ))
            .await?;
        for r in &rows {
            sets.push(SetLearning {
                set_id: r.try_get("", "id")?,
                name: r.try_get("", "name")?,
                lines: r.try_get("", "lines")?,
                last_run_at: r.try_get("", "last_run_at")?,
            });
        }
    }
    Ok(Learning {
        level: if set.is_some() {
            Level::Set
        } else {
            Level::Team
        },
        set_id: set,
        learn: settings.learn,
        setup,
        has_level: level.is_some(),
        lines,
        limits: LineLimits {
            lines: MAX_LEARNED,
            line_chars: MAX_LEARNED_CHARS,
        },
        running,
        last_run: runs(db, (team, layer_id), "", 1)
            .await?
            .into_iter()
            .next()
            .filter(|_| layer_id.is_some()),
        last_change: last_change.into_iter().next(),
        history,
        schedule,
        sets,
    })
}

/// What the team's AI replies learned: the team's own learned lines (short plain sentences a
/// learning run wrote from the replies the team sent), which of them are in the prompt, the
/// newest runs with what each changed, the schedule with the schedules the team may pick and
/// what a run costs, and the sets that have lines of their own. Every member.
#[utoipa::path(get, path = "/team/ai/learning", tag = "billing",
    responses((status = 200, body = Learning), (status = 401, body = Error)))]
async fn show_team(State(app): State<AppState>, t: InTeam) -> Response {
    match learning_of(&app, t.team.id, None).await {
        Ok(l) => Json(l).into_response(),
        Err(e) => internal(e, "reply learning read"),
    }
}

/// One set's own learned lines and its runs. A set learns from the replies to comments of
/// its accounts and under its posts, and its lines come before the team's in the prompt; a
/// set that saved no level of its own (`has_level: false`) has none and follows the team.
/// Every member. `404` for a set that is not a live set of the team.
#[utoipa::path(get, path = "/social-sets/{id}/learning", tag = "social-sets",
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Learning), (status = 401, body = Error),
        (status = 404, body = Error)))]
async fn show_set(State(app): State<AppState>, t: InTeam, Path(id): Path<Uuid>) -> Response {
    let found = async {
        if !reply_setup::live(&app.db, t.team.id, id).await? {
            return Ok(None);
        }
        learning_of(&app, t.team.id, Some(id)).await.map(Some)
    };
    match found.await {
        Ok(Some(l)) => Json(l).into_response(),
        Ok(None) => reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => internal(e, "reply learning read"),
    }
}

/// An active line of the team with its level: the line, the level's row and the level's set.
async fn find(
    db: &impl ConnectionTrait,
    team: Uuid,
    id: Uuid,
) -> Result<Option<(LineRow, Uuid, Option<Uuid>)>, DbErr> {
    let sql = format!(
        "SELECT {LINE_COLS}, x.layer_id, l.social_set_id FROM ai_reply_learned_lines x \
         JOIN ai_reply_layers l ON l.id = x.layer_id \
         LEFT JOIN social_sets s ON s.id = l.social_set_id \
         WHERE x.id = $1 AND x.team_id = $2 AND l.team_id = $2 AND x.state = 'active' \
           AND (l.social_set_id IS NULL OR s.deleted_at IS NULL)"
    );
    let row = db
        .query_one_raw(stmt(&sql, vec![id.into(), team.into()]))
        .await?;
    row.map(|r| {
        Ok((
            line(&r)?,
            r.try_get("", "layer_id")?,
            r.try_get("", "social_set_id")?,
        ))
    })
    .transpose()
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LineInput {
    /// A new text: one plain sentence of 1 to 200 characters, with no link, address or
    /// @handle the level's instructions and rules do not hold. The line is the team's from
    /// then on (`edited`): no run rewords it.
    #[serde(default)]
    pub text: Option<String>,
    /// Pin or unpin: a pinned line is kept untouched by every run.
    #[serde(default)]
    pub pinned: Option<bool>,
    /// `right`, `wrong` or `none`, for the next run.
    #[serde(default)]
    pub verdict: Option<String>,
}

/// Changes one learned line of the team or of one of its sets: its text, whether it is
/// pinned, or the team's word on it for the next run. Owners and admins. Only the fields
/// sent change. Answers the line's whole level. `404` for a line that is not an active line
/// of the team; `422` `nothing_to_change`, `invalid_line` (empty, over 200 characters, not
/// plain text, or an address the team did not write) and `invalid_verdict`.
#[utoipa::path(patch, path = "/team/ai/learning/lines/{id}", tag = "billing",
    request_body = LineInput, params(("id" = Uuid, Path)),
    responses((status = 200, body = Learning), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
async fn update_line(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
    Body(input): Body<LineInput>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let unprocessable = |code: &str| reply(StatusCode::UNPROCESSABLE_ENTITY, code);
    if input.text.is_none() && input.pinned.is_none() && input.verdict.is_none() {
        return unprocessable("nothing_to_change");
    }
    let verdict = match input.verdict.as_deref() {
        None => None,
        Some("none") => Some(None),
        Some(v @ ("right" | "wrong")) => Some(Some(v)),
        Some(_) => return unprocessable("invalid_verdict"),
    };
    let (row, _, set) = match find(&app.db, t.team.id, id).await {
        Ok(Some(f)) => f,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "learned line read"),
    };
    let text = match &input.text {
        Some(text) => {
            // An address may come from what the team itself wrote for this level.
            let allowed = match written(&app.db, t.team.id, set).await {
                Ok(a) => a,
                Err(e) => return internal(e, "reply setup read"),
            };
            match line_ok(text, &allowed) {
                Some(line) => Some(line),
                None => return unprocessable("invalid_line"),
            }
        }
        None => None,
    };
    let edited = text.as_ref().is_some_and(|new| *new != row.text);
    let saved = app
        .db
        .execute_raw(stmt(
            "UPDATE ai_reply_learned_lines SET text = COALESCE($2, text), \
               edited = edited OR $3, pinned = COALESCE($4, pinned), \
               verdict = CASE WHEN $5 THEN $6 ELSE verdict END, updated_at = now() \
             WHERE id = $1 AND state = 'active'",
            vec![
                id.into(),
                text.into(),
                edited.into(),
                input.pinned.into(),
                verdict.is_some().into(),
                verdict.flatten().map(str::to_owned).into(),
            ],
        ))
        .await;
    if let Err(e) = saved {
        return internal(e, "learned line save");
    }
    answer(&app, t.team.id, set).await
}

/// Everything the team wrote for a level (its instructions and rules, and the team's under a
/// set's): where a learned line may take an address from.
async fn written(
    db: &impl ConnectionTrait,
    team: Uuid,
    set: Option<Uuid>,
) -> Result<String, DbErr> {
    let own = reply_setup::team_level(db, team).await?;
    let above = match set {
        Some(id) => reply_setup::set_level(db, team, id).await?,
        None => None,
    };
    let layer = combine(
        &own.as_ref()
            .map(|t| reply_setup::saved(t, false))
            .unwrap_or_default(),
        above
            .as_ref()
            .map(|s| reply_setup::saved(s, false))
            .as_ref(),
    );
    Ok(layer.text())
}

async fn answer(app: &AppState, team: Uuid, set: Option<Uuid>) -> Response {
    match learning_of(app, team, set).await {
        Ok(l) => Json(l).into_response(),
        Err(e) => internal(e, "reply learning read"),
    }
}

/// Deletes one learned line. Owners and admins. The line leaves the prompt at once and no
/// run proposes it again. Answers the line's whole level. `404` for a line that is not an
/// active line of the team.
#[utoipa::path(delete, path = "/team/ai/learning/lines/{id}", tag = "billing",
    params(("id" = Uuid, Path)),
    responses((status = 200, body = Learning), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error)))]
async fn destroy_line(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let (_, _, set) = match find(&app.db, t.team.id, id).await {
        Ok(Some(f)) => f,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "learned line read"),
    };
    let gone = app
        .db
        .execute_raw(stmt(
            "UPDATE ai_reply_learned_lines SET state = 'deleted', updated_at = now() \
             WHERE id = $1 AND state = 'active'",
            vec![id.into()],
        ))
        .await;
    if let Err(e) = gone {
        return internal(e, "learned line delete");
    }
    answer(&app, t.team.id, set).await
}

#[derive(Serialize, ToSchema)]
pub struct MadeRule {
    /// The level's rules after the line joined them, as `/reply-setup` answers them.
    pub rules: Vec<Rule>,
    /// The line's level without the line.
    pub learning: Learning,
}

/// Turns one learned line into a rule of its level: the text joins the level's rules through
/// the code that saves rules (so a wording that names a check gets it, and a rule already
/// there is not said twice) and the learned line is removed. Owners and admins. `404` for a
/// line that is not an active line of the team; `422 too_many_rules` when the level already
/// has 30.
#[utoipa::path(post, path = "/team/ai/learning/lines/{id}/rule", tag = "billing",
    params(("id" = Uuid, Path)),
    responses((status = 200, body = MadeRule), (status = 401, body = Error),
        (status = 403, body = Error), (status = 404, body = Error), (status = 422, body = Error)))]
async fn make_rule(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Path(id): Path<Uuid>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let (row, layer, set) = match find(&app.db, t.team.id, id).await {
        Ok(Some(f)) => f,
        Ok(None) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Err(e) => return internal(e, "learned line read"),
    };
    let moved = async {
        let txn = app.db.begin().await?;
        let level = txn
            .query_one_raw(stmt(
                "SELECT rules FROM ai_reply_layers WHERE id = $1 AND team_id = $2 FOR UPDATE",
                vec![layer.into(), t.team.id.into()],
            ))
            .await?;
        let Some(level) = level else {
            return Ok(Err("not_found"));
        };
        let rules: serde_json::Value = level.try_get("", "rules")?;
        let rules: Vec<Rule> = serde_json::from_value(rules).unwrap_or_default();
        if rules.len() >= MAX_RULES {
            return Ok(Err("too_many_rules"));
        }
        // The rules as they were answered, then the line: what a `PUT` of the level sends.
        let mut input: Vec<RuleInput> = rules
            .into_iter()
            .map(|r| RuleInput {
                id: Some(r.id),
                text: r.text,
                checked: r.checked,
                check: r.check,
                recognised: r.recognised,
            })
            .collect();
        input.push(RuleInput {
            id: None,
            text: row.text.clone(),
            checked: true,
            check: None,
            recognised: false,
        });
        let rules = match reply_setup::rules_from(input) {
            Ok(r) => r,
            Err(code) => return Ok(Err(code)),
        };
        // A rule is content: it finishes the level's setup, as saving it would.
        txn.execute_raw(stmt(
            "UPDATE ai_reply_layers SET rules = $2, updated_at = now(), \
               setup_by = CASE WHEN setup_at IS NULL THEN $3 ELSE setup_by END, \
               setup_at = COALESCE(setup_at, now()) WHERE id = $1",
            vec![
                layer.into(),
                serde_json::json!(rules).into(),
                t.current.0.id.into(),
            ],
        ))
        .await?;
        txn.execute_raw(stmt(
            "UPDATE ai_reply_learned_lines SET state = 'deleted', updated_at = now() \
             WHERE id = $1 AND state = 'active'",
            vec![id.into()],
        ))
        .await?;
        txn.commit().await?;
        Ok::<_, DbErr>(Ok(rules))
    };
    let rules = match moved.await {
        Ok(Ok(rules)) => rules,
        Ok(Err("not_found")) => return reply(StatusCode::NOT_FOUND, "not_found"),
        Ok(Err(code)) => return reply(StatusCode::UNPROCESSABLE_ENTITY, code),
        Err(e) => return internal(e, "learned line to rule"),
    };
    match learning_of(&app, t.team.id, set).await {
        Ok(learning) => Json(MadeRule { rules, learning }).into_response(),
        Err(e) => internal(e, "reply learning read"),
    }
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ScheduleInput {
    /// `off`, `weekly` or `daily`.
    pub schedule: String,
}

/// Sets how often the team's learning run starts by itself: `off`, `weekly` or `daily`.
/// Owners and admins. The first run of a new schedule is due at once, unless a run already
/// asked the model within the period. `422 invalid_schedule`; `402 plan_limit` (`limit:
/// "learn_schedule"`) for a schedule the plan does not have (`allowed` in the answer lists
/// the ones it does).
#[utoipa::path(put, path = "/team/ai/learning/schedule", tag = "billing",
    request_body = ScheduleInput,
    responses((status = 200, body = Schedule), (status = 401, body = Error),
        (status = 402, body = Error), (status = 403, body = Error), (status = 422, body = Error)))]
async fn update_schedule(
    _: FromWeb,
    State(app): State<AppState>,
    t: InTeam,
    Body(input): Body<ScheduleInput>,
) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let Some(schedule) = SCHEDULES.iter().find(|s| **s == input.schedule) else {
        return reply(StatusCode::UNPROCESSABLE_ENTITY, "invalid_schedule");
    };
    let saved = async {
        let settings = row_of(&app.db, t.team.id).await?;
        let may = allowed(&app, t.team.id, &settings.source).await?;
        if !may.contains(schedule) {
            return Ok(false);
        }
        let (stored, days) = match *schedule {
            "daily" => (Some("daily"), 1),
            "weekly" => (Some("weekly"), 7),
            _ => (None, 0),
        };
        // Due a period after the last run that asked the model, so at once when there is none.
        app.db
            .execute_raw(stmt(
                "INSERT INTO team_ai (team_id, learn_schedule) VALUES ($1, $2) \
                 ON CONFLICT (team_id) DO UPDATE SET learn_schedule = EXCLUDED.learn_schedule, \
                   learn_next_at = CASE WHEN $2::text IS NULL THEN NULL ELSE \
                     (SELECT max(r.started_at) + ($3 * interval '1 day') \
                      FROM ai_reply_learning_runs r \
                      WHERE r.team_id = $1 AND r.status = 'done') END, \
                   updated_at = now()",
                vec![
                    t.team.id.into(),
                    stored.map(str::to_owned).into(),
                    days.into(),
                ],
            ))
            .await?;
        Ok::<_, DbErr>(true)
    };
    match saved.await {
        Ok(true) => {}
        Ok(false) => return plan_limit(Limit::LearnSchedule),
        Err(e) => return internal(e, "learning schedule save"),
    }
    let shown = async {
        let settings = row_of(&app.db, t.team.id).await?;
        schedule_of(&app, t.team.id, &settings).await
    };
    match shown.await {
        Ok(s) => Json(s).into_response(),
        Err(e) => internal(e, "learning schedule read"),
    }
}

/// "Update now": starts a learning run for the team at once, for the same price as a
/// scheduled one. Owners and admins; once in 10 minutes a team. Answers `202` with the
/// team's level as soon as the run is started: `running` is true while the model is asked
/// (read `GET /team/ai/learning` again until it is false), and a level without enough new
/// replies is in `history` as `skipped_no_evidence` already. `422 learn_off` (the team's
/// learning is off) and `ai_off`; `409 setup_needed` until the team saved its setup; `409
/// running` while a run of the team is going on; `429 rate_limited` with `Retry-After`.
#[utoipa::path(post, path = "/team/ai/learning/run", tag = "billing",
    responses((status = 202, body = Learning), (status = 401, body = Error),
        (status = 403, body = Error), (status = 409, body = SetupNeeded),
        (status = 422, body = Error), (status = 429, body = Error)))]
async fn run_now(_: FromWeb, State(app): State<AppState>, t: InTeam) -> Response {
    if !t.role.manages() {
        return reply(StatusCode::FORBIDDEN, "forbidden");
    }
    let team = t.team.id;
    let ready = async {
        let settings = row_of(&app.db, team).await?;
        if settings.source == "off" {
            return Ok(Some(reply(StatusCode::UNPROCESSABLE_ENTITY, "ai_off")));
        }
        if !settings.learn {
            return Ok(Some(reply(StatusCode::UNPROCESSABLE_ENTITY, "learn_off")));
        }
        if !reply_setup::team_done(&app.db, team).await? {
            return Ok(Some(reply_setup::setup_needed(Level::Team, None)));
        }
        if running(&app.db, team).await? {
            return Ok(Some(reply(StatusCode::CONFLICT, "running")));
        }
        Ok::<_, DbErr>(None)
    };
    match ready.await {
        Ok(None) => {}
        Ok(Some(refused)) => return refused,
        Err(e) => return internal(e, "reply learning read"),
    }
    if let Some(wait) = NOW.wait(&app.db, team).await {
        let mut res = reply(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
        let secs = wait.as_secs().max(1).to_string();
        if let Ok(value) = header::HeaderValue::from_str(&secs) {
            res.headers_mut().insert(header::RETRY_AFTER, value);
        }
        return res;
    }
    let batch = match prepare(&app, team, Trigger::Manual, Some(t.current.0.id)).await {
        Ok(b) => b,
        Err(e) => return internal(e, "learning run start"),
    };
    let shown = learning_of(&app, team, None).await;
    if batch.started() > 0 {
        let app = app.clone();
        // The model is asked after the answer: a run can take longer than a request should.
        tokio::spawn(async move {
            finish(&app, batch).await;
        });
    }
    match shown {
        Ok(l) => (StatusCode::ACCEPTED, Json(l)).into_response(),
        Err(e) => internal(e, "reply learning read"),
    }
}

pub fn api() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(show_team))
        .routes(routes!(show_set))
        .routes(routes!(update_line, destroy_line))
        .routes(routes!(make_rule))
        .routes(routes!(update_schedule))
        .routes(routes!(run_now))
}

/// The routes of this file that Laravel's router answers (`table`).
pub fn table() -> Vec<super::table::Route> {
    use super::table::{v1, Route};
    vec![
        Route::get(
            "/v1/team/ai/learning",
            v1(super::MAX_GROUP_BODY_BYTES),
            show_team,
        ),
        Route::get(
            "/v1/social-sets/{id}/learning",
            v1(super::MAX_GROUP_BODY_BYTES),
            show_set,
        ),
        Route::patch(
            "/v1/team/ai/learning/lines/{id}",
            v1(super::MAX_GROUP_BODY_BYTES),
            update_line,
        ),
        Route::delete(
            "/v1/team/ai/learning/lines/{id}",
            v1(super::MAX_GROUP_BODY_BYTES),
            destroy_line,
        ),
        Route::post(
            "/v1/team/ai/learning/lines/{id}/rule",
            v1(super::MAX_GROUP_BODY_BYTES),
            make_rule,
        ),
        Route::put(
            "/v1/team/ai/learning/schedule",
            v1(super::MAX_GROUP_BODY_BYTES),
            update_schedule,
        ),
        Route::post(
            "/v1/team/ai/learning/run",
            v1(super::MAX_GROUP_BODY_BYTES),
            run_now,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_schedule_the_plan_lost_falls_back_or_stops() {
        let all = SCHEDULES.to_vec();
        assert_eq!(period_days(Some("daily"), &all), Some(1));
        assert_eq!(period_days(Some("weekly"), &all), Some(7));
        assert_eq!(period_days(None, &all), None);
        // Daily saved on the top plan, then a plan with weekly only, then no plan.
        assert_eq!(period_days(Some("daily"), &["off", "weekly"]), Some(7));
        assert_eq!(period_days(Some("weekly"), &["off", "weekly"]), Some(7));
        assert_eq!(period_days(Some("daily"), &["off"]), None);
        assert_eq!(period_days(Some("weekly"), &["off"]), None);
    }
}

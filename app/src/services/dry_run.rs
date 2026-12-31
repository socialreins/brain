//! "Test this automation": what an automation would do with a sample item, without sending
//! anything and without storing an inbox item or a run. It uses the same matching
//! (`automations::mismatches`), network rules (`network_limits`), `{name}` and `{page}` filling
//! and AI step (`automations::ai_write`, the same key choice, allowance and checks) as a real
//! run. Only the send, the run row and the daily cap hit are left out. A sample is always from a
//! stranger: the guard against the team's own accounts is not part of it.
use crate::database::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::{
    http::handlers::pages,
    models::{InboxItem, SocialAccount},
    state::AppState,
};

use crate::services::automations::{
    self as rules, Action, ActionResult, Conditions, Facts, Step, RUNS_PER_DAY,
};

use crate::services::connectors::x::inbox::Granted;

use crate::services::inbox::{self, Button, Via};

use crate::services::meta_rules::Clock;

use crate::services::x_automation;

/// Tests a team may run per day; each may call the AI model once per AI step.
pub const TESTS_PER_DAY: i64 = 100;
/// Longest sample text, in characters.
pub const MAX_SAMPLE_CHARS: usize = 2000;
/// Oldest a sample may be (`Sample::age_minutes`): 30 days.
pub const MAX_SAMPLE_AGE_MINUTES: u32 = 30 * 24 * 60;

pub fn quota_bucket(team_id: Uuid) -> String {
    format!("automation_test:team:{team_id}")
}

/// The item to try: what a stranger would send to `account`.
#[derive(Deserialize, ToSchema, Debug)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    /// A connected account of the team that can run automations.
    pub account_id: Uuid,
    /// The comment, mention or message, 1 to 2000 characters.
    pub text: String,
    /// The author's display name, which `{name}` and AI steps use ("there" when absent).
    #[serde(default)]
    pub author_name: Option<String>,
    /// The post the sample is under (a Bluesky `at://` URI or a Facebook or Instagram post id):
    /// what the `post_remote_ids` condition looks at, and which public page `{page}` is.
    #[serde(default)]
    pub post_remote_id: Option<String>,
    /// For a `button_clicked` trigger: the payload of the button clicked.
    #[serde(default)]
    pub button_payload: Option<String>,
    /// Bluesky only: whether the author could receive our DM (they follow the account, or allow
    /// DMs from anyone). `false` shows what a refusal does: the DM is skipped `dm_not_allowed`
    /// and the fallback public reply takes its place. Default `true`.
    #[serde(default = "yes")]
    pub author_can_dm: bool,
    /// When the sample arrives, for the weekday and hour conditions. Absent: now.
    #[serde(default)]
    pub at: Option<chrono::DateTime<chrono::Utc>>,
    /// Facebook and Instagram: how many minutes ago the comment, or the person's last message,
    /// came (0 to 43200, default 0). Meta takes a private reply to a comment within 7 days and
    /// any other message within 24 hours of the person's last, so an older one shows the refusal
    /// a real run would get (`outside_window`).
    #[serde(default)]
    pub age_minutes: u32,
    /// Facebook and Instagram, for a comment: a private reply to it already went out. Meta takes
    /// one per comment, so the DM would be skipped `already_replied`.
    #[serde(default)]
    pub private_reply_sent: bool,
}

fn yes() -> bool {
    true
}

/// One action or step as it would go.
#[derive(Serialize, ToSchema, Debug, Default, PartialEq, Eq)]
pub struct PlannedStep {
    /// `send_dm`, `reply_publicly`, `ai_send_dm`, `ai_reply_publicly`, `fallback_public_reply`,
    /// `tag_contact`, `notify_team`, `assign`, `hide_comment`, `like_comment`, `repost_comment`,
    /// `follow_back`, `stop_automations`, `wait` or `wait_for_reply` (a test goes on as if the person answered).
    #[serde(rename = "type")]
    pub kind: String,
    /// `would_send`, `would_skip`, `would_fail`, `would_tag`, `would_do` (a mail, an
    /// assignment, a moderation call or a stop), `would_wait` or `not_reached` (an earlier send
    /// of a flow did not go out, so the run ends before it).
    pub status: String,
    /// Why it would not go out, as a run's result gives it: `no_dm_access`, `dm_not_allowed`, `too_long`,
    /// `already_replied`, `no_ai_key`, `no_ai_credits`, `ai_failed`, `ai_empty`, `ai_too_long`,
    /// `ai_link`, `ai_leak`, `ai_rule`, `no_public_page`, `not_supported` (a moderation action the network
    /// or item does not take).
    pub reason: Option<String>,
    /// The final text, with `{name}` and `{page}` filled in or written by AI.
    pub text: Option<String>,
    /// A flow's buttons under a DM.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub buttons: Vec<Button>,
    /// The picture that would go just before the text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// A `wait`: how long the run would stop.
    pub wait_minutes: Option<u32>,
    /// A `tag_contact`: the tag.
    pub tag: Option<String>,
    /// An AI step: `anthropic` or `openai`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// An AI step: the model that wrote the text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Serialize, ToSchema, Debug, PartialEq)]
pub struct Outcome {
    pub trigger: String,
    /// The sample meets every condition.
    pub matched: bool,
    /// Why not, when it does not: `wrong_set`, `wrong_account`, `wrong_post`, `no_keyword`,
    /// `wrong_weekday`, `outside_hours`, `wrong_language`, `no_question` or `button_not_named`. (A sample is always its author's first comment or message, so the
    /// first-only conditions pass.)
    pub mismatches: Vec<String>,
    /// Rules that would stop it: `no_public_page` (a text holds `{page}` and the post has no
    /// live page: the automation does not run, so there are no steps), and the rules of
    /// `network_limits` for the account's network (`meta_one_private_reply`,
    /// `meta_reply_window`, `x_unsupported_trigger`, `bluesky_unsupported_trigger`,
    /// `youtube_unsupported_trigger`, `youtube_no_dm`, `linkedin_unsupported_trigger`,
    /// `linkedin_no_dm`, `linkedin_no_hide`, and for a LinkedIn account that cannot read comments
    /// yet `linkedin_needs_approval`, `linkedin_personal_profile` or `linkedin_needs_scope`, else
    /// `linkedin_no_automations` (LinkedIn's terms forbid automated replies); the steps are
    /// still listed, as a run would go as far as it can), and `paused` (the team paused its
    /// automations: no steps), and `no_ai_key`, `no_ai_credits` or `ai_failed` when a `question`
    /// condition could not be judged (no steps).
    pub blocks: Vec<String>,
    /// What a `sentiment` condition read the sample as (`positive`, `negative` or `neutral`);
    /// null when the automation has none.
    pub sentiment: Option<String>,
    /// What a person testing may want to know: `human_agent_by_hand` (Meta's 24 hour window is
    /// closed, but a person could still answer by hand until 7 days with the HUMAN_AGENT tag,
    /// which an automation never uses), `human_agent_off` (the app does not hold that feature) or
    /// `image_left_out` (this message takes no picture, so the text would go without it).
    pub notes: Vec<String>,
    pub steps: Vec<PlannedStep>,
    /// On X: what this run would cost, counting the writes that would go out (the read of the
    /// sample itself included). Absent on other networks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<x_automation::Cost>,
}

enum Part<'a> {
    Send {
        kind: &'static str,
        via: Via,
        template: &'a str,
        ai: bool,
        buttons: &'a [Button],
        image: Option<&'a str>,
    },
    Tag(&'a str),
    /// Any other action that takes no time: its kind.
    Effect(&'static str),
    /// Minutes, and whether it is a `wait_for_reply`.
    Wait(u32, bool),
}

/// The checked automation as the parts a run goes through, in order.
fn parts<'a>(actions: &'a [Action], steps: Option<&'a [Step]>) -> Vec<Part<'a>> {
    match steps {
        Some(steps) => steps
            .iter()
            .map(|s| match (s.sends(), s) {
                (Some((via, template, buttons)), _) => Part::Send {
                    kind: s.kind(),
                    via,
                    template,
                    ai: s.ai(),
                    buttons,
                    image: s.image(),
                },
                (None, Step::Wait { minutes }) => Part::Wait(*minutes, false),
                (None, Step::WaitForReply { minutes }) => Part::Wait(*minutes, true),
                (None, Step::TagContact { tag }) => Part::Tag(tag),
                (None, other) => Part::Effect(other.kind()),
            })
            .collect(),
        None => actions
            .iter()
            .map(|a| match (a.via_text(), a) {
                (Some((via, template)), _) => Part::Send {
                    kind: a.kind(),
                    via,
                    template,
                    ai: a.ai(),
                    buttons: &[],
                    image: None,
                },
                (None, Action::TagContact { tag }) => Part::Tag(tag),
                (None, other) => Part::Effect(other.kind()),
            })
            .collect(),
    }
}

fn wait_kind(for_reply: bool) -> &'static str {
    if for_reply {
        "wait_for_reply"
    } else {
        "wait"
    }
}

fn step(kind: &str, status: &str) -> PlannedStep {
    PlannedStep {
        kind: kind.into(),
        status: status.into(),
        ..Default::default()
    }
}

/// An AI step's end (`ActionResult`) as a planned step.
fn ended(r: ActionResult) -> PlannedStep {
    let status = if r.status == "failed" {
        "would_fail"
    } else {
        "would_skip"
    };
    PlannedStep {
        reason: r.reason,
        provider: r.provider,
        model: r.model,
        ..step(&r.kind, status)
    }
}

/// The trigger's item: what the sample is, stored nowhere.
fn item_of(trigger: &str, account: &SocialAccount, s: &Sample, post_id: Option<Uuid>) -> InboxItem {
    let kind = match trigger {
        "comment_received" => "comment",
        "mention_received" => "mention",
        "new_follower" => "follow",
        "like_received" => "like",
        "repost_received" => "repost",
        _ => "dm",
    };
    InboxItem {
        id: Uuid::now_v7(),
        number: 0,
        team_id: account.team_id,
        social_account_id: account.id,
        platform: account.provider.clone(),
        kind: kind.into(),
        remote_id: "sample".into(),
        remote_cid: None,
        parent_remote_id: s.post_remote_id.clone(),
        root_remote_id: s.post_remote_id.clone(),
        root_remote_cid: None,
        convo_id: None,
        post_id,
        author_id: "sample-author".into(),
        author_handle: None,
        author_name: s.author_name.clone().filter(|n| !n.trim().is_empty()),
        author_avatar: None,
        // A follow carries no text.
        text: if matches!(kind, "follow" | "like" | "repost") {
            String::new()
        } else {
            s.text.clone()
        },
        received_at: laravel::now().into(),
        state: "open".into(),
        replied_at: None,
        read_by_them_at: None,
        permalink: None,
        story_reply: trigger == "story_reply",
        story_id: None,
        story_url: None,
        button_payload: s
            .button_payload
            .clone()
            .filter(|_| trigger == "button_clicked"),
        contact_id: None,
        assigned_to: None,
        automated_at: None,
        attachments: if trigger == "story_mention" {
            serde_json::json!([{"kind": "story_mention", "url": "https://sample.invalid/story"}])
        } else {
            serde_json::json!([])
        },
        moderation: serde_json::json!({}),
        ai_draft: None,
        created_at: laravel::now().into(),
        ..InboxItem::default()
    }
}

/// How many more sends the team's daily cap takes; takes no hit.
async fn cap_room(db: &DatabaseConnection, team: Uuid) -> Result<i64, DbErr> {
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT count(*) AS n FROM rate_limit_hits \
         WHERE bucket = $1 AND created_at > now() - interval '1 day'",
        [rules::quota_bucket(team).into()],
    );
    let n: i64 = match db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "n")?,
        None => 0,
    };
    Ok((RUNS_PER_DAY - n).max(0))
}

/// The post of ours the sample hangs off, as ingest finds it.
async fn post_of(
    db: &DatabaseConnection,
    account: Uuid,
    remote: Option<&str>,
) -> Result<Option<Uuid>, DbErr> {
    let Some(remote) = remote else {
        return Ok(None);
    };
    let stmt = Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT post_id FROM post_targets WHERE social_account_id = $1 AND remote_id = $2 \
         AND share IS DISTINCT FROM 'repost' \
         LIMIT 1",
        [account.into(), remote.to_owned().into()],
    );
    match db.query_one_raw(stmt).await? {
        Some(r) => r.try_get("", "post_id"),
        None => Ok(None),
    }
}

/// What the checked automation would do with the sample. Spends AI like a real run when a step
/// writes with AI and the run would reach it.
pub async fn test(
    app: &AppState,
    account: &SocialAccount,
    (trigger, cond, actions, steps, fallback): (
        &str,
        &Conditions,
        &[Action],
        Option<&[Step]>,
        Option<&str>,
    ),
    sample: &Sample,
) -> Result<Outcome, DbErr> {
    let db = &app.db;
    let post_id = post_of(db, account.id, sample.post_remote_id.as_deref()).await?;
    let item = item_of(trigger, account, sample, post_id);
    let sets = rules::live_set_ids(db, account.id).await?;
    let facts = Facts {
        account_id: account.id,
        account_sets: &sets,
        platform: item.platform.as_str(),
        parent: item.parent_remote_id.as_deref(),
        root: item.root_remote_id.as_deref(),
        text: &item.text,
        first_from_author: true,
        first_message: true,
        now: sample.at.unwrap_or_else(chrono::Utc::now),
    };
    let mut mismatches = rules::mismatches(cond, &facts);
    if trigger == "button_clicked"
        && !item
            .button_payload
            .as_ref()
            .is_some_and(|p| cond.payloads.contains(p))
    {
        mismatches.push("button_not_named");
    }
    let mut out = Outcome {
        trigger: trigger.into(),
        matched: mismatches.is_empty(),
        mismatches: mismatches.into_iter().map(Into::into).collect(),
        blocks: Vec::new(),
        sentiment: None,
        notes: Vec::new(),
        cost: None,
        steps: Vec::new(),
    };
    if !out.matched {
        return Ok(out);
    }
    // Read last, as a run does, and spent like one.
    if !cond.sentiment.is_empty() && !rules::team_paused(db, item.team_id).await? {
        let reference = format!("ai:test:{}", Uuid::now_v7());
        match rules::read_sentiment(app, account, &item, &reference).await {
            Ok(label) => {
                out.sentiment = Some(label.into());
                if !cond.sentiment.iter().any(|i| i == label) {
                    out.matched = false;
                    out.mismatches.push("sentiment_mismatch".into());
                    return Ok(out);
                }
            }
            Err(r) => {
                out.blocks
                    .push(r.reason.unwrap_or_else(|| "ai_failed".into()));
                return Ok(out);
            }
        }
    }
    let provider = [account.provider.as_str()];
    // `invalid_text` here is an estimate for the longest possible name; the real text is checked below.
    match rules::network_limits(trigger, &provider, actions, steps) {
        // A picture this message cannot take stops nothing: the text goes, and a note says so.
        Err("images_not_supported" | "meta_image_needs_reply") => {}
        Err(code) if code != "invalid_text" => out.blocks.push(code.into()),
        _ => {}
    }
    // Nothing runs on a LinkedIn account (see `linkedin_inbox::automations_of`): the test still
    // shows what a run would do, and says so.
    if account.provider == "linkedin" {
        let on = app.connectors.linkedin.community_api();
        let c = crate::services::linkedin_inbox::automations_of(on, &account.meta);
        out.blocks.push(c.code().into());
    }
    let parts = parts(actions, steps);
    let holds = |t: &str| t.contains("{page}");
    let needs_page = parts
        .iter()
        .any(|p| matches!(p, Part::Send { template, .. } if holds(template)));
    let wants_page = needs_page || fallback.is_some_and(holds);
    let page = match item.post_id {
        Some(post) if wants_page => pages::address(app, item.team_id, post).await?,
        _ => None,
    };
    if needs_page && page.is_none() {
        out.blocks.push("no_public_page".into());
    }
    if out.blocks.iter().any(|b| b == "no_public_page") {
        return Ok(out);
    }
    // A paused team sends nothing, so there is nothing to show beyond the reason.
    if rules::team_paused(db, item.team_id).await? {
        out.blocks.push("paused".into());
        return Ok(out);
    }
    // Last, as in a run, so the model is never paid for a sample that stops sooner: a question
    // mark needs no AI call, any other text is judged and counted against the allowance.
    if cond.question {
        match rules::asks_question(app, &item, Uuid::now_v7()).await {
            Ok(true) => {}
            Ok(false) => {
                out.matched = false;
                out.mismatches.push("no_question".into());
                return Ok(out);
            }
            Err(why) => {
                out.blocks.push(why.into());
                return Ok(out);
            }
        }
    }
    let room = cap_room(db, item.team_id).await?;
    let meta = matches!(account.provider.as_str(), "facebook" | "instagram")
        .then(|| Clock::new(trigger, sample.age_minutes, sample.private_reply_sent));
    let walked = Walk {
        flow: steps.is_some(),
        fallback,
        page,
        room,
        dm_open: sample.author_can_dm,
        meta,
        human_agent: app.connectors.meta.human_agent(),
    };
    let (planned, notes) = walk(app, account, &item, &parts, walked).await;
    out.steps = planned;
    out.notes = notes;
    if account.provider == "x" {
        let acts = |k: &str| matches!(k, "like_comment" | "hide_comment" | "repost_comment");
        let writes = out.steps.iter().filter(|s| {
            (s.status == "would_send" && !acts(&s.kind))
                || (s.status == "would_do" && acts(&s.kind))
        });
        out.cost = Some(x_automation::priced(trigger, writes.count() as u32));
    }
    Ok(out)
}

/// Plays the parts as a run does: a flow stops at its first send that would not go out, a list
/// of actions tries each, then the fallback reply when a DM was refused and nothing replied.
struct Walk<'a> {
    flow: bool,
    fallback: Option<&'a str>,
    page: Option<String>,
    /// Sends the team's daily cap still takes; a send past it would be skipped `daily_cap`.
    room: i64,
    /// Bluesky: the author could take our DM (`Sample::author_can_dm`).
    dm_open: bool,
    /// Facebook and Instagram: Meta's windows (`meta_rules`).
    meta: Option<Clock>,
    human_agent: bool,
}

async fn walk(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    parts: &[Part<'_>],
    Walk {
        flow,
        fallback,
        page,
        room,
        dm_open,
        mut meta,
        human_agent,
    }: Walk<'_>,
) -> (Vec<PlannedStep>, Vec<String>) {
    let mut notes: Vec<String> = Vec::new();
    let mut sends = 0;
    let mut out: Vec<PlannedStep> = Vec::new();
    let mut stopped = false;
    for part in parts {
        if stopped {
            let (kind, tag, wait) = match part {
                Part::Send { kind, .. } => (*kind, None, None),
                Part::Tag(t) => ("tag_contact", Some(t.to_string()), None),
                Part::Effect(kind) => (*kind, None, None),
                Part::Wait(m, reply) => (wait_kind(*reply), None, Some(*m)),
            };
            out.push(PlannedStep {
                tag,
                wait_minutes: wait,
                ..step(kind, "not_reached")
            });
            continue;
        }
        match part {
            Part::Tag(tag) => out.push(PlannedStep {
                tag: Some((*tag).to_owned()),
                ..step("tag_contact", "would_tag")
            }),
            Part::Effect(kind) => out.push(effect_step(kind, account, item, app).await),
            Part::Wait(minutes, reply) => {
                if let Some(clock) = meta.as_mut() {
                    clock.wait(*minutes, *reply);
                }
                out.push(PlannedStep {
                    wait_minutes: Some(*minutes),
                    ..step(wait_kind(*reply), "would_wait")
                });
            }
            Part::Send {
                kind,
                via,
                template,
                ai,
                buttons,
                image,
            } => {
                sends += 1;
                let planned = if sends > room {
                    PlannedStep {
                        reason: Some("daily_cap".into()),
                        ..step(kind, "would_skip")
                    }
                } else {
                    let send = (*kind, *via, *template, *ai, *buttons);
                    let shown = meta.as_ref().is_some_and(Clock::takes_picture);
                    let planned =
                        plan_send(app, account, item, send, (page.as_deref(), dm_open)).await;
                    // As `send` does: the text is checked first, then Meta's windows, and a private
                    // reply is used up only once it would go out.
                    let refusal = meta
                        .as_mut()
                        .filter(|_| *via == Via::Dm && planned.status == "would_send")
                        .and_then(|c| c.dm(human_agent).err());
                    match refusal {
                        Some(no) => {
                            notes.extend(no.note.map(String::from).filter(|n| !notes.contains(n)));
                            PlannedStep {
                                reason: Some(no.reason.into()),
                                ..step(kind, "would_skip")
                            }
                        }
                        None if planned.status == "would_send" && image.is_some() => {
                            let note = "image_left_out".to_owned();
                            if !shown && !notes.contains(&note) {
                                notes.push(note);
                            }
                            PlannedStep {
                                image: image.filter(|_| shown).map(str::to_owned),
                                ..planned
                            }
                        }
                        None => planned,
                    }
                };
                stopped = flow && planned.status != "would_send";
                out.push(planned);
            }
        }
    }
    let refused = |r: &PlannedStep| {
        matches!(r.kind.as_str(), "send_dm" | "ai_send_dm")
            && r.status != "would_send"
            && matches!(
                r.reason.as_deref(),
                Some("no_dm_access" | "dm_not_allowed" | "outside_window" | "already_replied")
            )
    };
    let replied = |r: &PlannedStep| {
        matches!(r.kind.as_str(), "reply_publicly" | "ai_reply_publicly")
            && r.status == "would_send"
    };
    if let (false, Some(f), true, false) = (
        flow,
        fallback,
        out.iter().any(refused),
        out.iter().any(replied),
    ) {
        let kind = "fallback_public_reply";
        let planned = if sends + 1 > room {
            PlannedStep {
                reason: Some("daily_cap".into()),
                ..step(kind, "would_skip")
            }
        } else {
            let send = (kind, Via::Public, f, false, &[][..]);
            plan_send(app, account, item, send, (page.as_deref(), dm_open)).await
        };
        // As `act` does: a fallback that goes out answers the comment, so a draft held beside it
        // would be paid for and dropped.
        if planned.status == "would_send" {
            for held in out.iter_mut().filter(|s| s.kind == "ai_draft_reply") {
                held.status = "would_skip".into();
                held.reason = Some("already_replied".into());
            }
        }
        out.push(planned);
    }
    (out, notes)
}

/// A mail, an assignment, a moderation call or a stop as it would go: a moderation call the
/// network or the item does not take is skipped (`not_supported`), as a run records it.
async fn effect_step(
    kind: &str,
    account: &SocialAccount,
    item: &InboxItem,
    app: &AppState,
) -> PlannedStep {
    // On X a like, repost or hide is a write X bills: the budget, the credits and the scopes stop
    // it as in a run.
    if account.provider == "x" && matches!(kind, "hide_comment" | "like_comment" | "repost_comment")
    {
        let g = Granted::of(account.meta["scope"].as_str());
        let fits = match kind {
            "hide_comment" => item.kind == "comment",
            _ => matches!(item.kind.as_str(), "comment" | "mention"),
        };
        let why = if !fits {
            Some("not_supported")
        } else if (kind == "like_comment" && !g.like) || (kind == "hide_comment" && !g.hide) {
            Some("x_reconnect_required")
        } else {
            match x_automation::blocked(app, account).await {
                Ok(why) => why,
                Err(_) => Some("internal"),
            }
        };
        return match why {
            Some(why) => PlannedStep {
                reason: Some(why.into()),
                ..step(kind, "would_skip")
            },
            None => step(kind, "would_do"),
        };
    }
    // LinkedIn likes a comment as the Page; it cannot hide, repost or follow back.
    if account.provider == "linkedin"
        && matches!(
            kind,
            "hide_comment" | "like_comment" | "repost_comment" | "follow_back"
        )
    {
        return match (kind, item.kind.as_str()) {
            ("like_comment", "comment") => step(kind, "would_do"),
            _ => PlannedStep {
                reason: Some("not_supported".into()),
                ..step(kind, "would_skip")
            },
        };
    }
    // Threads hides a reply directly under our post, as a run does; it has no like for an app.
    if account.provider == "threads"
        && matches!(
            kind,
            "hide_comment" | "like_comment" | "repost_comment" | "follow_back"
        )
    {
        let nested = item.parent_remote_id != item.root_remote_id;
        let why = match kind {
            "hide_comment" if item.kind != "comment" => Some("not_supported"),
            "hide_comment" if nested => Some("threads_nested"),
            "hide_comment" => None,
            "like_comment" => Some("threads_no_like"),
            _ => Some("not_supported"),
        };
        return match why {
            Some(why) => PlannedStep {
                reason: Some(why.into()),
                ..step(kind, "would_skip")
            },
            None => step(kind, "would_do"),
        };
    }
    // Like, repost and follow back on Bluesky are the inbox buttons' own: they go on a Bluesky account.
    let bluesky = account.provider == "bluesky";
    if matches!(kind, "repost_comment" | "follow_back") || (kind == "like_comment" && bluesky) {
        return if bluesky {
            step(kind, "would_do")
        } else {
            PlannedStep {
                reason: Some("not_supported".into()),
                ..step(kind, "would_skip")
            }
        };
    }
    let moderation = matches!(kind, "hide_comment" | "like_comment");
    let can = crate::services::meta_inbox::moderations(item);
    let wanted = if kind == "hide_comment" {
        "hide"
    } else {
        "like"
    };
    if moderation && !can.contains(&wanted) {
        return PlannedStep {
            reason: Some("not_supported".into()),
            ..step(kind, "would_skip")
        };
    }
    step(kind, "would_do")
}

/// One send: its final text, or why it would not go out. An AI step is not written when the
/// send could not go anyway (a run would spend the call first).
async fn plan_send(
    app: &AppState,
    account: &SocialAccount,
    item: &InboxItem,
    (kind, via, template, ai, buttons): (&str, Via, &str, bool, &[Button]),
    (page, dm_open): (Option<&str>, bool),
) -> PlannedStep {
    if via == Via::Dm && account.provider == "linkedin" {
        // LinkedIn gives apps no messaging: only a public reply can answer a comment.
        return PlannedStep {
            reason: Some("linkedin_no_dm".into()),
            ..step(kind, "would_skip")
        };
    }
    if via == Via::Dm && account.provider == "mastodon" {
        // Only a public reply goes out on Mastodon from here.
        return PlannedStep {
            reason: Some("mastodon_no_dm".into()),
            ..step(kind, "would_skip")
        };
    }
    if via == Via::Dm && account.provider == "threads" {
        // Threads has no DM and no private reply: only a public reply can answer.
        return PlannedStep {
            reason: Some("threads_no_dm".into()),
            ..step(kind, "would_skip")
        };
    }
    if via == Via::Dm && account.provider == "youtube" {
        // YouTube has no DM and no private reply: only a public reply can answer a comment.
        return PlannedStep {
            reason: Some("youtube_no_dm".into()),
            ..step(kind, "would_skip")
        };
    }
    let bluesky_dm = via == Via::Dm && account.provider == "bluesky";
    let no_dm = bluesky_dm && !account.dm_access;
    // What Bluesky and X answer a send to someone who neither follows us nor allows DMs from
    // anyone.
    let refused =
        via == Via::Dm && matches!(account.provider.as_str(), "bluesky" | "x") && !dm_open;
    let skipped = |reason: &str| PlannedStep {
        reason: Some(reason.into()),
        ..step(kind, "would_skip")
    };
    // X stops an automation when the budget or the credits are used up, or the DM scope is
    // missing; the test says so as a run would.
    if account.provider == "x" {
        match x_automation::blocked(app, account).await {
            Ok(Some(why)) => return skipped(why),
            Ok(None) => {}
            Err(_) => return skipped("internal"),
        }
        if via == Via::Dm && !Granted::of(account.meta["scope"].as_str()).dms {
            return skipped("x_reconnect_required");
        }
    }
    if ai {
        if no_dm {
            return skipped("no_dm_access");
        }
        let reference = format!("ai:test:{}", Uuid::now_v7());
        return match rules::ai_write(app, account, item, (kind, via, template), &reference).await {
            // A run writes first and only then learns the person refuses: the call is spent.
            Ok(w) => PlannedStep {
                text: Some(w.text),
                provider: Some(w.provider),
                model: w.model,
                reason: refused.then(|| "dm_not_allowed".into()),
                ..step(kind, if refused { "would_skip" } else { "would_send" })
            },
            Err(r) => ended(r),
        };
    }
    let Some(template) = rules::with_page(template, page) else {
        return skipped("no_public_page");
    };
    let (text, _) = rules::render(&template, item.author_name.as_deref());
    // Facebook and Instagram send the buttons beside the text, Bluesky as numbered lines.
    let meta = matches!(account.provider.as_str(), "facebook" | "instagram");
    let sent = if meta {
        text.clone()
    } else {
        inbox::numbered(&text, buttons)
    };
    if !inbox::fits_for(account, via, &sent) {
        return PlannedStep {
            reason: Some("too_long".into()),
            text: Some(text),
            ..step(kind, "would_fail")
        };
    }
    if no_dm {
        return skipped("no_dm_access");
    }
    if refused {
        return PlannedStep {
            text: Some(sent),
            ..skipped("dm_not_allowed")
        };
    }
    PlannedStep {
        text: Some(sent),
        buttons: if meta { buttons.to_vec() } else { Vec::new() },
        ..step(kind, "would_send")
    }
}

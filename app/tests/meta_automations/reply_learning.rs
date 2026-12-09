//! The learning run and learned lines for AI replies (decision 0037 in ArchBoss, step 3):
//! `/v1/team/ai/learning`, `/v1/social-sets/{id}/learning`, the schedule and "Update now". A
//! run writes lines from the team's own replies, a person's lines survive it, a line marked
//! wrong goes for good, learned lines are the weakest part of the prompt and never go against
//! a checked rule, and a run is paid like one suggestion a level, capped at ten.
use axum::http::StatusCode;
use sea_orm::{ConnectionTrait, TransactionTrait};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use uuid::Uuid;

use serial_test::serial;
use socialreins_brain::controllers::reply_learning::{claim, run_team, tick, Trigger, LEARN_LOCK};

use super::support::*;

const LEARNING: &str = "/v1/team/ai/learning";
const SETUP: &str = "/v1/team/ai/reply-setup";
const PREVIEW: &str = "/v1/team/ai/reply-setup/preview";
const SCHEDULE: &str = "/v1/team/ai/learning/schedule";
const RUN: &str = "/v1/team/ai/learning/run";
const FINE: [&str; 3] = ["Thanks!", "Glad you like it.", "See you soon."];

fn set_path(set: Uuid) -> String {
    format!("/v1/social-sets/{set}/learning")
}

fn line_path(id: &Value) -> String {
    format!("{LEARNING}/lines/{}", id.as_str().unwrap())
}

/// A team with our key and suggestions on, set up, whose learning is on (the default). With
/// `billing` its plan and credits pay; without, our key's daily allowance.
async fn team_with(billing: bool) -> Env {
    let e = env_with(Opts {
        ai_key: true,
        billing,
        ..Opts::default()
    })
    .await;
    e.put(
        "/v1/team/ai",
        json!({"source": "ours", "tone": "Playful, short",
            "features": {"comment_replies": {"mode": "suggest"}}}),
    )
    .await
    .assert_status_ok();
    // No other team's schedule is due in this database: a round is this team's alone.
    e.sql(&format!(
        "UPDATE team_ai SET learn_schedule = NULL WHERE team_id <> '{}'",
        e.team
    ))
    .await;
    e
}

/// Six letters of the team code alphabet, for a second team written straight into the table.
fn team_code() -> String {
    Uuid::new_v4()
        .as_bytes()
        .iter()
        .take(6)
        .map(|b| char::from(b"23456789abcdefghjkmnpqrstuvwxyz"[usize::from(*b) % 31]))
        .collect()
}

async fn team() -> Env {
    team_with(false).await
}

/// What the model answers a run: `(id, text)` pairs as the run's JSON.
fn answer(lines: &[(Option<&str>, &str)]) -> String {
    let lines: Vec<Value> = lines
        .iter()
        .map(|(id, text)| json!({"id": id, "text": text}))
        .collect();
    json!({ "lines": lines }).to_string()
}

fn new_lines(texts: &[&str]) -> String {
    let lines: Vec<(Option<&str>, &str)> = texts.iter().map(|t| (None, *t)).collect();
    answer(&lines)
}

/// A reply of the team to a new comment, tagged with where it came from.
async fn sent(e: &Env, comment: &str, origin: &str, text: &str, from: Option<(Uuid, i16)>) {
    let item = e.store_item(&digits(), comment).await;
    sent_to(e, item.id, origin, text, from).await;
}

async fn sent_to(e: &Env, item: Uuid, origin: &str, text: &str, from: Option<(Uuid, i16)>) {
    let (set, index) = match from {
        Some((set, index)) => (format!("'{set}'"), index.to_string()),
        None => ("NULL".into(), "NULL".into()),
    };
    e.sql(&format!(
        "INSERT INTO inbox_replies (id, inbox_item_id, kind, text, origin, suggestion_set_id, \
           suggestion_index) \
         VALUES (gen_random_uuid(), '{item}', 'public', '{text}', '{origin}', {set}, {index})"
    ))
    .await;
}

/// A kept set of suggestions for a new comment, with the Regenerate note that produced it.
async fn shown(e: &Env, comment: &str, suggested: Value, note: Option<&str>) -> (Uuid, Uuid) {
    let item = e.store_item(&digits(), comment).await;
    let id = Uuid::now_v7();
    let note = note.map_or("NULL".to_owned(), |n| format!("'{n}'"));
    e.sql(&format!(
        "INSERT INTO ai_reply_suggestion_sets \
           (id, team_id, social_account_id, inbox_item_id, suggested, feedback) \
         VALUES ('{id}', '{}', '{}', '{}', '{suggested}', {note})",
        e.team, e.account.id, item.id
    ))
    .await;
    (id, item.id)
}

/// `n` replies typed by hand.
async fn typed(e: &Env, n: usize) {
    for i in 0..n {
        sent(
            e,
            &format!("question {i}?"),
            "manual",
            &format!("typed answer {i}."),
            None,
        )
        .await;
    }
}

/// Enough evidence of every kind for a first run: 6 typed replies, one edited suggestion,
/// one sent as it was, and a Regenerate note.
async fn evidence(e: &Env) {
    typed(e, 6).await;
    let (set, item) = shown(
        e,
        "love the frame",
        json!(["Thank you so much for your kind words!", "Thanks a lot."]),
        None,
    )
    .await;
    sent_to(
        e,
        item,
        "ai_edited",
        "thanks! which colour?",
        Some((set, 0)),
    )
    .await;
    let (set, item) = shown(
        e,
        "open on sunday?",
        json!(["Yes, 10 to 4.", "We sure are open on Sundays, come by."]),
        Some("shorter, no exclamation marks"),
    )
    .await;
    sent_to(e, item, "ai", "Yes, 10 to 4.", Some((set, 0))).await;
}

async fn run(e: &Env) -> Vec<&'static str> {
    let ran = run_team(&e.state, e.team, Trigger::Manual, None)
        .await
        .unwrap();
    ran.into_iter().map(|o| o.status).collect()
}

/// The texts of a level's learned lines, in order.
fn texts(learning: &Value) -> Vec<String> {
    learning["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["text"].as_str().unwrap().to_owned())
        .collect()
}

fn line<'a>(learning: &'a Value, text: &str) -> &'a Value {
    learning["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["text"] == text)
        .unwrap_or_else(|| panic!("no line {text}: {learning}"))
}

fn code_of(res: &axum_test::TestResponse) -> (u16, Value) {
    (
        res.status_code().as_u16(),
        res.json::<Value>()["error"].clone(),
    )
}

/// The instructions and the message of the model's last call.
fn asked(e: &Env) -> (String, String) {
    let body = e.mock.ai_asked.lock().unwrap().last().unwrap().1.clone();
    let body: Value = serde_json::from_str(&body).unwrap();
    (
        body["system"].as_str().unwrap().to_owned(),
        body["messages"][0]["content"].as_str().unwrap().to_owned(),
    )
}

fn calls(e: &Env) -> usize {
    e.mock.ai_calls.load(Ordering::SeqCst)
}

/// A new set of the team that holds `account`, with a saved level of its own.
async fn new_set(e: &Env, name: &str) -> Uuid {
    let res = e.post("/v1/social-sets", json!({"name": name})).await;
    assert_eq!(res.status_code(), StatusCode::CREATED, "{}", res.text());
    let id: Uuid = res.json::<Value>()["id"].as_str().unwrap().parse().unwrap();
    e.sql(&format!(
        "INSERT INTO social_account_social_set (social_account_id, social_set_id) \
         VALUES ('{}', '{id}')",
        e.account.id
    ))
    .await;
    e.put(
        &format!("/v1/social-sets/{id}/reply-setup"),
        json!({"none": true}),
    )
    .await
    .assert_status_ok();
    id
}

/// A learned line written straight into a level, as a run would have.
async fn add_line(e: &Env, set: Option<Uuid>, text: &str) {
    let level = set.map_or("IS NULL".to_owned(), |s| format!("= '{s}'"));
    e.sql(&format!(
        "INSERT INTO ai_reply_learned_lines (id, team_id, layer_id, text, position) \
         SELECT gen_random_uuid(), l.team_id, l.id, '{text}', \
           (SELECT count(*) FROM ai_reply_learned_lines x WHERE x.layer_id = l.id) + 1 \
         FROM ai_reply_layers l WHERE l.team_id = '{}' AND l.social_set_id {level}",
        e.team
    ))
    .await;
}

async fn runs(e: &Env, more: &str) -> i64 {
    e.count(&format!(
        "SELECT count(*) AS n FROM ai_reply_learning_runs WHERE team_id = '{}' {more}",
        e.team
    ))
    .await
}

/// A run asks the model once with the team's own replies, weighted and fenced, writes the
/// lines it answers, and records what it had, what it changed and what it cost. With nothing
/// new since, the next run asks nobody.
#[tokio::test]
#[serial]
async fn a_run_writes_lines_from_the_teams_own_replies() {
    let e = team().await;
    e.put(
        SETUP,
        json!({"instructions": "We sell bikes.", "rules": [{"text": "No em dashes"}]}),
    )
    .await
    .assert_status_ok();
    // Before anything was learned.
    let empty = e.get(LEARNING).await.json::<Value>();
    assert_eq!(empty["level"], "team");
    assert_eq!(
        (&empty["learn"], &empty["setup"]),
        (&json!(true), &json!(true))
    );
    assert_eq!(empty["lines"], json!([]));
    assert_eq!(empty["limits"], json!({"lines": 12, "line_chars": 200}));
    assert_eq!(empty["last_run"], Value::Null);
    assert_eq!(empty["history"], json!([]));
    assert_eq!(empty["schedule"]["schedule"], "off");

    evidence(&e).await;
    // Another team's reply is never read.
    let other = Uuid::now_v7();
    e.sql(&format!(
        "INSERT INTO teams (id, name, code) VALUES ('{other}', 'other', '{}')",
        team_code()
    ))
    .await;
    let theirs = new_account(&e.state, &e.db, other, "facebook", &digits()).await;
    let item = e
        .item_on(&theirs, &digits(), "their comment", "202_post")
        .await;
    sent_to(&e, item.id, "manual", "ANOTHER TEAMS REPLY", None).await;

    *e.mock.ai_reply.lock().unwrap() = new_lines(&[
        "Replies are short and casual.",
        "Often ends with a question.",
    ]);
    assert_eq!(run(&e).await, vec!["done"]);
    assert_eq!(calls(&e), 1);
    let (system, user) = asked(&e);
    assert!(system.contains("Answer with JSON only"), "{system}");
    assert!(user.starts_with("<level>team</level>\n\n<team_instructions>\n"));
    assert!(user.contains("<instructions from=\"team\">\nWe sell bikes.\n</instructions>"));
    assert!(user.contains("<rule from=\"team\">No em dashes</rule>"));
    assert!(user.contains("<evidence typed=\"6\" edited=\"1\" picked=\"1\" notes=\"1\">"));
    assert!(user.contains("<reply><to>question 5?</to><sent>typed answer 5.</sent></reply>"));
    assert!(user.contains(
        "<reply><to>love the frame</to><suggested>Thank you so much for your kind words!\
         </suggested><sent>thanks! which colour?</sent></reply>"
    ));
    assert!(user.contains(
        "<set><to>open on sunday?</to><sent>Yes, 10 to 4.</sent>\
         <skipped>We sure are open on Sundays, come by.</skipped></set>"
    ));
    assert!(user.contains("<note>shorter, no exclamation marks</note>"));
    assert!(
        !user.contains("ANOTHER TEAMS REPLY"),
        "only this team's rows"
    );

    let got = e.get(LEARNING).await.json::<Value>();
    assert_eq!(
        texts(&got),
        vec![
            "Replies are short and casual.",
            "Often ends with a question."
        ]
    );
    let first = &got["lines"][0];
    assert_eq!(
        (&first["pinned"], &first["edited"], &first["verdict"]),
        (&json!(false), &json!(false), &Value::Null)
    );
    assert_eq!(
        (&first["in_prompt"], &first["left_out"]),
        (&json!(true), &Value::Null)
    );
    let last = &got["last_run"];
    assert_eq!(first["run_id"], last["id"]);
    assert_eq!(
        (&last["status"], &last["trigger"]),
        (&json!("done"), &json!("manual"))
    );
    assert_eq!(
        (&last["level"], &last["set_id"]),
        (&json!("team"), &Value::Null)
    );
    assert_eq!(
        last["evidence"],
        json!({"typed": 6, "edited": 1, "picked": 1, "notes": 1, "new": 9})
    );
    assert_eq!(
        last["changes"],
        json!({"added": ["Replies are short and casual.", "Often ends with a question."],
            "removed": [], "reworded": []})
    );
    assert_eq!(last["changed"], true);
    assert_eq!(
        (&last["cost"], &last["charged"]),
        (&json!(1), &json!("daily_cap"))
    );
    assert_eq!(
        (&last["input_tokens"], &last["output_tokens"]),
        (&json!(1200), &json!(80))
    );
    assert!(last["model"].is_string() && last["finished_at"].is_string());
    assert_eq!(got["last_change"]["id"], last["id"]);
    assert_eq!(got["history"].as_array().unwrap().len(), 1);
    assert_eq!(got["running"], false);
    let bucket = format!("ai-own:team:{}", e.team);
    assert_eq!(
        e.count_hits(&bucket).await,
        1,
        "one call of the daily allowance"
    );

    // Nothing new since: nobody is asked and nothing is charged, and it is on record.
    assert_eq!(run(&e).await, Vec::<&str>::new());
    assert_eq!(calls(&e), 1);
    assert_eq!(e.count_hits(&bucket).await, 1);
    let got = e.get(LEARNING).await.json::<Value>();
    let last = &got["last_run"];
    assert_eq!(last["status"], "skipped_no_evidence");
    assert_eq!(last["reason"], "not_enough_new_replies");
    assert_eq!(
        (&last["cost"], &last["evidence"]["new"]),
        (&json!(0), &json!(0))
    );
    assert_eq!(
        got["last_change"]["status"], "done",
        "the lines last changed then"
    );
    assert_eq!(got["history"].as_array().unwrap().len(), 2);
    assert_eq!(texts(&got).len(), 2);

    // An answer that is no JSON: failed, given back, the lines as they were.
    typed(&e, 3).await;
    *e.mock.ai_reply.lock().unwrap() = "They write short replies.".into();
    assert_eq!(run(&e).await, vec!["failed"]);
    let got = e.get(LEARNING).await.json::<Value>();
    assert_eq!(got["last_run"]["reason"], "bad_answer");
    assert_eq!(got["last_run"]["cost"], 0);
    assert_eq!(e.count_hits(&bucket).await, 1, "given back");
    assert_eq!(texts(&got).len(), 2);
    assert_eq!(
        e.get("/v1/team/ai").await.json::<Value>()["learning"]["notice"],
        "failed"
    );
}

/// A pinned line and a line the team edited survive a run whatever the model answers; a line
/// marked wrong leaves the prompt at once, is removed by the next run and never comes back;
/// a line marked right is kept by the next run.
#[tokio::test]
#[serial]
async fn a_persons_lines_survive_a_run_and_wrong_ones_go_for_good() {
    let e = team().await;
    evidence(&e).await;
    *e.mock.ai_reply.lock().unwrap() = new_lines(&[
        "Replies are short.",
        "Opens with hey.",
        "Uses lots of emoji.",
        "Asks a question back.",
    ]);
    assert_eq!(run(&e).await, vec!["done"]);
    let got = e.get(LEARNING).await.json::<Value>();
    let id = |text: &str| line(&got, text)["id"].clone();

    let res = e
        .patch(
            &line_path(&id("Replies are short.")),
            json!({"pinned": true}),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let res = e
        .patch(
            &line_path(&id("Opens with hey.")),
            json!({"text": "  Opens with hey   or hi. "}),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let after = res.json::<Value>();
    let edited = line(&after, "Opens with hey or hi.");
    assert_eq!(
        (&edited["edited"], &edited["pinned"]),
        (&json!(true), &json!(false))
    );
    e.patch(
        &line_path(&id("Uses lots of emoji.")),
        json!({"verdict": "wrong"}),
    )
    .await
    .assert_status_ok();
    let res = e
        .patch(
            &line_path(&id("Asks a question back.")),
            json!({"verdict": "right"}),
        )
        .await;
    let marked = res.json::<Value>();
    assert_eq!(line(&marked, "Asks a question back.")["verdict"], "right");
    let wrong = line(&marked, "Uses lots of emoji.");
    assert_eq!(
        (&wrong["verdict"], &wrong["in_prompt"], &wrong["left_out"]),
        (&json!("wrong"), &json!(false), &json!("marked_wrong"))
    );
    // Marked wrong is out of the prompt before any run.
    let preview = e.get(PREVIEW).await.json::<Value>();
    let prompt = preview["prompt"].as_str().unwrap();
    assert!(prompt.contains("<line from=\"team\">Opens with hey or hi.</line>"));
    assert!(!prompt.contains("emoji"), "{prompt}");

    // The model tries to reword the pinned line, drops the edited one and the one marked
    // right, keeps the wrong one and proposes it again in other words.
    typed(&e, 3).await;
    *e.mock.ai_reply.lock().unwrap() = answer(&[
        (Some("L1"), "Replies are very long."),
        (Some("L3"), "Uses lots of emoji."),
        (None, "uses lots of EMOJI!"),
        (None, "Signs off with a first name."),
    ]);
    assert_eq!(run(&e).await, vec!["done"]);
    let (_, user) = asked(&e);
    assert!(
        user.contains("<line id=\"L1\" keep=\"true\">Replies are short.</line>"),
        "{user}"
    );
    assert!(user.contains("<line id=\"L2\" keep=\"true\">Opens with hey or hi.</line>"));
    assert!(user.contains("<line id=\"L3\" keep=\"false\">Uses lots of emoji.</line>"));
    assert!(user.contains("<line id=\"L4\" keep=\"true\">Asks a question back.</line>"));
    let got = e.get(LEARNING).await.json::<Value>();
    assert_eq!(
        texts(&got),
        vec![
            "Replies are short.",
            "Opens with hey or hi.",
            "Asks a question back.",
            "Signs off with a first name."
        ]
    );
    assert_eq!(line(&got, "Replies are short.")["pinned"], true);
    assert_eq!(
        line(&got, "Asks a question back.")["verdict"],
        Value::Null,
        "the mark is used up"
    );
    assert_eq!(
        got["last_run"]["changes"],
        json!({"added": ["Signs off with a first name."],
            "removed": ["Uses lots of emoji."], "reworded": []})
    );

    // The next run: the wrong line is proposed again and stays gone; the line whose mark is
    // used up is the run's again (reworded), and one the model leaves out is removed.
    typed(&e, 3).await;
    *e.mock.ai_reply.lock().unwrap() = answer(&[
        (None, "Uses lots of emoji."),
        (Some("L3"), "Asks a question back, often."),
    ]);
    assert_eq!(run(&e).await, vec!["done"]);
    let (_, user) = asked(&e);
    assert!(
        user.contains("<rejected>\n<line>Uses lots of emoji.</line>\n</rejected>"),
        "{user}"
    );
    let got = e.get(LEARNING).await.json::<Value>();
    assert_eq!(
        texts(&got),
        vec![
            "Replies are short.",
            "Opens with hey or hi.",
            "Asks a question back, often."
        ]
    );
    assert_eq!(
        got["last_run"]["changes"],
        json!({"added": [], "removed": ["Signs off with a first name."],
            "reworded": [{"from": "Asks a question back.", "to": "Asks a question back, often."}]})
    );

    // A deleted line is not proposed again either, and unpinning hands a line back to the run.
    let res = e.delete(&line_path(&id("Replies are short."))).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(res.json::<Value>()["lines"].as_array().unwrap().len(), 2);
    let res = e.delete(&line_path(&id("Replies are short."))).await;
    assert_eq!(code_of(&res), (404, json!("not_found")));
    typed(&e, 3).await;
    *e.mock.ai_reply.lock().unwrap() = new_lines(&["Replies are short."]);
    assert_eq!(run(&e).await, vec!["done"]);
    assert_eq!(
        texts(&e.get(LEARNING).await.json::<Value>()),
        vec!["Opens with hey or hi."],
        "the edited line stays; the deleted one is not taken back"
    );
}

/// Learned lines are the last and weakest part of the prompt, a set's own before the team's.
/// One that goes against a checked rule is left out. The preview shows them with their level
/// and is the text a suggestion call sends.
#[tokio::test]
#[serial]
async fn learned_lines_are_in_the_prompt_unless_a_rule_says_otherwise() {
    let e = team().await;
    e.put(
        SETUP,
        json!({"instructions": "We sell bikes.",
            "rules": [{"text": "Never say sorry"}, {"text": "Max 2 sentences"}]}),
    )
    .await
    .assert_status_ok();
    add_line(&e, None, "Replies are short and casual.").await;
    add_line(&e, None, "Often opens with sorry before the answer.").await;
    add_line(&e, None, "At most 4 sentences").await;
    let set = new_set(&e, "Repairs").await;
    add_line(&e, Some(set), "Signs off as the repair desk.").await;

    let before = calls(&e);
    let preview = e.get(&format!("{PREVIEW}?set={set}")).await.json::<Value>();
    assert_eq!(calls(&e), before, "no model");
    let learned: Vec<(&str, &str)> = preview["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["kind"] == "learned")
        .map(|l| (l["from"].as_str().unwrap(), l["text"].as_str().unwrap()))
        .collect();
    assert_eq!(
        learned,
        vec![
            ("set", "Signs off as the repair desk."),
            ("team", "Replies are short and casual."),
        ]
    );
    assert!(preview["lines"].as_array().unwrap().last().unwrap()["line_id"].is_string());
    let off: Vec<(&str, &str)> = preview["learned_off"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["text"].as_str().unwrap(), l["rule"].as_str().unwrap()))
        .collect();
    assert_eq!(
        off,
        vec![
            (
                "Often opens with sorry before the answer.",
                "Never say sorry"
            ),
            ("At most 4 sentences", "Max 2 sentences"),
        ]
    );
    let prompt = preview["prompt"].as_str().unwrap();
    assert!(
        prompt.ends_with(
            "<rule from=\"team\">Max 2 sentences</rule>\n</rules>\n<learned>\n\
             <line from=\"set\">Signs off as the repair desk.</line>\n\
             <line from=\"team\">Replies are short and casual.</line>\n\
             </learned>\n</team_instructions>\n\n"
        ),
        "{prompt}"
    );
    let guidance = preview["guidance"].as_str().unwrap();
    assert!(
        guidance.contains("Every <rule> wins over a <line>"),
        "{guidance}"
    );

    // The real call sends exactly that.
    *e.mock.ai_reply.lock().unwrap() = json!(FINE).to_string();
    let item = e.store_item(&digits(), "do you fix brakes?").await;
    let res = e
        .post(
            &format!("/v1/inbox-items/{}/suggestions", item.id),
            json!({}),
        )
        .await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let (system, user) = asked(&e);
    assert!(user.contains(prompt), "{user}");
    assert!(system.contains(guidance), "{system}");

    // The team alone has only its own lines; the levels say why a line is not sent.
    let alone = e.get(PREVIEW).await.json::<Value>();
    let alone = alone["prompt"].as_str().unwrap();
    assert!(alone.contains("<line from=\"team\">Replies are short and casual.</line>"));
    assert!(!alone.contains("repair desk"));
    let got = e.get(LEARNING).await.json::<Value>();
    let sorry = line(&got, "Often opens with sorry before the answer.");
    assert_eq!(
        (&sorry["in_prompt"], &sorry["left_out"], &sorry["rule"]),
        (&json!(false), &json!("rule"), &json!("Never say sorry"))
    );
    assert_eq!(
        line(&got, "Replies are short and casual.")["in_prompt"],
        true
    );
    assert_eq!(
        got["sets"],
        json!([{"set_id": set, "name": "Repairs", "lines": 1, "last_run_at": null}])
    );
    let of_set = e.get(&set_path(set)).await.json::<Value>();
    assert_eq!(
        (&of_set["level"], &of_set["set_id"]),
        (&json!("set"), &json!(set))
    );
    assert_eq!(of_set["has_level"], true);
    assert_eq!(texts(&of_set), vec!["Signs off as the repair desk."]);
    assert_eq!(of_set["schedule"], Value::Null);
    // With the rule gone the line is sent again: nothing was deleted.
    e.put(SETUP, json!({"instructions": "We sell bikes."}))
        .await
        .assert_status_ok();
    let again = e.get(PREVIEW).await.json::<Value>();
    assert_eq!(again["learned_off"], json!([]));
    assert!(again["prompt"]
        .as_str()
        .unwrap()
        .contains("Often opens with sorry before the answer."));
    // A team with no learned lines gets no word about them.
    e.sql(&format!(
        "DELETE FROM ai_reply_learned_lines WHERE team_id = '{}'",
        e.team
    ))
    .await;
    let none = e.get(PREVIEW).await.json::<Value>();
    assert!(!none["guidance"].as_str().unwrap().contains("<learned>"));
    assert!(!none["prompt"].as_str().unwrap().contains("<learned>"));
}

/// A set learns from the replies of its own accounts, is told the team's lines so it does not
/// repeat them, and its run is a level of the same batch.
#[tokio::test]
#[serial]
async fn a_set_learns_from_its_own_replies_on_top_of_the_teams() {
    let e = team().await;
    let set = new_set(&e, "Repairs").await;
    // A second account outside the set: its replies are the team's evidence only.
    let other = new_account(&e.state, &e.db, e.team, "facebook", &digits()).await;
    evidence(&e).await;
    for n in 0..5 {
        let item = e
            .item_on(&other, &digits(), &format!("elsewhere {n}"), "102_post")
            .await;
        sent_to(
            &e,
            item.id,
            "manual",
            &format!("outside the set {n}."),
            None,
        )
        .await;
    }
    e.mock.ai_queue.lock().unwrap().extend([
        new_lines(&["Replies are short."]),
        new_lines(&["Replies are short.", "Signs off as the repair desk."]),
    ]);
    assert_eq!(run(&e).await, vec!["done", "done"]);
    let asked_all = e.mock.ai_asked.lock().unwrap().clone();
    let user_of = |n: usize| -> String {
        let body: Value = serde_json::from_str(&asked_all[n].1).unwrap();
        body["messages"][0]["content"].as_str().unwrap().to_owned()
    };
    let (of_team, of_set) = (user_of(0), user_of(1));
    assert!(of_team.starts_with("<level>team</level>"));
    assert!(of_team.contains("outside the set 4.") && of_team.contains("typed answer 5."));
    assert!(of_team.contains("<evidence typed=\"11\""), "{of_team}");
    assert!(of_set.starts_with("<level>set</level>"));
    assert!(of_set.contains("<evidence typed=\"6\""), "{of_set}");
    assert!(
        !of_set.contains("outside the set"),
        "only the set's accounts"
    );
    assert!(of_set.contains("<inherited>\n<line>Replies are short.</line>\n</inherited>"));
    // The team's line is not written twice.
    let got = e.get(&set_path(set)).await.json::<Value>();
    assert_eq!(texts(&got), vec!["Signs off as the repair desk."]);
    assert_eq!(got["last_run"]["level"], "set");
    assert_eq!(got["last_run"]["set_id"], json!(set));
    let team_level = e.get(LEARNING).await.json::<Value>();
    assert_eq!(texts(&team_level), vec!["Replies are short."]);
    assert_eq!(
        team_level["last_run"]["batch_id"],
        got["last_run"]["batch_id"]
    );
    assert_eq!(team_level["history"].as_array().unwrap().len(), 1);
    assert!(team_level["sets"][0]["last_run_at"].is_string());

    // A set that saved no level has no lines and no run; an unknown set is not found.
    let plain = e.post("/v1/social-sets", json!({"name": "Plain"})).await;
    let plain: Uuid = plain.json::<Value>()["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let got = e.get(&set_path(plain)).await.json::<Value>();
    assert_eq!(
        (&got["has_level"], &got["lines"]),
        (&json!(false), &json!([]))
    );
    assert_eq!(got["last_run"], Value::Null);
    let res = e.get(&set_path(Uuid::now_v7())).await;
    assert_eq!(code_of(&res), (404, json!("not_found")));

    // The set's level removed: its lines and runs go with it.
    let lines = format!(
        "SELECT count(*) AS n FROM ai_reply_learned_lines WHERE team_id = '{}'",
        e.team
    );
    assert_eq!(e.count(&lines).await, 2);
    assert_eq!(runs(&e, "").await, 2);
    e.delete(&format!("/v1/social-sets/{set}/reply-setup"))
        .await
        .assert_status(StatusCode::NO_CONTENT);
    assert_eq!(e.count(&lines).await, 1);
    assert_eq!(runs(&e, "").await, 1);
}

/// The learn switch off: no run starts, by hand or by schedule, and learned lines are not
/// sent. They are kept, shown and sent again when it is back on.
#[tokio::test]
#[serial]
async fn with_learning_off_nothing_runs_and_no_learned_line_is_sent() {
    let e = team().await;
    add_line(&e, None, "Replies are short and casual.").await;
    evidence(&e).await;
    e.put(SCHEDULE, json!({"schedule": "daily"}))
        .await
        .assert_status_ok();
    let settings = |learn: bool| {
        json!({"source": "ours", "tone": "Playful, short", "learn": learn,
            "features": {"comment_replies": {"mode": "suggest"}}})
    };
    e.put("/v1/team/ai", settings(false))
        .await
        .assert_status_ok();

    let preview = e.get(PREVIEW).await.json::<Value>();
    assert!(!preview["prompt"].as_str().unwrap().contains("<learned>"));
    assert!(preview["lines"]
        .as_array()
        .unwrap()
        .iter()
        .all(|l| l["kind"] != "learned"));
    *e.mock.ai_reply.lock().unwrap() = json!(FINE).to_string();
    let item = e.store_item(&digits(), "love it").await;
    e.post(
        &format!("/v1/inbox-items/{}/suggestions", item.id),
        json!({}),
    )
    .await
    .assert_status_ok();
    assert!(!asked(&e).1.contains("<learned>"));
    let asked_before = calls(&e);

    assert_eq!(run(&e).await, Vec::<&str>::new());
    tick(&e.state).await.unwrap();
    let res = e.post(RUN, json!({})).await;
    assert_eq!(code_of(&res), (422, json!("learn_off")));
    assert_eq!(calls(&e), asked_before, "no run asked the model");
    assert_eq!(runs(&e, "").await, 0, "and none is on record");

    // The line is kept and shown, with the reason it is not sent.
    let got = e.get(LEARNING).await.json::<Value>();
    assert_eq!(got["learn"], false);
    let kept = line(&got, "Replies are short and casual.");
    assert_eq!(
        (&kept["in_prompt"], &kept["left_out"]),
        (&json!(false), &json!("learn_off"))
    );
    assert_eq!(
        got["schedule"]["schedule"], "daily",
        "the choice is kept too"
    );
    assert_eq!(got["schedule"]["next_run_at"], Value::Null);

    e.put("/v1/team/ai", settings(true))
        .await
        .assert_status_ok();
    let preview = e.get(PREVIEW).await.json::<Value>();
    assert!(preview["prompt"]
        .as_str()
        .unwrap()
        .contains("<line from=\"team\">Replies are short and casual.</line>"));
}

/// Setup comes first: a team that has not saved its setup gets no run, and with AI off none
/// either.
#[tokio::test]
#[serial]
async fn without_setup_nothing_runs() {
    let e = team().await;
    evidence(&e).await;
    e.put(SCHEDULE, json!({"schedule": "weekly"}))
        .await
        .assert_status_ok();
    e.sql(&format!(
        "DELETE FROM ai_reply_layers WHERE team_id = '{}'",
        e.team
    ))
    .await;
    assert_eq!(run(&e).await, Vec::<&str>::new());
    tick(&e.state).await.unwrap();
    let res = e.post(RUN, json!({})).await;
    assert_eq!(res.status_code(), StatusCode::CONFLICT, "{}", res.text());
    assert_eq!(
        res.json::<Value>(),
        json!({"error": "setup_needed", "level": "team", "set_id": null})
    );
    assert_eq!((calls(&e), runs(&e, "").await), (0, 0));
    let got = e.get(LEARNING).await.json::<Value>();
    assert_eq!(
        (&got["setup"], &got["has_level"]),
        (&json!(false), &json!(false))
    );

    // Set up, with AI switched off.
    e.put(SETUP, json!({"none": true})).await.assert_status_ok();
    e.put(
        "/v1/team/ai",
        json!({"source": "off", "features": {"comment_replies": {"mode": "off"}}}),
    )
    .await
    .assert_status_ok();
    assert_eq!(run(&e).await, Vec::<&str>::new());
    let res = e.post(RUN, json!({})).await;
    assert_eq!(code_of(&res), (422, json!("ai_off")));
    assert_eq!((calls(&e), runs(&e, "").await), (0, 0));
}

async fn plan(e: &Env, id: &str) {
    e.sql(&format!(
        "INSERT INTO subscriptions (team_id, plan_id, status) VALUES ('{}', '{id}', 'active') \
         ON CONFLICT (team_id) DO UPDATE SET plan_id = EXCLUDED.plan_id",
        e.team
    ))
    .await;
}

async fn credits(e: &Env) -> i64 {
    e.count(&format!(
        "SELECT COALESCE(sum(amount), 0)::bigint AS n FROM credit_ledger \
         WHERE team_id = '{}' AND kind = 'ai'",
        e.team
    ))
    .await
}

/// With billing on a run is paid like a suggestion: the plan's allowance, then one credit.
/// With nothing left it is skipped, recorded and shown, and nothing is charged. A failed run
/// is given back, and every run is in the usage view.
#[tokio::test]
#[serial]
async fn a_run_is_charged_like_a_suggestion_and_skipped_without_credits() {
    let e = team_with(true).await;
    // The Scheduler plan has no monthly AI allowance: credits pay.
    plan(&e, "scheduler").await;
    evidence(&e).await;
    *e.mock.ai_reply.lock().unwrap() = new_lines(&["Replies are short."]);

    assert_eq!(run(&e).await, vec!["skipped_no_credits"]);
    assert_eq!(calls(&e), 0, "nobody was asked");
    let ledger = format!(
        "SELECT count(*) AS n FROM credit_ledger WHERE team_id = '{}'",
        e.team
    );
    assert_eq!(e.count(&ledger).await, 0, "nothing was charged");
    let got = e.get(LEARNING).await.json::<Value>();
    let last = &got["last_run"];
    assert_eq!(
        (
            &last["status"],
            &last["reason"],
            &last["cost"],
            &last["charged"]
        ),
        (
            &json!("skipped_no_credits"),
            &json!("no_ai_credits"),
            &json!(0),
            &Value::Null
        )
    );
    assert_eq!(texts(&got), Vec::<String>::new());
    // Never silently: the settings say so.
    let settings = e.get("/v1/team/ai").await.json::<Value>();
    assert_eq!(settings["learning"]["notice"], "skipped_no_credits");
    assert_eq!(
        settings["learning"]["last_run"]["status"],
        "skipped_no_credits"
    );
    let cost = &settings["learning"]["schedule"]["cost"];
    assert_eq!(
        cost,
        &json!({"unit": "ai_call", "charged": true, "paid_from": "plan_then_credits",
            "per_run_cap": 10, "levels": 1, "per_run": 1, "monthly_weekly": 5,
            "monthly_daily": 31})
    );

    // With credits the same evidence runs, for one credit, under the run's own reason.
    e.sql(&format!(
        "INSERT INTO credit_ledger (id, team_id, kind, amount, reason) \
         VALUES (gen_random_uuid(), '{}', 'ai', 20, 'test grant')",
        e.team
    ))
    .await;
    assert_eq!(run(&e).await, vec!["done"]);
    assert_eq!(credits(&e).await, 19);
    let spent = format!(
        "SELECT count(*) AS n FROM credit_ledger WHERE team_id = '{}' AND amount = -1 \
         AND reason = 'ai learning run' AND ref LIKE 'ai:learn:%'",
        e.team
    );
    assert_eq!(e.count(&spent).await, 1);
    let got = e.get(LEARNING).await.json::<Value>();
    assert_eq!(
        (&got["last_run"]["cost"], &got["last_run"]["charged"]),
        (&json!(1), &json!("credit"))
    );
    assert_eq!(
        e.get("/v1/team/ai").await.json::<Value>()["learning"]["notice"],
        Value::Null
    );

    // A run whose answer is unusable is given back.
    typed(&e, 3).await;
    *e.mock.ai_reply.lock().unwrap() = "no json here".into();
    assert_eq!(run(&e).await, vec!["failed"]);
    assert_eq!(credits(&e).await, 19);

    // On a plan with an allowance the allowance pays, and the usage view counts the runs.
    plan(&e, "automation").await;
    *e.mock.ai_reply.lock().unwrap() = new_lines(&["Replies are short.", "No emoji at all."]);
    assert_eq!(run(&e).await, vec!["done"]);
    assert_eq!(credits(&e).await, 19, "no credit while the allowance lasts");
    let got = e.get(LEARNING).await.json::<Value>();
    assert_eq!(got["last_run"]["charged"], "plan");
    let usage = e.get("/v1/team/billing").await.json::<Value>();
    assert_eq!(usage["usage"]["learning_runs"], 2, "{usage}");
    assert_eq!(usage["usage"]["learning_run_calls"], 2);
    assert_eq!(
        usage["usage"]["ai_replies"], 1,
        "the allowance's use is a run's"
    );
    assert_eq!(usage["limits"]["learn_daily"], true);
}

/// One run never costs more than ten AI calls: with twelve levels it asks about ten, and the
/// two it did not reach come first in the next run.
#[tokio::test]
#[serial]
async fn a_run_is_capped_at_ten_calls() {
    let e = team_with(true).await;
    plan(&e, "scheduler").await;
    e.sql(&format!(
        "INSERT INTO credit_ledger (id, team_id, kind, amount, reason) \
         VALUES (gen_random_uuid(), '{}', 'ai', 11, 'test grant')",
        e.team
    ))
    .await;
    let mut sets = Vec::new();
    for n in 0..11 {
        sets.push(new_set(&e, &format!("Set {n}")).await);
    }
    evidence(&e).await;
    *e.mock.ai_reply.lock().unwrap() = new_lines(&["Replies are short."]);
    let cost = e.get(LEARNING).await.json::<Value>()["schedule"]["cost"].clone();
    assert_eq!(
        (&cost["levels"], &cost["per_run"], &cost["monthly_daily"]),
        (&json!(10), &json!(10), &json!(310)),
        "{cost}"
    );

    let first = run(&e).await;
    assert_eq!(first, vec!["done"; 10]);
    assert_eq!((calls(&e), credits(&e).await), (10, 1));
    // The second run: the two sets not reached, then nothing is left to pay with for a
    // third level that had news.
    typed(&e, 3).await;
    let second = run_team(&e.state, e.team, Trigger::Manual, None)
        .await
        .unwrap();
    assert_eq!(second.len(), 10);
    // The team's level is always first; it has three new replies and takes the last credit.
    assert_eq!(second[0].set, None);
    assert_eq!(second[0].status, "done");
    let unreached: Vec<Uuid> = second[1..3].iter().filter_map(|o| o.set).collect();
    assert_eq!(unreached.len(), 2);
    let ran_first = format!(
        "SELECT count(*) AS n FROM ai_reply_learning_runs r JOIN ai_reply_layers l \
           ON l.id = r.layer_id WHERE r.status = 'done' AND r.team_id = '{}' \
           AND l.social_set_id IN ('{}', '{}')",
        e.team, unreached[0], unreached[1]
    );
    assert_eq!(
        e.count(&ran_first).await,
        0,
        "the two sets the first run did not reach"
    );
    assert!(second[1..].iter().all(|o| o.status == "skipped_no_credits"));
    assert_eq!((calls(&e), credits(&e).await), (11, 0));
    assert_eq!(runs(&e, "AND status = 'skipped_no_credits'").await, 9);
    assert_eq!(runs(&e, "AND status = 'running'").await, 0);
}

/// The scheduled round runs a team when its schedule is due and not again before the next
/// period; a skipped run is tried again a day later; one instance runs the round at a time
/// and a team is claimed once.
#[tokio::test]
#[serial]
async fn the_schedule_runs_a_due_team_once_a_period() {
    let e = team().await;
    evidence(&e).await;
    *e.mock.ai_reply.lock().unwrap() = new_lines(&["Replies are short."]);
    let next_in = |from: f64, to: f64| {
        format!(
            "SELECT count(*) AS n FROM team_ai WHERE team_id = '{}' \
             AND learn_next_at > now() + interval '{from} days' \
             AND learn_next_at < now() + interval '{to} days'",
            e.team
        )
    };
    let due = format!(
        "UPDATE team_ai SET learn_next_at = now() - interval '1 minute' WHERE team_id = '{}'",
        e.team
    );
    // Off: nothing runs.
    tick(&e.state).await.unwrap();
    assert_eq!(calls(&e), 0);

    let res = e.put(SCHEDULE, json!({"schedule": "weekly"})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let saved = res.json::<Value>();
    assert_eq!(saved["schedule"], "weekly");
    assert_eq!(saved["allowed"], json!(["off", "weekly", "daily"]));
    assert_eq!(saved["next_run_at"], Value::Null, "due now");
    assert_eq!(saved["cost"]["paid_from"], "daily_cap");

    // Another instance holds the round's lock: this one does nothing.
    let other = e.db.begin().await.unwrap();
    other
        .execute_unprepared(&format!("SELECT pg_advisory_xact_lock({LEARN_LOCK})"))
        .await
        .unwrap();
    tick(&e.state).await.unwrap();
    assert_eq!((calls(&e), runs(&e, "").await), (0, 0));
    other.commit().await.unwrap();

    tick(&e.state).await.unwrap();
    assert_eq!(calls(&e), 1);
    assert_eq!(
        runs(&e, "AND status = 'done' AND trigger = 'schedule'").await,
        1
    );
    assert_eq!(e.count(&next_in(6.9, 7.1)).await, 1, "a week ahead");
    let shown = e.get(LEARNING).await.json::<Value>();
    assert!(shown["schedule"]["next_run_at"].is_string());
    assert_eq!(shown["last_run"]["trigger"], "schedule");
    // Not due: the next round leaves the team alone, news or not.
    typed(&e, 3).await;
    tick(&e.state).await.unwrap();
    assert_eq!(calls(&e), 1);

    // Due again: it runs, and the week starts over.
    e.sql(&due).await;
    tick(&e.state).await.unwrap();
    assert_eq!(calls(&e), 2);
    assert_eq!(e.count(&next_in(6.9, 7.1)).await, 1);

    // Daily. The last run was just now, so the first daily run is a day away.
    let res = e.put(SCHEDULE, json!({"schedule": "daily"})).await;
    assert_eq!(res.json::<Value>()["schedule"], "daily");
    assert_eq!(e.count(&next_in(0.9, 1.1)).await, 1);
    tick(&e.state).await.unwrap();
    assert_eq!(calls(&e), 2);
    // Due with nothing new: skipped, on record once however often, and asked again tomorrow.
    for _ in 0..2 {
        e.sql(&due).await;
        tick(&e.state).await.unwrap();
        assert_eq!(e.count(&next_in(0.9, 1.1)).await, 1);
    }
    assert_eq!(calls(&e), 2);
    assert_eq!(runs(&e, "AND status = 'skipped_no_evidence'").await, 1);
    // Due with news: it runs, and the next is a day ahead.
    typed(&e, 3).await;
    e.sql(&due).await;
    tick(&e.state).await.unwrap();
    assert_eq!(calls(&e), 3);
    assert_eq!(e.count(&next_in(0.9, 1.1)).await, 1);

    // A due team is claimed by one caller only.
    e.sql(&due).await;
    assert!(claim(&e.db, e.team).await.unwrap());
    assert!(!claim(&e.db, e.team).await.unwrap());

    // Off again: no next run, and a round does nothing.
    let res = e.put(SCHEDULE, json!({"schedule": "off"})).await;
    let off = res.json::<Value>();
    assert_eq!(
        (&off["schedule"], &off["next_run_at"]),
        (&json!("off"), &Value::Null)
    );
    typed(&e, 3).await;
    tick(&e.state).await.unwrap();
    assert_eq!(calls(&e), 3);
    let res = e.put(SCHEDULE, json!({"schedule": "hourly"})).await;
    assert_eq!(code_of(&res), (422, json!("invalid_schedule")));
    let res = e.put(SCHEDULE, json!({})).await;
    assert_eq!(res.status_code(), StatusCode::UNPROCESSABLE_ENTITY);
}

/// With billing on the plan decides the schedules: none without a live plan, Weekly on every
/// plan, Daily on the top plan. A team on its own AI key picks freely.
#[tokio::test]
#[serial]
async fn the_plan_decides_which_schedules_a_team_may_pick() {
    let e = team_with(true).await;
    let allowed = |v: &Value| v["schedule"]["allowed"].clone();
    let limit = json!({"error": "plan_limit", "limit": "learn_schedule"});
    // No plan.
    assert_eq!(allowed(&e.get(LEARNING).await.json()), json!(["off"]));
    let res = e.put(SCHEDULE, json!({"schedule": "weekly"})).await;
    assert_eq!(
        res.status_code(),
        StatusCode::PAYMENT_REQUIRED,
        "{}",
        res.text()
    );
    assert_eq!(res.json::<Value>(), limit);
    e.put(SCHEDULE, json!({"schedule": "off"}))
        .await
        .assert_status_ok();

    plan(&e, "scheduler").await;
    assert_eq!(
        allowed(&e.get(LEARNING).await.json()),
        json!(["off", "weekly"])
    );
    let res = e.put(SCHEDULE, json!({"schedule": "daily"})).await;
    assert_eq!(res.status_code(), StatusCode::PAYMENT_REQUIRED);
    assert_eq!(res.json::<Value>(), limit);
    let res = e.put(SCHEDULE, json!({"schedule": "weekly"})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    assert_eq!(res.json::<Value>()["schedule"], "weekly");

    plan(&e, "automation").await;
    let settings = e.get("/v1/team/ai").await.json::<Value>();
    assert_eq!(
        settings["learning"]["schedule"]["allowed"],
        json!(["off", "weekly", "daily"])
    );
    e.put(SCHEDULE, json!({"schedule": "daily"}))
        .await
        .assert_status_ok();

    // Back on the smaller plan with Daily saved: it runs weekly, never daily.
    plan(&e, "scheduler").await;
    e.sql(&format!(
        "INSERT INTO credit_ledger (id, team_id, kind, amount, reason) \
         VALUES (gen_random_uuid(), '{}', 'ai', 5, 'test grant')",
        e.team
    ))
    .await;
    evidence(&e).await;
    *e.mock.ai_reply.lock().unwrap() = new_lines(&["Replies are short."]);
    e.sql(&format!(
        "UPDATE team_ai SET learn_next_at = NULL WHERE team_id = '{}'",
        e.team
    ))
    .await;
    tick(&e.state).await.unwrap();
    assert_eq!(calls(&e), 1);
    let week = format!(
        "SELECT count(*) AS n FROM team_ai WHERE team_id = '{}' \
         AND learn_next_at > now() + interval '6.9 days'",
        e.team
    );
    assert_eq!(e.count(&week).await, 1);
    // A canceled plan: no scheduled run at all.
    e.sql(&format!(
        "UPDATE subscriptions SET status = 'canceled' WHERE team_id = '{t}'; \
         UPDATE team_ai SET learn_next_at = NULL WHERE team_id = '{t}'",
        t = e.team
    ))
    .await;
    typed(&e, 3).await;
    tick(&e.state).await.unwrap();
    assert_eq!(calls(&e), 1);

    // The team's own key: any schedule, and a run costs nothing.
    e.sql(&format!(
        "UPDATE team_ai SET source = 'own' WHERE team_id = '{}'",
        e.team
    ))
    .await;
    let got = e.get(LEARNING).await.json::<Value>();
    assert_eq!(allowed(&got), json!(["off", "weekly", "daily"]));
    assert_eq!(
        got["schedule"]["cost"],
        json!({"unit": "ai_call", "charged": false, "paid_from": "own_key",
            "per_run_cap": 10, "levels": 1, "per_run": 0, "monthly_weekly": 0,
            "monthly_daily": 0})
    );
    e.put(SCHEDULE, json!({"schedule": "daily"}))
        .await
        .assert_status_ok();
}

/// Reads the team's level until no run is going on.
async fn settled(e: &Env) -> Value {
    for _ in 0..200 {
        let got = e.get(LEARNING).await.json::<Value>();
        if got["running"] == false {
            return got;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("the run never ended");
}

async fn forget_update_now(e: &Env) {
    e.sql(&format!(
        "DELETE FROM rate_limit_windows WHERE bucket = 'learn-now:{}'",
        e.team
    ))
    .await;
}

/// "Update now" starts a run at once and answers before the model does; once in ten minutes
/// a team, and one run of a team at a time.
#[tokio::test]
#[serial]
async fn update_now_runs_at_once_and_is_rate_limited() {
    let e = team().await;
    evidence(&e).await;
    *e.mock.ai_reply.lock().unwrap() = new_lines(&["Replies are short."]);
    e.mock.ai_hold.store(true, Ordering::SeqCst);
    let res = e.post(RUN, json!({})).await;
    assert_eq!(res.status_code(), StatusCode::ACCEPTED, "{}", res.text());
    let started = res.json::<Value>();
    assert_eq!(started["running"], true);
    assert_eq!(started["last_run"]["status"], "running");
    assert_eq!(started["last_run"]["trigger"], "manual");
    assert_eq!(started["lines"], json!([]));
    assert!(started["schedule"]["update_now_at"].is_string());
    e.mock.ai_started.notified().await;

    // While it runs: not again, limit or no limit.
    let res = e.post(RUN, json!({})).await;
    assert_eq!(code_of(&res), (409, json!("running")));
    assert_eq!(
        e.get("/v1/team/ai").await.json::<Value>()["learning"]["running"],
        true
    );
    e.mock.ai_hold.store(false, Ordering::SeqCst);
    e.mock.ai_release.notify_one();
    let done = settled(&e).await;
    assert_eq!(texts(&done), vec!["Replies are short."]);
    assert_eq!(done["last_run"]["status"], "done");

    // Once in ten minutes.
    let res = e.post(RUN, json!({})).await;
    assert_eq!(code_of(&res), (429, json!("rate_limited")));
    let wait: u64 = res.header("retry-after").to_str().unwrap().parse().unwrap();
    assert!((1..=600).contains(&wait), "{wait}");
    assert_eq!(calls(&e), 1);

    // Later, with nothing new: accepted, nobody asked, and the skip is in the answer.
    forget_update_now(&e).await;
    let res = e.post(RUN, json!({})).await;
    assert_eq!(res.status_code(), StatusCode::ACCEPTED, "{}", res.text());
    let quiet = res.json::<Value>();
    assert_eq!(quiet["running"], false);
    assert_eq!(quiet["last_run"]["status"], "skipped_no_evidence");
    assert_eq!(calls(&e), 1);
}

/// A learned line can be made a rule: its text joins the level's rules through the code that
/// saves rules, so a wording that names a check gets it, and the line is gone for good.
#[tokio::test]
#[serial]
async fn a_learned_line_can_be_made_a_rule() {
    let e = team().await;
    e.put(SETUP, json!({"rules": [{"text": "Be kind"}]}))
        .await
        .assert_status_ok();
    add_line(&e, None, "No emoji").await;
    add_line(&e, None, "Replies are short.").await;
    let set = new_set(&e, "Repairs").await;
    add_line(&e, Some(set), "Max 2 sentences").await;
    let got = e.get(LEARNING).await.json::<Value>();
    let id = line(&got, "No emoji")["id"].clone();

    let res = e.post(&format!("{}/rule", line_path(&id)), json!({})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let made = res.json::<Value>();
    assert_eq!(made["rules"][0]["text"], "Be kind");
    let rule = &made["rules"][1];
    assert_eq!(
        (
            &rule["text"],
            &rule["check"],
            &rule["recognised"],
            &rule["checked"]
        ),
        (
            &json!("No emoji"),
            &json!({"kind": "no_emoji"}),
            &json!(true),
            &json!(true)
        )
    );
    assert_eq!(texts(&made["learning"]), vec!["Replies are short."]);
    let setup = e.get(SETUP).await.json::<Value>();
    assert_eq!(setup["rules"], made["rules"]);
    assert_eq!(setup["rules"][0]["id"], got_rule_id(&e, "Be kind").await);
    let res = e.post(&format!("{}/rule", line_path(&id)), json!({})).await;
    assert_eq!(code_of(&res), (404, json!("not_found")));

    // A set's line becomes the set's rule.
    let of_set = e.get(&set_path(set)).await.json::<Value>();
    let id = of_set["lines"][0]["id"].clone();
    let res = e.post(&format!("{}/rule", line_path(&id)), json!({})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let made = res.json::<Value>();
    assert_eq!(
        made["rules"][0]["check"],
        json!({"kind": "max_sentences", "max": 2})
    );
    assert_eq!(made["learning"]["level"], "set");
    assert_eq!(made["learning"]["lines"], json!([]));
    let set_setup = e
        .get(&format!("/v1/social-sets/{set}/reply-setup"))
        .await
        .json::<Value>();
    assert_eq!(set_setup["rules"][0]["text"], "Max 2 sentences");
    assert_eq!(
        e.get(SETUP).await.json::<Value>()["rules"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // A run does not bring the line back.
    evidence(&e).await;
    e.mock.ai_queue.lock().unwrap().extend([
        answer(&[
            (Some("L1"), "Replies are short."),
            (None, "No emoji"),
            (None, "no emoji."),
        ]),
        new_lines(&[]),
    ]);
    assert_eq!(run(&e).await, vec!["done", "done"]);
    assert_eq!(
        texts(&e.get(LEARNING).await.json::<Value>()),
        vec!["Replies are short."]
    );

    // A level with 30 rules takes no more.
    let many: Vec<Value> = (0..30)
        .map(|n| json!({"text": format!("Rule {n}")}))
        .collect();
    e.put(SETUP, json!({"rules": many}))
        .await
        .assert_status_ok();
    let got = e.get(LEARNING).await.json::<Value>();
    let id = got["lines"][0]["id"].clone();
    let res = e.post(&format!("{}/rule", line_path(&id)), json!({})).await;
    assert_eq!(code_of(&res), (422, json!("too_many_rules")));
    assert_eq!(
        texts(&e.get(LEARNING).await.json::<Value>()).len(),
        1,
        "still a line"
    );
}

async fn got_rule_id(e: &Env, text: &str) -> Value {
    let setup = e.get(SETUP).await.json::<Value>();
    let rules = setup["rules"].as_array().unwrap();
    rules.iter().find(|r| r["text"] == text).unwrap()["id"].clone()
}

/// The caps: at most 12 lines a level and 200 characters a line, for a run and for a person;
/// a line is plain text with no address the team did not write.
#[tokio::test]
#[serial]
async fn lines_are_capped_and_plain() {
    let e = team().await;
    e.put(
        SETUP,
        json!({"instructions": "Our page is bikes.example today."}),
    )
    .await
    .assert_status_ok();
    evidence(&e).await;
    let long = "l".repeat(201);
    let mut proposed: Vec<String> = vec![
        long.clone(),
        "Sends people to evil.example.".into(),
        "Tags @someone every time.".into(),
        "Uses <b>bold</b>.".into(),
        "Points to bikes.example for prices.".into(),
    ];
    proposed.extend((0..20).map(|n| format!("Habit number {n}.")));
    let proposed: Vec<&str> = proposed.iter().map(String::as_str).collect();
    *e.mock.ai_reply.lock().unwrap() = new_lines(&proposed);
    assert_eq!(run(&e).await, vec!["done"]);
    let got = e.get(LEARNING).await.json::<Value>();
    let lines = texts(&got);
    assert_eq!(lines.len(), 12);
    assert_eq!(lines[0], "Points to bikes.example for prices.");
    assert_eq!(lines[11], "Habit number 10.");

    let id = got["lines"][0]["id"].clone();
    let first = line_path(&id);
    let patch = |body: Value| e.patch(&first, body);
    for bad in [
        json!({"text": long}),
        json!({"text": "  "}),
        json!({"text": "See evil.example."}),
        json!({"text": "Uses <i>italics</i>."}),
    ] {
        let res = patch(bad.clone()).await;
        assert_eq!(code_of(&res), (422, json!("invalid_line")), "{bad}");
    }
    let res = patch(json!({})).await;
    assert_eq!(code_of(&res), (422, json!("nothing_to_change")));
    let res = patch(json!({"verdict": "maybe"})).await;
    assert_eq!(code_of(&res), (422, json!("invalid_verdict")));
    let res = patch(json!({"text": "\u{09AD}\u{09BE}\u{0987} ".repeat(50)})).await;
    assert_eq!(
        res.status_code(),
        200,
        "counted in characters: {}",
        res.text()
    );
    // The same text again is no edit; a verdict can be taken back.
    let same = lines[1].clone();
    let id = got["lines"][1]["id"].clone();
    let res = e
        .patch(&line_path(&id), json!({"text": same, "verdict": "wrong"}))
        .await;
    let after = res.json::<Value>();
    assert_eq!(
        (&after["lines"][1]["edited"], &after["lines"][1]["verdict"]),
        (&json!(false), &json!("wrong"))
    );
    let res = e.patch(&line_path(&id), json!({"verdict": "none"})).await;
    let after = res.json::<Value>();
    assert_eq!(
        (
            &after["lines"][1]["verdict"],
            &after["lines"][1]["in_prompt"]
        ),
        (&Value::Null, &json!(true))
    );
    // A refused change changed nothing.
    assert_eq!(
        got["lines"][0]["text"],
        "Points to bikes.example for prices."
    );
    let res = e
        .patch(
            &line_path(&json!(Uuid::now_v7().to_string())),
            json!({"pinned": true}),
        )
        .await;
    assert_eq!(code_of(&res), (404, json!("not_found")));
}

/// Every member reads what was learned; only owners and admins change a line, the schedule
/// or start a run, and only from the web app. Another team's line is not found.
#[tokio::test]
#[serial]
async fn members_read_and_only_owners_and_admins_change() {
    let e = team().await;
    add_line(&e, None, "Replies are short.").await;
    let set = new_set(&e, "Shop").await;
    add_line(&e, Some(set), "Signs off as the shop.").await;
    let got = e.get(LEARNING).await.json::<Value>();
    let id = got["lines"][0]["id"].clone();
    let role = |role: &'static str| {
        format!(
            "UPDATE team_user SET role = '{role}' WHERE team_id = '{}'",
            e.team
        )
    };
    e.sql(&role("member")).await;
    for path in [LEARNING.to_owned(), set_path(set), PREVIEW.to_owned()] {
        let res = e.get(&path).await;
        assert_eq!(res.status_code(), 200, "{path}: {}", res.text());
    }
    assert_eq!(texts(&e.get(LEARNING).await.json::<Value>()).len(), 1);
    let forbidden = (403, json!("forbidden"));
    let res = e.patch(&line_path(&id), json!({"pinned": true})).await;
    assert_eq!(code_of(&res), forbidden);
    let res = e.delete(&line_path(&id)).await;
    assert_eq!(code_of(&res), forbidden);
    let res = e.post(&format!("{}/rule", line_path(&id)), json!({})).await;
    assert_eq!(code_of(&res), forbidden);
    let res = e.put(SCHEDULE, json!({"schedule": "weekly"})).await;
    assert_eq!(code_of(&res), forbidden);
    let res = e.post(RUN, json!({})).await;
    assert_eq!(code_of(&res), forbidden);
    assert_eq!(texts(&e.get(LEARNING).await.json::<Value>()).len(), 1);

    e.sql(&role("admin")).await;
    e.patch(&line_path(&id), json!({"pinned": true}))
        .await
        .assert_status_ok();
    // Another site cannot drive a signed-in browser.
    let res =
        e.s.put(SCHEDULE)
            .add_header("origin", "https://evil.example")
            .add_header("cookie", e.cookie.clone())
            .json(&json!({"schedule": "weekly"}))
            .await;
    assert_eq!(code_of(&res), (403, json!("forbidden_origin")));
    let res = e.s.get(LEARNING).await;
    assert_eq!(res.status_code(), StatusCode::UNAUTHORIZED);

    // Another team's line is not this team's to change.
    let other = Uuid::now_v7();
    let line = Uuid::now_v7();
    e.sql(&format!(
        "INSERT INTO teams (id, name, code) VALUES ('{other}', 'other', '{code}'); \
         INSERT INTO ai_reply_layers (id, team_id, setup_at) VALUES ('{other}', '{other}', now()); \
         INSERT INTO ai_reply_learned_lines (id, team_id, layer_id, text) \
         VALUES ('{line}', '{other}', '{other}', 'Theirs.')",
        code = team_code()
    ))
    .await;
    let theirs = json!(line.to_string());
    let res = e.patch(&line_path(&theirs), json!({"pinned": true})).await;
    assert_eq!(code_of(&res), (404, json!("not_found")));
    let res = e.delete(&line_path(&theirs)).await;
    assert_eq!(code_of(&res), (404, json!("not_found")));
    let res = e
        .post(&format!("{}/rule", line_path(&theirs)), json!({}))
        .await;
    assert_eq!(code_of(&res), (404, json!("not_found")));
}

/// Learned lines and runs are in an owner's export, next to the levels, and go with the team.
#[tokio::test]
#[serial]
async fn the_export_has_lines_and_runs_and_they_go_with_the_team() {
    let e = team().await;
    evidence(&e).await;
    *e.mock.ai_reply.lock().unwrap() = new_lines(&["Replies are short."]);
    assert_eq!(run(&e).await, vec!["done"]);
    e.put(SCHEDULE, json!({"schedule": "weekly"}))
        .await
        .assert_status_ok();
    let res = e.post("/v1/account/export", json!({})).await;
    assert_eq!(res.status_code(), 200, "{}", res.text());
    let v = res.json::<Value>();
    let team = v["teams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["team"]["id"] == e.team.to_string())
        .unwrap();
    let lines = team["ai_reply_learned_lines"].as_array().unwrap();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["text"], "Replies are short.");
    assert_eq!(lines[0]["state"], "active");
    assert_eq!(lines[0]["layer_id"], team["ai_reply_layers"][0]["id"]);
    assert!(lines[0].get("team_id").is_none());
    let kept = team["ai_reply_learning_runs"].as_array().unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["status"], "done");
    assert_eq!(kept[0]["changes"]["added"][0], "Replies are short.");
    assert_eq!(kept[0]["evidence"]["typed"], 6);
    assert_eq!(lines[0]["run_id"], kept[0]["id"]);
    assert!(kept[0].get("created_by").is_none());
    assert_eq!(team["ai"]["learn_schedule"], "weekly");

    let rows = |table: &str| {
        format!(
            "SELECT count(*) AS n FROM {table} WHERE team_id = '{}'",
            e.team
        )
    };
    assert_eq!(e.count(&rows("ai_reply_learned_lines")).await, 1);
    assert_eq!(e.count(&rows("ai_reply_learning_runs")).await, 1);
    e.sql(&format!("DELETE FROM teams WHERE id = '{}'", e.team))
        .await;
    assert_eq!(e.count(&rows("ai_reply_learned_lines")).await, 0);
    assert_eq!(e.count(&rows("ai_reply_learning_runs")).await, 0);
}

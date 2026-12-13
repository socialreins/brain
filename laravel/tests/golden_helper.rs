//! The golden helper itself: what it normalises and when it refuses.
#[path = "support/golden.rs"]
mod golden;

use golden::Golden;
use serde_json::json;

#[test]
fn ids_and_times_become_numbered_placeholders() {
    let mut g = Golden::new("helper");
    g.record(
        "list",
        200,
        &json!({
            "b": "2026-12-13T10:00:00Z",
            "a": [
                {"id": "0198f1a2-0000-7000-8000-000000000001", "at": "2026-12-13T10:00:00.123+01:00"},
                {"id": "0198F1A2-0000-7000-8000-000000000002", "again": "0198f1a2-0000-7000-8000-000000000001"}
            ]
        }),
    );
    let out = g.render();
    assert!(out.contains("\"<uuid:1>\""), "{out}");
    assert!(out.contains("\"<uuid:2>\""), "{out}");
    assert!(!out.contains("0198f1a2"), "{out}");
    assert!(!out.contains("2026-12-13"), "{out}");
    // The repeated id keeps its number, and keys are sorted ("a" before "b").
    assert_eq!(out.matches("<uuid:1>").count(), 2, "{out}");
    assert!(
        out.find("\"a\"").unwrap() < out.find("\"b\"").unwrap(),
        "{out}"
    );
}

#[test]
fn two_runs_with_different_ids_render_the_same() {
    let one = |id: &str| {
        let mut g = Golden::new("helper");
        g.record("x", 201, &json!({"id": id, "name": "n"}));
        g.render()
    };
    assert_eq!(
        one("0198f1a2-0000-7000-8000-000000000001"),
        one("0198f1a2-0000-7000-8000-0000000000ff")
    );
}

#[test]
#[should_panic(expected = "golden file for no_such_area is missing")]
fn a_missing_golden_file_fails_instead_of_passing() {
    Golden::new("no_such_area").assert_unchanged();
}

#[test]
fn the_recorded_answers_pass() {
    let mut g = Golden::new("helper");
    g.record("one", 200, &json!({"ok": true}));
    g.assert_unchanged();
}

#[test]
#[should_panic(expected = "step 1 (\"one\") answers differently")]
fn a_changed_answer_names_the_step() {
    let mut g = Golden::new("helper");
    g.record("one", 200, &json!({"ok": false}));
    g.assert_unchanged();
}

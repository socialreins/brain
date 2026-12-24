//! The raw SQL layer against a real Postgres (`DATABASE_URL`, as the request tests).
use super::*;
use uuid::Uuid;

#[test]
fn an_array_placeholder_reads_the_json_back() {
    let (sql, values) = value::prepare(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT id FROM t WHERE a = $1 AND id = ANY($2) AND b = $3 AND c = ANY($20)",
        [
            Value::from("x"),
            Value::from(vec![Uuid::nil()]),
            Value::from(1i32),
        ],
    ))
    .unwrap();
    assert_eq!(values.len(), 3);
    assert_eq!(
        sql,
        "SELECT id FROM t WHERE a = $1 AND id = ANY((CASE WHEN $2::jsonb IS NULL THEN NULL ELSE ARRAY(SELECT jsonb_array_elements_text($2::jsonb)::uuid) END)) AND b = $3 AND c = ANY($20)"
    );
}

#[test]
fn a_cast_after_an_array_placeholder_stays() {
    let (sql, _) = value::prepare(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "SELECT * FROM unnest($1::text[]), t WHERE x = $2::uuid[]",
        [
            Value::from(vec!["a".to_owned()]),
            Value::from(vec![Uuid::nil()]),
        ],
    ))
    .unwrap();
    assert_eq!(
        sql,
        "SELECT * FROM unnest((CASE WHEN $1::jsonb IS NULL THEN NULL ELSE ARRAY(SELECT jsonb_array_elements_text($1::jsonb)::text) END)::text[]), t WHERE x = (CASE WHEN $2::jsonb IS NULL THEN NULL ELSE ARRAY(SELECT jsonb_array_elements_text($2::jsonb)::uuid) END)::uuid[]"
    );
}

#[test]
fn a_nul_character_never_reaches_postgres() {
    let bound = |values: Vec<Value>| {
        let stmt = Statement::from_sql_and_values(DbBackend::Postgres, "SELECT 1", values);
        format!("{:?}", value::prepare(stmt).unwrap().1)
    };
    let odd = serde_json::json!({"a\u{0}": ["b\u{0}c", 1, null]});
    let plain = serde_json::json!({"a": ["bc", 1, null]});
    assert_eq!(
        bound(vec![
            "x\u{0}y".into(),
            odd.into(),
            vec!["p\u{0}q".to_owned()].into()
        ]),
        bound(vec![
            "xy".into(),
            plain.into(),
            vec!["pq".to_owned()].into()
        ]),
    );
}

#[test]
fn values_convert_from_what_services_pass() {
    assert_eq!(Value::from(None::<String>), Value::String(None));
    assert_eq!(Value::from(5u64), Value::BigInt(Some(5)));
    assert_eq!(Value::from("a"), Value::String(Some("a".into())));
    let t = chrono::DateTime::parse_from_rfc3339("2026-01-02T03:04:05+02:00").unwrap();
    let at = Value::from(t);
    assert_eq!(
        at,
        Value::Time(Some(
            chrono::DateTime::parse_from_rfc3339("2026-01-02T01:04:05Z")
                .unwrap()
                .with_timezone(&chrono::Utc)
        ))
    );
}

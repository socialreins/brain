//! The "Set up your server" checklist's one piece of state: the steps an admin decided to skip
//! ("I only use the log", "I already back up"). It is the install's, not the browser's, so another
//! admin or another browser sees the same checklist. Kept in `app_settings` under `setup.skipped`.
use crate::database::{ConnectionTrait, DatabaseConnection, DbBackend, DbErr, Statement};
use uuid::Uuid;

const KEY: &str = "setup.skipped";
/// Most steps that can be skipped, and the longest id: the checklist has about ten steps.
pub const MAX_STEPS: usize = 30;
pub const MAX_ID: usize = 40;

/// A step id as the checklist names them: lower case letters, digits, `-` and `_`.
fn valid(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// The ids sorted and without repeats, or `None` when one is not a step id or there are too many.
pub fn clean(ids: &[String]) -> Option<Vec<String>> {
    if ids.iter().any(|id| !valid(id)) {
        return None;
    }
    let mut out: Vec<String> = ids.to_vec();
    out.sort();
    out.dedup();
    (out.len() <= MAX_STEPS).then_some(out)
}

pub async fn skipped(db: &impl ConnectionTrait) -> Result<Vec<String>, DbErr> {
    let row = db
        .query_one_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "SELECT value FROM app_settings WHERE key = $1",
            [KEY.into()],
        ))
        .await?;
    let value: Option<String> = match row {
        Some(r) => r.try_get("", "value")?,
        None => None,
    };
    let ids: Vec<String> = value
        .map(|v| v.split(',').map(str::to_owned).collect())
        .unwrap_or_default();
    // What a person cannot have written (a hand-edited row) is dropped rather than shown.
    Ok(clean(&ids).unwrap_or_default())
}

/// Replaces the skipped steps (already `clean`ed). An empty list removes the row.
pub async fn save(db: &DatabaseConnection, by: Uuid, ids: &[String]) -> Result<(), DbErr> {
    if ids.is_empty() {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM app_settings WHERE key = $1",
            [KEY.into()],
        ))
        .await?;
        return Ok(());
    }
    db.execute_raw(Statement::from_sql_and_values(
        DbBackend::Postgres,
        "INSERT INTO app_settings (key, value, sealed, updated_by) VALUES ($1, $2, NULL, $3) \
         ON CONFLICT (key) DO UPDATE SET value = $2, sealed = NULL, updated_at = now(), updated_by = $3",
        [KEY.into(), ids.join(",").into(), by.into()],
    ))
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn ids_are_sorted_and_deduplicated() {
        assert_eq!(
            clean(&ids(&["email", "apps", "email", "backup"])),
            Some(ids(&["apps", "backup", "email"]))
        );
        assert_eq!(clean(&[]), Some(vec![]));
    }

    #[test]
    fn only_step_shaped_ids_are_accepted() {
        for bad in [
            "",
            "Email",
            "a b",
            "a,b",
            "a\n",
            "é",
            &"a".repeat(MAX_ID + 1),
        ] {
            assert_eq!(clean(&ids(&["ok", bad])), None, "{bad:?}");
        }
        assert!(clean(&ids(&["a-b_c9", &"a".repeat(MAX_ID)])).is_some());
    }

    #[test]
    fn there_is_a_cap_on_how_many() {
        let many: Vec<String> = (0..=MAX_STEPS).map(|i| format!("s{i}")).collect();
        assert_eq!(clean(&many), None);
        assert!(clean(&many[..MAX_STEPS]).is_some());
        // Repeats do not count twice.
        let repeated: Vec<String> = (0..MAX_STEPS * 2).map(|i| format!("s{}", i % 5)).collect();
        assert!(clean(&repeated).is_some());
    }
}

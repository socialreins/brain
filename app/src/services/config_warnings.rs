//! Which boot warnings an admin hid ("Got it, hide this" on the admin overview). A warning such
//! as "Stripe is set but billing is off" can be right for a server for a long time, so it is kept
//! quiet instead of shown to every admin on every visit. The choice is the install's, not the
//! browser's, kept in `app_settings` under `config.warnings.hidden` as `id:fingerprint` pairs.
//!
//! A hidden warning comes back when its text changes (its fingerprint no longer matches), so a
//! warning that now names another address is not kept quiet by the old "got it". A hidden warning
//! does not count anywhere an admin is nagged: the overview's `config_warnings` leaves it out, and so
//! does the "Check my setup" report.
use crate::config::warning::{ConfigWarning, FINGERPRINT_LEN};
use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement};
use std::collections::BTreeMap;
use uuid::Uuid;

const KEY: &str = "config.warnings.hidden";

/// A warning as the admin overview lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub text: String,
    /// The admin hid it and its text is still what they saw.
    pub hidden: bool,
}

/// `id:fingerprint,id:fingerprint`: a row nobody could have written through the API is dropped
/// entry by entry, never trusted.
fn parse(value: &str) -> BTreeMap<String, String> {
    value
        .split(',')
        .filter_map(|pair| {
            let (id, fingerprint) = pair.split_once(':')?;
            let id_ok = !id.is_empty()
                && id.len() <= 40
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
            let fingerprint_ok = fingerprint.len() == FINGERPRINT_LEN
                && fingerprint.bytes().all(|b| b.is_ascii_hexdigit());
            (id_ok && fingerprint_ok).then(|| (id.to_owned(), fingerprint.to_owned()))
        })
        .collect()
}

fn render(hidden: &BTreeMap<String, String>) -> String {
    hidden
        .iter()
        .map(|(id, fingerprint)| format!("{id}:{fingerprint}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Every current warning, in the order the server found them, each marked hidden when the admin
/// hid it and its text has not changed since.
pub fn items(current: &[ConfigWarning], hidden: &BTreeMap<String, String>) -> Vec<Item> {
    current
        .iter()
        .map(|w| Item {
            id: w.id.to_owned(),
            text: w.text.clone(),
            hidden: hidden.get(w.id).is_some_and(|f| *f == w.fingerprint()),
        })
        .collect()
}

/// The hidden warnings as saved: id to the fingerprint of the text the admin saw.
pub async fn saved(db: &impl ConnectionTrait) -> Result<BTreeMap<String, String>, DbErr> {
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
    Ok(value.map(|v| parse(&v)).unwrap_or_default())
}

/// `current` with what the admin hid applied.
pub async fn read(
    db: &impl ConnectionTrait,
    current: &[ConfigWarning],
) -> Result<Vec<Item>, DbErr> {
    Ok(items(current, &saved(db).await?))
}

/// Hides (`hide`) or shows again the warning `id`, then answers the list. `None` when no current
/// warning has that id. What was saved for warnings that are gone or changed is dropped on the way.
pub async fn set_hidden(
    db: &impl ConnectionTrait,
    by: Uuid,
    current: &[ConfigWarning],
    id: &str,
    hide: bool,
) -> Result<Option<Vec<Item>>, DbErr> {
    let Some(target) = current.iter().find(|w| w.id == id) else {
        return Ok(None);
    };
    let mut hidden = saved(db).await?;
    // Only what still holds: a warning that is gone, or reads differently now, is forgotten.
    hidden.retain(|known, seen| {
        current
            .iter()
            .any(|w| w.id == known && w.fingerprint() == *seen)
    });
    if hide {
        hidden.insert(id.to_owned(), target.fingerprint());
    } else {
        hidden.remove(id);
    }
    if hidden.is_empty() {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "DELETE FROM app_settings WHERE key = $1",
            [KEY.into()],
        ))
        .await?;
    } else {
        db.execute_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            "INSERT INTO app_settings (key, value, sealed, updated_by) VALUES ($1, $2, NULL, $3) \
             ON CONFLICT (key) DO UPDATE SET value = $2, sealed = NULL, updated_at = now(), updated_by = $3",
            [KEY.into(), render(&hidden).into(), by.into()],
        ))
        .await?;
    }
    Ok(Some(items(current, &hidden)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn warning(id: &'static str, text: &str) -> ConfigWarning {
        ConfigWarning::new(id, text)
    }

    fn hiding(current: &[ConfigWarning], ids: &[&str]) -> BTreeMap<String, String> {
        current
            .iter()
            .filter(|w| ids.contains(&w.id))
            .map(|w| (w.id.to_owned(), w.fingerprint()))
            .collect()
    }

    #[test]
    fn nothing_is_hidden_until_an_admin_hides_it() {
        let now = [warning("a", "one"), warning("b", "two")];
        let list = items(&now, &BTreeMap::new());
        assert_eq!(
            list.iter()
                .map(|i| (i.id.as_str(), i.hidden))
                .collect::<Vec<_>>(),
            [("a", false), ("b", false)]
        );
        assert_eq!(list[1].text, "two");
    }

    #[test]
    fn a_hidden_warning_stays_hidden_while_its_text_is_the_same() {
        let now = [warning("a", "one"), warning("b", "two")];
        let list = items(&now, &hiding(&now, &["b"]));
        assert!(!list[0].hidden);
        assert!(list[1].hidden);
    }

    #[test]
    fn a_hidden_warning_shows_again_when_its_text_changes() {
        let before = [warning("a", "BRAIN_URL still points at localhost")];
        let hidden = hiding(&before, &["a"]);
        let after = [warning("a", "BRAIN_URL still points at 127.0.0.1")];
        assert!(!items(&after, &hidden)[0].hidden);
    }

    #[test]
    fn a_hidden_warning_that_is_gone_is_not_listed() {
        let before = [warning("a", "one"), warning("b", "two")];
        let hidden = hiding(&before, &["a", "b"]);
        let after = [warning("b", "two")];
        let list = items(&after, &hidden);
        assert_eq!(list.len(), 1);
        assert!(list[0].hidden);
    }

    #[test]
    fn the_saved_value_round_trips_and_drops_what_nobody_could_have_written() {
        let now = [warning("a_b", "one"), warning("c9", "two")];
        let hidden = hiding(&now, &["a_b", "c9"]);
        assert_eq!(parse(&render(&hidden)), hidden);
        assert_eq!(parse(""), BTreeMap::new());
        let good = format!("c9:{}", now[1].fingerprint());
        for bad in [
            "no-colon",
            ":abcdef01",
            "Up:abcdef01",
            "a b:abcdef01",
            "a:abc",
            "a:abcdef0g",
            "a:abcdef012",
        ] {
            assert_eq!(parse(&format!("{bad},{good}")).len(), 1, "{bad}");
        }
    }
}

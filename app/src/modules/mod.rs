//! The optional parts of the server (the plan repo's `plan/modules.md`). Every module is off
//! until an admin turns it on, or `MODULES` names it.

/// Each module and the setting that switches it.
pub const ALL: &[(&str, &str)] = &[("billing", "billing.enabled"), ("docs", "module.docs")];

/// Whether the setting `key` switches a module.
pub mod billing;

pub fn switches(key: &str) -> bool {
    ALL.iter().any(|(_, k)| *k == key)
}

/// `MODULES=billing,docs`: the value it gives every module's switch.
pub fn from_list(list: &str) -> Result<Vec<(&'static str, bool)>, String> {
    let named: Vec<&str> = list
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .collect();
    if let Some(unknown) = named.iter().find(|n| ALL.iter().all(|(a, _)| a != *n)) {
        let known: Vec<&str> = ALL.iter().map(|(name, _)| *name).collect();
        return Err(format!(
            "MODULES: no module named {unknown:?} (there are: {})",
            known.join(", ")
        ));
    }
    Ok(ALL
        .iter()
        .map(|(name, key)| (*key, named.contains(name)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_names_what_is_on_and_the_rest_is_off() {
        assert_eq!(
            from_list(" docs ,").unwrap(),
            vec![("billing.enabled", false), ("module.docs", true)]
        );
        let err = from_list("billing,blog").unwrap_err();
        assert!(err.contains("\"blog\""), "{err}");
    }
}

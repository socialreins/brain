//! One boot warning with a stable id. The text can be reworded or carry a changed value; the id is
//! what an admin's "hide this" is remembered under (`services::config_warnings`).

/// A setting that starts fine but is probably a slip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigWarning {
    /// Lower case letters, digits and `_`, the same for the life of the warning.
    pub id: &'static str,
    pub text: String,
}

impl ConfigWarning {
    pub fn new(id: &'static str, text: impl Into<String>) -> Self {
        Self {
            id,
            text: text.into(),
        }
    }

    /// A short fingerprint of the text: a hidden warning shows again when this changes, so a
    /// warning that now names another address, or says something else, is not kept quiet.
    pub fn fingerprint(&self) -> String {
        socialreins_core::token::digest(self.text.as_bytes())[..FINGERPRINT_LEN].to_owned()
    }
}

/// Hex characters of a fingerprint.
pub const FINGERPRINT_LEN: usize = 8;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fingerprint_follows_the_text_not_the_id() {
        let a = ConfigWarning::new("a", "REVIEW_LOGIN_TOKEN is set");
        let b = ConfigWarning::new("b", "REVIEW_LOGIN_TOKEN is set");
        let c = ConfigWarning::new("a", "REVIEW_LOGIN_TOKEN is set again");
        assert_eq!(a.fingerprint(), b.fingerprint());
        assert_ne!(a.fingerprint(), c.fingerprint());
        assert_eq!(a.fingerprint().len(), FINGERPRINT_LEN);
        assert!(a.fingerprint().bytes().all(|b| b.is_ascii_hexdigit()));
    }
}

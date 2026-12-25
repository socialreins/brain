//! What `review` accepts: the bodies and queries its handlers read.
use serde::Deserialize;
use socialreins_core::team::name_up_to;
use utoipa::ToSchema;
use uuid::Uuid;

use super::Invalid;

const MAX_NAME: usize = 60;
const MAX_COMMENT: usize = 1000;
const DEFAULT_DAYS: i64 = 14;
const MAX_DAYS: i64 = 90;
/// Most posts one link carries.
pub const MAX_POSTS: usize = 50;

#[derive(Deserialize, ToSchema)]
pub struct NewLinkInput {
    /// What the client sees as the page's title: 1 to 60 characters.
    #[serde(default)]
    pub name: String,
    /// 1 to 50 drafts or scheduled posts of the team.
    #[serde(default)]
    pub post_ids: Vec<Uuid>,
    /// 1 to 90, default 14.
    pub expires_in_days: Option<i64>,
    /// Optional password the client must enter before seeing the posts: 4 to 100 characters.
    pub password: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct DecisionInput {
    /// `approved` or `changes`.
    #[serde(default)]
    pub decision: String,
    /// The `version` of the post the client was looking at.
    #[serde(default)]
    pub version: String,
    /// At most 1000 characters; required for `changes`.
    pub comment: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct MessageInput {
    /// 1 to 1000 characters.
    #[serde(default)]
    pub text: String,
}

impl MessageInput {
    /// The comment as saved, or the rule broken.
    pub fn validated(self) -> Result<String, Invalid> {
        comment_of(Some(self.text))
            .map_err(Invalid::code)?
            .ok_or(Invalid::code("comment_required"))
    }
}

/// What a new link holds, cleaned.
pub struct NewLink {
    pub name: String,
    pub days: i64,
    /// Sorted, each once.
    pub post_ids: Vec<Uuid>,
    /// The password as typed, when the link is protected.
    pub password: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct UnlockInput {
    /// The password chosen when the link was made.
    #[serde(default)]
    pub password: String,
}

impl NewLinkInput {
    /// The name, the lifetime, the posts and the optional password, or the `field` `422
    /// invalid_link` names.
    pub fn validated(self) -> Result<NewLink, Invalid> {
        let bad = |field| Invalid::field("invalid_link", field);
        let name = name_up_to(&self.name, MAX_NAME).ok_or(bad("name"))?;
        let days = self.expires_in_days.unwrap_or(DEFAULT_DAYS);
        if !(1..=MAX_DAYS).contains(&days) {
            return Err(bad("expires_in_days"));
        }
        let mut post_ids = self.post_ids;
        post_ids.sort();
        post_ids.dedup();
        if post_ids.is_empty() || post_ids.len() > MAX_POSTS {
            return Err(bad("post_ids"));
        }
        let password = self
            .password
            .filter(|p| !p.is_empty())
            .map(|p| {
                let n = p.chars().count();
                if (4..=100).contains(&n) && !p.chars().any(char::is_control) {
                    Ok(p)
                } else {
                    Err(bad("password"))
                }
            })
            .transpose()?;
        Ok(NewLink {
            name,
            days,
            post_ids,
            password,
        })
    }
}

impl UnlockInput {
    /// The password typed, when it is not empty; else `422 invalid_password`.
    pub fn validated(&self) -> Result<&str, Invalid> {
        if self.password.is_empty() || self.password.chars().count() > 100 {
            Err(Invalid::code("invalid_password"))
        } else {
            Ok(&self.password)
        }
    }
}

/// A comment as saved: trimmed, empty is none, no control characters but a line break or a tab.
pub fn comment_of(raw: Option<String>) -> Result<Option<String>, &'static str> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let text = raw.trim();
    if text.chars().count() > MAX_COMMENT
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
    {
        return Err("invalid_comment");
    }
    Ok((!text.is_empty()).then(|| text.replace("\r\n", "\n")))
}

impl DecisionInput {
    /// The comment as saved (`changes` needs one), or the rule broken.
    pub fn validated(&self) -> Result<Option<String>, Invalid> {
        if !matches!(self.decision.as_str(), "approved" | "changes") {
            return Err(Invalid::code("invalid_decision"));
        }
        let version_ok = self.version.len() == 32
            && self
                .version
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !version_ok {
            return Err(Invalid::code("invalid_version"));
        }
        let comment = comment_of(self.comment.clone()).map_err(Invalid::code)?;
        if self.decision == "changes" && comment.is_none() {
            return Err(Invalid::code("comment_required"));
        }
        Ok(comment)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_comment_is_trimmed_and_plain() {
        assert_eq!(comment_of(None), Ok(None));
        assert_eq!(comment_of(Some("  ".into())), Ok(None));
        assert_eq!(
            comment_of(Some(" Fix the date\r\nplease ".into())),
            Ok(Some("Fix the date\nplease".into()))
        );
        assert!(comment_of(Some("a\u{0}b".into())).is_err());
        assert!(comment_of(Some("x".repeat(1001))).is_err());
        assert!(comment_of(Some("x".repeat(1000))).is_ok());
    }

    #[test]
    fn a_message_needs_words() {
        let of = |text: &str| MessageInput { text: text.into() }.validated();
        assert_eq!(of(" Why Friday? ").ok().as_deref(), Some("Why Friday?"));
        assert_eq!(of(" \n").err().map(|i| i.code), Some("comment_required"));
        assert_eq!(
            of(&"x".repeat(1001)).err().map(|i| i.code),
            Some("invalid_comment")
        );
    }

    fn link(name: &str, days: Option<i64>, ids: Vec<Uuid>) -> NewLinkInput {
        NewLinkInput {
            name: name.into(),
            post_ids: ids,
            expires_in_days: days,
            password: None,
        }
    }

    #[test]
    fn a_link_needs_a_name_a_lifetime_and_1_to_50_posts() {
        let field = |l: NewLinkInput| l.validated().err().and_then(|i| i.field);
        let one = vec![Uuid::nil()];
        assert_eq!(field(link("", None, one.clone())), Some("name"));
        assert_eq!(
            field(link("a", Some(0), one.clone())),
            Some("expires_in_days")
        );
        assert_eq!(
            field(link("a", Some(91), one.clone())),
            Some("expires_in_days")
        );
        assert_eq!(field(link("a", None, vec![])), Some("post_ids"));
        let many: Vec<Uuid> = (0..51).map(|_| Uuid::new_v4()).collect();
        assert_eq!(field(link("a", None, many.clone())), Some("post_ids"));
        let ok = link(" A ", None, vec![Uuid::max(), Uuid::nil(), Uuid::nil()])
            .validated()
            .unwrap();
        assert_eq!((ok.name.as_str(), ok.days), ("A", 14));
        assert_eq!(ok.password, None);
        assert_eq!(ok.post_ids, vec![Uuid::nil(), Uuid::max()]);
        assert!(link("a", Some(90), many[..50].to_vec()).validated().is_ok());
    }

    fn decision(decision: &str, version: &str, comment: Option<&str>) -> DecisionInput {
        DecisionInput {
            decision: decision.into(),
            version: version.into(),
            comment: comment.map(str::to_owned),
        }
    }

    #[test]
    fn a_password_is_optional_and_plain() {
        let password = |value: Option<&str>| {
            let mut l = link("A", None, vec![Uuid::nil()]);
            l.password = value.map(str::to_owned);
            l
        };
        assert_eq!(password(None).validated().unwrap().password, None);
        assert_eq!(password(Some("")).validated().unwrap().password, None);
        assert_eq!(
            password(Some("  secret  "))
                .validated()
                .unwrap()
                .password
                .as_deref(),
            Some("  secret  ")
        );
        assert_eq!(
            password(Some("abc"))
                .validated()
                .err()
                .and_then(|i| i.field),
            Some("password")
        );
        assert_eq!(
            password(Some("a\u{0}bc"))
                .validated()
                .err()
                .and_then(|i| i.field),
            Some("password")
        );
        match (UnlockInput {
            password: "".into(),
        })
        .validated()
        {
            Err(i) => assert_eq!(i.code, "invalid_password"),
            Ok(_) => panic!("empty password accepted"),
        }
        assert_eq!(
            UnlockInput {
                password: "pw".into()
            }
            .validated(),
            Ok("pw")
        );
    }

    #[test]
    fn a_decision_names_the_rule_it_breaks() {
        let v = "0123456789abcdef0123456789abcdef";
        let code = |d: DecisionInput| d.validated().err().map(|i| i.code);
        assert_eq!(code(decision("maybe", v, None)), Some("invalid_decision"));
        assert_eq!(
            code(decision("approved", "XYZ", None)),
            Some("invalid_version")
        );
        assert_eq!(
            code(decision("approved", &v.to_uppercase(), None)),
            Some("invalid_version")
        );
        assert_eq!(
            code(decision("approved", v, Some("a\u{0}"))),
            Some("invalid_comment")
        );
        assert_eq!(
            code(decision("changes", v, Some(" "))),
            Some("comment_required")
        );
        assert_eq!(decision("approved", v, None).validated(), Ok(None));
        assert_eq!(
            decision("changes", v, Some(" Fix ")).validated(),
            Ok(Some("Fix".into()))
        );
    }
}

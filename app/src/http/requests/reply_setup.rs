//! What `reply_setup` accepts: the bodies and queries its handlers read.
use crate::services::reply_rules::{
    recognise, Check, Rule, LANGUAGE_NAMES, MAX_INSTRUCTIONS_CHARS, MAX_RULES, MAX_RULE_CHARS,
};
use schemars::JsonSchema;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RuleInput {
    /// The id of a rule saved before, to keep it (a set switches team rules off by id);
    /// absent for a new rule.
    #[serde(default)]
    pub id: Option<Uuid>,
    /// 1 to 200 characters, one line.
    pub text: String,
    /// `false`: state the rule only, never check it. Absent: `true`.
    #[serde(default = "yes")]
    pub checked: bool,
    /// A check set by hand, for a rule whose words name none. Leave it out to have the check
    /// read from the words: a wording that is recognised always wins over this.
    #[serde(default)]
    pub check: Option<Check>,
    /// As answered: `true` says `check` was read from the words, so it is read again and the
    /// `check` sent along is ignored. A saved rule can be sent back as it was answered.
    #[serde(default)]
    pub recognised: bool,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplySetupInput {
    /// Up to 2000 characters; empty or null for none.
    #[serde(default)]
    pub instructions: Option<String>,
    /// Up to 30, the whole list (a rule left out is deleted).
    #[serde(default)]
    pub rules: Vec<RuleInput>,
    /// "I want none": needed to save a level with no instructions and no rules.
    #[serde(default)]
    pub none: bool,
    /// A set only: `off` or `suggest` for this set alone; null follows the team's switch.
    #[serde(default)]
    pub mode: Option<String>,
    /// A set only: the ids of the team rules to switch off for this set. An id that is no
    /// rule of the team is dropped.
    #[serde(default)]
    pub rules_off: Vec<Uuid>,
    /// The languages replies may be in. Absent: left as they are. A set sends `primary: null`
    /// to follow the team's languages again.
    #[serde(default)]
    pub languages: Option<LanguagesInput>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LanguagesInput {
    /// ISO 639-1 code of one of the listed languages. The team: null is English.
    pub primary: Option<String>,
    /// Up to 5 more, not the primary one.
    #[serde(default)]
    pub extra: Vec<String>,
}

#[derive(Deserialize, IntoParams, JsonSchema)]
pub struct PreviewQuery {
    /// A live set of the team: the preview is the team's part with this set's on top. Absent:
    /// the team's alone.
    pub set: Option<Uuid>,
}

fn yes() -> bool {
    true
}

/// The most languages a level may add beside its primary one.
pub const MAX_EXTRA_LANGUAGES: usize = 5;

/// The languages as they are kept: known codes only, each once, the primary one not among the
/// others. The error is the `422` code.
pub fn languages_from(
    input: LanguagesInput,
) -> Result<(Option<String>, Vec<String>), &'static str> {
    let known = |c: &str| LANGUAGE_NAMES.iter().any(|(code, _)| *code == c);
    let primary = input.primary.filter(|p| !p.is_empty());
    if primary.as_deref().is_some_and(|p| !known(p)) {
        return Err("invalid_language");
    }
    let mut extra: Vec<String> = Vec::new();
    for c in input.extra {
        if !known(&c) {
            return Err("invalid_language");
        }
        if primary.as_deref() != Some(c.as_str()) && !extra.contains(&c) {
            extra.push(c);
        }
    }
    if extra.len() > MAX_EXTRA_LANGUAGES {
        return Err("too_many_languages");
    }
    // Other languages with no primary one are beside English.
    if primary.is_none() {
        extra.retain(|c| c != "en");
    }
    Ok((primary, extra))
}

/// The rules as they are kept: trimmed to one line, the check read from the words, a repeated
/// rule kept once. The error is the `422` code.
pub fn rules_from(input: Vec<RuleInput>) -> Result<Vec<Rule>, &'static str> {
    if input.len() > MAX_RULES {
        return Err("too_many_rules");
    }
    let mut out: Vec<Rule> = Vec::with_capacity(input.len());
    for r in input {
        let text = r.text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() || text.chars().count() > MAX_RULE_CHARS {
            return Err("invalid_rule");
        }
        if out
            .iter()
            .any(|o| o.text.to_lowercase() == text.to_lowercase())
        {
            continue;
        }
        let read = recognise(&text).filter(|_| r.checked);
        let given = r.check.filter(|_| r.checked && !r.recognised);
        if read.is_none() && given.as_ref().is_some_and(|c| !c.valid()) {
            return Err("invalid_check");
        }
        let recognised = read.is_some();
        let check = read.or(given).map(|c| match c {
            Check::BannedText { text } => Check::BannedText {
                text: text.trim().to_owned(),
            },
            other => other,
        });
        // An id is kept as sent, unless another rule of this list already has it.
        let id =
            r.id.filter(|id| out.iter().all(|o| o.id != *id))
                .unwrap_or_else(Uuid::now_v7);
        out.push(Rule {
            id,
            text,
            checked: r.checked,
            check,
            recognised,
        });
    }
    Ok(out)
}

/// What a `PUT` saves, after its checks.
pub struct Save {
    pub instructions: String,
    pub rules: Vec<Rule>,
    /// The save finishes the level's setup (it has content, or `none` was confirmed).
    pub marks: bool,
}

/// The checks both levels share. `mode_only` (a set): a save with nothing but the set's switch
/// is fine and leaves the setup as it was.
impl ReplySetupInput {
    pub fn validated(self, mode_only: bool) -> Result<Save, &'static str> {
        let input = self;
        let instructions = input.instructions.unwrap_or_default().trim().to_owned();
        if instructions.chars().count() > MAX_INSTRUCTIONS_CHARS {
            return Err("invalid_instructions");
        }
        let rules = rules_from(input.rules)?;
        let content = !instructions.is_empty() || !rules.is_empty() || !input.rules_off.is_empty();
        if !content && !input.none && !mode_only {
            return Err("confirm_none");
        }
        Ok(Save {
            instructions,
            rules,
            marks: content || input.none,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(text: &str) -> RuleInput {
        RuleInput {
            id: None,
            text: text.into(),
            checked: true,
            check: None,
            recognised: false,
        }
    }

    #[test]
    fn a_saved_rule_gets_its_check_from_its_words() {
        let hand = Check::MaxWords { max: 20 };
        let id = Uuid::now_v7();
        let rules = rules_from(vec![
            input("  No em   dashes "),
            input("no EM dashes"),
            RuleInput {
                id: Some(id),
                check: Some(hand.clone()),
                ..input("Keep it tight")
            },
            // Sent back as answered after its words changed: the old check does not stick.
            RuleInput {
                id: Some(id),
                check: Some(Check::NoEmoji),
                recognised: true,
                ..input("No emoji unless they use one")
            },
            // A recognised wording wins over a check sent along.
            RuleInput {
                check: Some(Check::MaxSentences { max: 2 }),
                ..input("Max 3 sentences")
            },
            RuleInput {
                checked: false,
                ..input("Never say sorry")
            },
        ])
        .unwrap();
        let got: Vec<(&str, Option<&Check>, bool)> = rules
            .iter()
            .map(|r| (r.text.as_str(), r.check.as_ref(), r.recognised))
            .collect();
        let dash = Check::BannedText {
            text: "\u{2014}".into(),
        };
        assert_eq!(
            got,
            vec![
                ("No em dashes", Some(&dash), true),
                ("Keep it tight", Some(&hand), false),
                ("No emoji unless they use one", None, false),
                (
                    "Max 3 sentences",
                    Some(&Check::MaxSentences { max: 3 }),
                    true
                ),
                ("Never say sorry", None, false),
            ]
        );
        assert_eq!(rules[1].id, id);
        assert_ne!(rules[2].id, id, "an id is one rule's");
        assert_eq!(rules_from(vec![input(" ")]).err(), Some("invalid_rule"));
        let long = "r".repeat(MAX_RULE_CHARS + 1);
        assert_eq!(rules_from(vec![input(&long)]).err(), Some("invalid_rule"));
        let bad = RuleInput {
            check: Some(Check::MaxWords { max: 0 }),
            ..input("Keep it tight")
        };
        assert_eq!(rules_from(vec![bad]).err(), Some("invalid_check"));
        let many = (0..=MAX_RULES)
            .map(|n| input(&format!("Rule {n}")))
            .collect();
        assert_eq!(rules_from(many).err(), Some("too_many_rules"));
    }
    #[test]
    fn languages_are_kept_as_known_codes_each_once() {
        let kept = |primary: Option<&str>, extra: &[&str]| {
            languages_from(LanguagesInput {
                primary: primary.map(str::to_owned),
                extra: extra.iter().map(|c| (*c).to_owned()).collect(),
            })
        };
        assert_eq!(kept(None, &[]), Ok((None, vec![])));
        // The primary language is not repeated among the others, and nothing is kept twice.
        assert_eq!(
            kept(Some("bn"), &["en", "bn", "en"]),
            Ok((Some("bn".into()), vec!["en".into()]))
        );
        // Without a primary language English is the primary one, so it is not an extra.
        assert_eq!(kept(None, &["en", "hi"]), Ok((None, vec!["hi".into()])));
        assert_eq!(kept(Some("xx"), &[]), Err("invalid_language"));
        assert_eq!(kept(Some("en"), &["xx"]), Err("invalid_language"));
        assert_eq!(
            kept(Some("en"), &["bn", "hi", "ar", "fr", "de", "es"]),
            Err("too_many_languages")
        );
    }
}

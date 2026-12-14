//! A team's own instructions and rules for AI replies (decision 0037 in ArchBoss, step 2), with
//! no database: what a level saved (`Saved`), how the team's and a set's are combined
//! (`combine`), the block the prompt carries (`Layer::block`), the checks a program can run on
//! an answer (`Check`) and the rule wordings recognised as one (`recognise`).
//!
//! Two levels: the team and one social set. A set inherits the team's and adds to it:
//!
//! - instructions: the team's, then the set's. Both are in the prompt, and the prompt says the
//!   set's wins where they disagree.
//! - rules: the team's, then the set's (a set's rule with the same words as a team rule is not
//!   said twice). A set can switch single team rules off for itself (`Saved::rules_off`); it
//!   cannot switch off its own (it deletes them).
//!
//! Rules are hard limits. Every rule is stated in the prompt; a rule with a `Check` is also
//! checked on each answer (`Layer::broken_by`), and `ai_settings::suggest` asks once more for
//! the ones that broke one, then drops what still does.
//!
//! Learned lines (step 3) are the third part of the layer and the weakest: short lines a
//! learning run wrote from the replies the team sent (`reply_learning`). `combine` adds them
//! after the rules, a set's own before the team's, and `Layer::block` writes them as
//! `<learned>`. Rules always win, so a learned line that goes against a checked rule never
//! reaches the prompt (`against`): it is kept in `Layer::learned_off` to show.
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::services::ai;

/// Longest instructions one level may save, most rules it may hold, and the longest rule.
pub const MAX_INSTRUCTIONS_CHARS: usize = 2000;
pub const MAX_RULES: usize = 30;
pub const MAX_RULE_CHARS: usize = 200;
/// Longest text a `banned_text` check looks for, and the largest limit a `max_*` check takes.
pub const MAX_BANNED_CHARS: usize = 100;
pub const MAX_LIMIT: u32 = 10_000;
/// Most learned lines one level holds, and the longest one.
pub const MAX_LEARNED: usize = 12;
pub const MAX_LEARNED_CHARS: usize = 200;

/// What a program checks on every suggestion, for a rule it can check.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Check {
    /// The reply never holds `text` (a character, a word or a phrase), in any case. A text
    /// that starts or ends with a letter or digit matches whole words only, so `hi` is not
    /// found in `this`.
    BannedText { text: String },
    /// No emoji, also when the person used one.
    NoEmoji,
    /// No hashtags.
    NoHashtags,
    /// At most `max` sentences.
    MaxSentences { max: u32 },
    /// At most `max` characters, as a person counts them (grapheme clusters).
    MaxCharacters { max: u32 },
    /// At most `max` words.
    MaxWords { max: u32 },
}

/// `text` for comparing: NFKC, lowercase, a typographic apostrophe as a plain one.
fn fold(text: &str) -> String {
    text.nfkc()
        .map(|c| if c == '\u{2019}' { '\'' } else { c })
        .collect::<String>()
        .to_lowercase()
}

fn sentence_end(c: char) -> bool {
    ".!?\u{2026}\u{3002}\u{FF01}\u{FF1F}\u{0964}\u{061F}".contains(c)
}

/// Sentences in `text`: runs of words closed by a sentence mark that ends a word (`3.5` and
/// `example.com` are not ends), plus an unclosed last one.
/// shortcut: an abbreviation with a full stop ("e.g. this") counts as an end, so the check
/// can only be stricter than a reader, never looser.
pub fn sentences(text: &str) -> usize {
    let mut count = 0;
    let mut words = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if sentence_end(c) {
            // The CJK and Bangla marks need no space after them.
            let wide = "\u{3002}\u{FF01}\u{FF1F}\u{0964}".contains(c);
            let closes = wide || chars.peek().is_none_or(|n| !n.is_alphanumeric());
            if words && closes {
                count += 1;
                words = false;
            }
        } else if c.is_alphanumeric() {
            words = true;
        }
    }
    count + usize::from(words)
}

impl Check {
    /// Whether a check a client wrote by hand can be kept.
    pub fn valid(&self) -> bool {
        match self {
            Self::BannedText { text } => {
                let t = text.trim();
                !t.is_empty() && t.chars().count() <= MAX_BANNED_CHARS
            }
            Self::NoEmoji | Self::NoHashtags => true,
            Self::MaxSentences { max } | Self::MaxCharacters { max } | Self::MaxWords { max } => {
                (1..=MAX_LIMIT).contains(max)
            }
        }
    }

    /// Whether `reply` breaks this check.
    pub fn broken_by(&self, reply: &str) -> bool {
        let over = |n: usize, max: u32| n > usize::try_from(max).unwrap_or(usize::MAX);
        match self {
            Self::BannedText { text } => holds(reply, text),
            Self::NoEmoji => reply.chars().any(ai::emoji),
            Self::NoHashtags => ai::has_hashtag(reply),
            Self::MaxSentences { max } => over(sentences(reply), *max),
            Self::MaxCharacters { max } => over(reply.trim().graphemes(true).count(), *max),
            Self::MaxWords { max } => {
                let words = reply
                    .split_whitespace()
                    .filter(|w| w.chars().any(char::is_alphanumeric));
                over(words.count(), *max)
            }
        }
    }
}

/// Whether `reply` holds `banned` in any case; whole words only where `banned` starts or ends
/// with a letter or digit.
fn holds(reply: &str, banned: &str) -> bool {
    let (hay, needle) = (fold(reply), fold(banned.trim()));
    if needle.is_empty() {
        return false;
    }
    let first = needle.chars().next().is_some_and(char::is_alphanumeric);
    let last = needle.chars().last().is_some_and(char::is_alphanumeric);
    hay.match_indices(&needle).any(|(at, found)| {
        let before = hay[..at].chars().next_back();
        let after = hay[at + found.len()..].chars().next();
        !(first && before.is_some_and(char::is_alphanumeric))
            && !(last && after.is_some_and(char::is_alphanumeric))
    })
}

/// "No", "Never use", "Avoid" and the like, before the thing a rule bans.
const NO: &str = r"(?:no|never use|never include|don't use|do not use|don't include|do not include|avoid|without)(?: any)?";
const NUMBER: &str = r"\d{1,5}|one|two|three|four|five|six|seven|eight|nine|ten";
const UNIT: &str = r"sentences?|characters?|chars?|words?";

fn rx(pattern: &str) -> Regex {
    Regex::new(&format!("(?i)^(?:{pattern})$")).expect("regex")
}

static EM_DASH: LazyLock<Regex> =
    LazyLock::new(|| rx(&format!("{NO} (?:em[ -]?dash(?:es)?|\u{2014})")));
static EMOJI: LazyLock<Regex> = LazyLock::new(|| rx(&format!("{NO} emojis?")));
static HASHTAGS: LazyLock<Regex> = LazyLock::new(|| rx(&format!("{NO} (?:hashtags?|#)")));
/// "Max 2 sentences", "At most 200 characters per reply", "No more than twenty words".
static MAX_FIRST: LazyLock<Regex> = LazyLock::new(|| {
    rx(&format!(
        r"(?:max(?:imum)?(?: of)?|at most|no more than|not more than|up to|limit(?:ed)? to|keep (?:it|replies|each reply) to) ({NUMBER}) ({UNIT})(?: (?:per|a|each|in a|in each) (?:reply|answer|message))?"
    ))
});
/// "2 sentences max", "200 characters or less".
static MAX_LAST: LazyLock<Regex> = LazyLock::new(|| {
    rx(&format!(
        r"({NUMBER}) ({UNIT}) (?:max(?:imum)?|at most|or less|or fewer)"
    ))
});
/// "Never say X", "Don't say X", "Don't use the word X", "Never write the phrase X".
static NEVER_SAY: LazyLock<Regex> = LazyLock::new(|| {
    rx(
        r"(?:never|don't|do not) (?:say(?: the (?:words?|phrase|term))?|(?:use|write|include) the (?:words?|phrase|term)) (.+)",
    )
});

/// Unquoted words a "Never say X" may name and still be read as the words themselves: a
/// longer X is more likely an idea ("never say we will refund them") than a phrase.
const MAX_PLAIN_WORDS: usize = 3;

/// The check a rule's wording names, for the obvious forms only: no em dashes, no emoji, no
/// hashtags, a most of sentences, characters or words, and never saying a word or phrase.
/// Deterministic and read from the words alone (no model): anything else is `None` and the
/// rule is only stated in the prompt.
pub fn recognise(rule: &str) -> Option<Check> {
    let text: String = rule
        .replace('\u{2019}', "'")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let text = text.trim_end_matches(['.', '!']).trim();
    if EM_DASH.is_match(text) {
        return Some(Check::BannedText {
            text: "\u{2014}".into(),
        });
    }
    if EMOJI.is_match(text) {
        return Some(Check::NoEmoji);
    }
    if HASHTAGS.is_match(text) {
        return Some(Check::NoHashtags);
    }
    if let Some(c) = MAX_FIRST.captures(text).or_else(|| MAX_LAST.captures(text)) {
        let max = number(&c[1])?;
        let unit = c[2].to_lowercase();
        return Some(match unit.chars().next()? {
            's' => Check::MaxSentences { max },
            'c' => Check::MaxCharacters { max },
            _ => Check::MaxWords { max },
        })
        .filter(Check::valid);
    }
    let said = NEVER_SAY.captures(text)?;
    let said = said[1].trim();
    let quotes = ['"', '\'', '\u{201C}', '\u{201D}', '\u{2018}', '`'];
    let inner = said.trim_matches(quotes).trim();
    let quoted = said.len() > inner.len() && said.starts_with(quotes) && said.ends_with(quotes);
    // More than one quoted phrase, or a list, is not one text to look for.
    if inner.contains(['"', '\u{201C}', '\u{201D}', ',']) {
        return None;
    }
    if !quoted && inner.split(' ').count() > MAX_PLAIN_WORDS {
        return None;
    }
    Some(Check::BannedText { text: inner.into() }).filter(Check::valid)
}

fn number(word: &str) -> Option<u32> {
    const WORDS: [&str; 10] = [
        "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
    ];
    let word = word.to_lowercase();
    match WORDS.iter().position(|w| *w == word) {
        Some(at) => u32::try_from(at + 1).ok(),
        None => word.parse().ok(),
    }
}

fn yes() -> bool {
    true
}

/// One rule as it is kept and answered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Rule {
    /// Stable while the rule is saved again with it: a set names the team rules it switches
    /// off by this.
    pub id: Uuid,
    /// The rule in the team's words, 1 to 200 characters.
    pub text: String,
    /// `false`: the team asked for this rule to be stated only, never checked.
    #[serde(default = "yes")]
    pub checked: bool,
    /// What is checked on every suggestion; null for a rule that is only stated.
    pub check: Option<Check>,
    /// `check` was read from the rule's own words when it was saved ("checked automatically").
    #[serde(default)]
    pub recognised: bool,
}

/// One learned line of a level that may go into the prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Learned {
    pub id: Uuid,
    pub text: String,
}

/// What one level (the team, or one set) saved.
#[derive(Clone, Debug, Default)]
pub struct Saved {
    pub instructions: String,
    pub rules: Vec<Rule>,
    /// A set only: the ids of the team rules it switched off for itself.
    pub rules_off: Vec<Uuid>,
    /// The level's learned lines in their order; empty while the team does not learn.
    pub learned: Vec<Learned>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Team,
    Set,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Self::Team => "team",
            Self::Set => "set",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Instructions,
    Rule,
    Learned,
}

/// One part of the combined layer and the level it comes from.
#[derive(Clone, Debug)]
pub struct Line {
    pub kind: Kind,
    pub from: Level,
    pub text: String,
    /// A rule's id and check.
    pub rule: Option<Uuid>,
    pub check: Option<Check>,
    /// A learned line's id.
    pub learned: Option<Uuid>,
}

/// A learned line left out of the prompt because it goes against a checked rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftOut {
    pub id: Uuid,
    pub from: Level,
    pub text: String,
    /// The rule it goes against, in the team's words.
    pub rule: String,
}

/// The languages a team's replies may be in (decision 0040): a primary one, which a reply
/// falls back to, and any number of others. Codes are those of `automations::LANGUAGES`; an
/// empty `primary` is English, the default.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Languages {
    pub primary: String,
    pub extra: Vec<String>,
}

/// The languages a team may pick, by ISO 639-1 code: the same ones a condition can name
/// (`automations::LANGUAGES`), with their names for people.
pub const LANGUAGE_NAMES: [(&str, &str); 23] = [
    ("ar", "Arabic"),
    ("bn", "Bengali"),
    ("de", "German"),
    ("en", "English"),
    ("es", "Spanish"),
    ("fa", "Persian"),
    ("fr", "French"),
    ("he", "Hebrew"),
    ("hi", "Hindi"),
    ("id", "Indonesian"),
    ("it", "Italian"),
    ("ja", "Japanese"),
    ("ko", "Korean"),
    ("nl", "Dutch"),
    ("pl", "Polish"),
    ("pt", "Portuguese"),
    ("ru", "Russian"),
    ("th", "Thai"),
    ("tr", "Turkish"),
    ("uk", "Ukrainian"),
    ("ur", "Urdu"),
    ("vi", "Vietnamese"),
    ("zh", "Chinese"),
];

/// The name of a language code; the code itself for one that is not listed.
pub fn language_name(code: &str) -> &str {
    LANGUAGE_NAMES
        .iter()
        .find(|(c, _)| *c == code)
        .map_or(code, |(_, n)| n)
}

/// The writing systems `Languages::allows` tells apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Script {
    Latin,
    Arabic,
    Bengali,
    Cyrillic,
    Devanagari,
    Han,
    Hangul,
    Hebrew,
    Kana,
    Thai,
}

/// The script a letter is written in; `None` for one of a script not listed (Greek, say),
/// which no language of the list uses.
fn script_of(c: char) -> Option<Script> {
    Some(match u32::from(c) {
        0x0041..=0x024F | 0x1E00..=0x1EFF => Script::Latin,
        0x0400..=0x052F => Script::Cyrillic,
        0x0590..=0x05FF => Script::Hebrew,
        0x0600..=0x06FF | 0x0750..=0x077F | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => Script::Arabic,
        0x0900..=0x097F => Script::Devanagari,
        0x0980..=0x09FF => Script::Bengali,
        0x0E00..=0x0E7F => Script::Thai,
        0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF => Script::Hangul,
        0x3040..=0x30FF => Script::Kana,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF => Script::Han,
        _ => return None,
    })
}

/// The scripts a language is written in.
fn scripts_of(code: &str) -> &'static [Script] {
    match code {
        "ar" | "fa" | "ur" => &[Script::Arabic],
        "bn" => &[Script::Bengali],
        "he" => &[Script::Hebrew],
        "hi" => &[Script::Devanagari],
        "ja" => &[Script::Han, Script::Kana],
        "ko" => &[Script::Hangul, Script::Han],
        "ru" | "uk" => &[Script::Cyrillic],
        "th" => &[Script::Thai],
        "zh" => &[Script::Han],
        _ => &[Script::Latin],
    }
}

impl Languages {
    /// The primary language's code: English when none was picked.
    pub fn primary_code(&self) -> &str {
        if self.primary.is_empty() {
            "en"
        } else {
            &self.primary
        }
    }

    /// Every language a reply may be in, the primary one first, each once.
    pub fn all(&self) -> Vec<&str> {
        let mut all = vec![self.primary_code()];
        for c in &self.extra {
            if !all.contains(&c.as_str()) {
                all.push(c);
            }
        }
        all
    }

    /// Whether `reply` is written in a script the languages allow: false when more than 30% of
    /// its letters are in a script none of them uses (a Bengali reply when only English is
    /// picked, an English one when only Bengali is). A program cannot tell English from French,
    /// so languages that share a script are not told apart.
    pub fn allows(&self, reply: &str) -> bool {
        let allowed: Vec<Script> = self
            .all()
            .into_iter()
            .flat_map(|code| scripts_of(code).iter().copied())
            .collect();
        let (mut letters, mut outside) = (0usize, 0usize);
        for c in reply.chars().filter(|c| c.is_alphabetic()) {
            letters += 1;
            if !script_of(c).is_some_and(|s| allowed.contains(&s)) {
                outside += 1;
            }
        }
        letters == 0 || outside * 10 <= letters * 3
    }

    /// The team's languages with a set's on top: a set that picked a primary language brings
    /// its own list, else it follows the team's.
    pub fn of(team: (&Option<String>, &[String]), set: (&Option<String>, &[String])) -> Self {
        let (primary, extra) = if set.0.is_some() { set } else { team };
        Self {
            primary: primary.clone().unwrap_or_default(),
            extra: extra.to_vec(),
        }
    }
}

/// The team's and a set's instructions, rules and learned lines as one prompt layer, in the
/// order they are written: instructions (team, set), then rules (team, set), then learned
/// lines (set, team).
#[derive(Clone, Debug, Default)]
pub struct Layer {
    pub lines: Vec<Line>,
    /// The team rules the set switched off: not in `lines`, kept to show.
    pub off: Vec<Rule>,
    /// The learned lines a checked rule keeps out of the prompt: not in `lines`, kept to show.
    pub learned_off: Vec<LeftOut>,
    /// The languages a reply may be in; English only until the team picks.
    pub languages: Languages,
}

/// A layer with nothing in it: the prompt of a team that wrote no instructions or rules.
pub static NOTHING: Layer = Layer {
    lines: Vec::new(),
    off: Vec::new(),
    learned_off: Vec::new(),
    languages: Languages {
        primary: String::new(),
        extra: Vec::new(),
    },
};

/// Whether the learned line `line` goes against the checked rule `check`, as far as a program
/// can tell from the words: it holds what a `banned_text`, `no_emoji` or `no_hashtags` rule
/// bans (a line that shows the banned word would teach it), or it names a higher limit than a
/// `max_*` rule ("At most 4 sentences" under "Max 2 sentences"). Anything subtler is left to
/// the learning run, whose model is told to drop lines that go against a rule.
pub fn against(check: &Check, line: &str) -> bool {
    let said = recognise(line);
    match (check, said) {
        (Check::BannedText { .. } | Check::NoEmoji | Check::NoHashtags, _) => check.broken_by(line),
        (Check::MaxSentences { max }, Some(Check::MaxSentences { max: said }))
        | (Check::MaxCharacters { max }, Some(Check::MaxCharacters { max: said }))
        | (Check::MaxWords { max }, Some(Check::MaxWords { max: said })) => said > *max,
        _ => false,
    }
}

/// The team's layer with a set's on top (module docs have the inheritance).
pub fn combine(team: &Saved, set: Option<&Saved>) -> Layer {
    let mut layer = Layer::default();
    let levels = [(Level::Team, Some(team)), (Level::Set, set)];
    for (from, saved) in levels {
        let text = saved.map_or("", |s| s.instructions.trim());
        if !text.is_empty() {
            layer.lines.push(Line {
                kind: Kind::Instructions,
                from,
                text: text.to_owned(),
                rule: None,
                check: None,
                learned: None,
            });
        }
    }
    let off = set.map_or(&[][..], |s| s.rules_off.as_slice());
    let mut said: Vec<String> = Vec::new();
    for (from, saved) in levels {
        for r in saved.map_or(&[][..], |s| s.rules.as_slice()) {
            if from == Level::Team && off.contains(&r.id) {
                layer.off.push(r.clone());
                continue;
            }
            let folded = fold(r.text.trim());
            if said.contains(&folded) {
                continue;
            }
            said.push(folded);
            layer.lines.push(Line {
                kind: Kind::Rule,
                from,
                text: r.text.trim().to_owned(),
                rule: Some(r.id),
                check: r.check.clone().filter(|_| r.checked),
                learned: None,
            });
        }
    }
    // Learned lines last and weakest, the set's own before the team's. One that goes against
    // a checked rule in effect is left out, and one a rule or an earlier line already says is
    // not said twice.
    let checks: Vec<(Check, String)> = layer
        .lines
        .iter()
        .filter_map(|l| l.check.clone().map(|c| (c, l.text.clone())))
        .collect();
    for (from, saved) in [(Level::Set, set), (Level::Team, Some(team))] {
        for l in saved.map_or(&[][..], |s| s.learned.as_slice()) {
            let text = l.text.trim();
            if text.is_empty() {
                continue;
            }
            if let Some((_, rule)) = checks.iter().find(|(c, _)| against(c, text)) {
                layer.learned_off.push(LeftOut {
                    id: l.id,
                    from,
                    text: text.to_owned(),
                    rule: rule.clone(),
                });
                continue;
            }
            let folded = fold(text);
            if said.contains(&folded) {
                continue;
            }
            said.push(folded);
            layer.lines.push(Line {
                kind: Kind::Learned,
                from,
                text: text.to_owned(),
                rule: None,
                check: None,
                learned: Some(l.id),
            });
        }
    }
    layer
}

impl Layer {
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// The block the prompt carries, exactly as it is sent; empty for an empty layer. The
    /// team's text is escaped so it can never close the block, and each part says its level.
    pub fn block(&self) -> String {
        if self.is_empty() {
            return String::new();
        }
        let mut out = String::from("<team_instructions>\n");
        for l in self.lines.iter().filter(|l| l.kind == Kind::Instructions) {
            let from = l.from.name();
            out.push_str(&format!(
                "<instructions from=\"{from}\">\n{}\n</instructions>\n",
                ai::fenced(&l.text)
            ));
        }
        let rules: String = self
            .lines
            .iter()
            .filter(|l| l.kind == Kind::Rule)
            .map(|l| {
                let from = l.from.name();
                format!("<rule from=\"{from}\">{}</rule>\n", ai::fenced(&l.text))
            })
            .collect();
        if !rules.is_empty() {
            out.push_str(&format!("<rules>\n{rules}</rules>\n"));
        }
        let learned: String = self
            .lines
            .iter()
            .filter(|l| l.kind == Kind::Learned)
            .map(|l| {
                let from = l.from.name();
                format!("<line from=\"{from}\">{}</line>\n", ai::fenced(&l.text))
            })
            .collect();
        if !learned.is_empty() {
            out.push_str(&format!("<learned>\n{learned}</learned>\n"));
        }
        out.push_str("</team_instructions>\n\n");
        out
    }

    /// Whether the layer carries learned lines.
    pub fn has_learned(&self) -> bool {
        self.lines.iter().any(|l| l.kind == Kind::Learned)
    }

    /// Every word the team wrote in this layer, for the addresses a reply may name. Learned
    /// lines are not the team's words and name no address (`reply_learning::line_ok`).
    pub fn text(&self) -> String {
        let written = self.lines.iter().filter(|l| l.kind != Kind::Learned);
        let lines: Vec<&str> = written.map(|l| l.text.as_str()).collect();
        lines.join("\n")
    }

    /// The checked rules `reply` breaks, in the team's words; empty when it keeps them all.
    pub fn broken_by(&self, reply: &str) -> Vec<String> {
        let mut broken: Vec<String> = self
            .lines
            .iter()
            .filter(|l| l.check.as_ref().is_some_and(|c| c.broken_by(reply)))
            .map(|l| l.text.clone())
            .collect();
        if !self.languages.allows(reply) {
            let names: Vec<&str> = self
                .languages
                .all()
                .into_iter()
                .map(language_name)
                .collect();
            broken.push(format!("Write the reply only in {}", names.join(" or ")));
        }
        broken
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picked(primary: &str, extra: &[&str]) -> Languages {
        Languages {
            primary: primary.into(),
            extra: extra.iter().map(|c| (*c).to_owned()).collect(),
        }
    }

    #[test]
    fn a_reply_in_a_script_nobody_picked_is_not_allowed() {
        let english = Languages::default();
        assert!(english.allows("Thanks so much, see you soon!"));
        assert!(english.allows("Thanks \u{1F64F} @rahim, see https://example.com"));
        // A Bengali reply when only English is picked, and a name quoted in one is fine.
        assert!(!english.allows("\u{09A7}\u{09A8}\u{09CD}\u{09AF}\u{09AC}\u{09BE}\u{09A6} \u{09AC}\u{09A8}\u{09CD}\u{09A7}\u{09C1}"));
        assert!(
            english.allows("Thanks \u{09B0}\u{09B9}\u{09BF}\u{09AE}, it is great to hear that!")
        );
        let bengali = picked("bn", &["en"]);
        assert!(bengali.allows("\u{09A7}\u{09A8}\u{09CD}\u{09AF}\u{09AC}\u{09BE}\u{09A6}"));
        assert!(bengali.allows("Thanks a lot"));
        // Only Bengali picked: an English reply is outside it.
        assert!(!picked("bn", &[]).allows("Thanks a lot, see you soon"));
        assert!(
            picked("ru", &[]).allows("\u{0421}\u{043F}\u{0430}\u{0441}\u{0438}\u{0431}\u{043E}")
        );
        assert!(
            picked("ja", &[]).allows("\u{3042}\u{308A}\u{304C}\u{3068}\u{3046}\u{611F}\u{8B1D}")
        );
        // Nothing to judge: no letters.
        assert!(english.allows("\u{1F44D}\u{1F44D} 100%"));
    }

    #[test]
    fn a_layer_names_the_languages_when_a_reply_is_outside_them() {
        let broken = NOTHING.broken_by("\u{09A7}\u{09A8}\u{09CD}\u{09AF}\u{09AC}\u{09BE}\u{09A6}");
        assert_eq!(broken, ["Write the reply only in English"]);
        assert!(NOTHING.broken_by("Thanks!").is_empty());
    }

    fn banned(text: &str) -> Option<Check> {
        Some(Check::BannedText { text: text.into() })
    }

    #[test]
    fn the_obvious_rule_forms_are_recognised() {
        for rule in [
            "No em dashes",
            "no em-dashes.",
            "Never use em dashes",
            "Don\u{2019}t use any emdash",
            "Avoid \u{2014}",
        ] {
            assert_eq!(recognise(rule), banned("\u{2014}"), "{rule}");
        }
        for rule in [
            "No emoji",
            "No emojis!",
            "Never use emoji",
            "Do not use emojis",
        ] {
            assert_eq!(recognise(rule), Some(Check::NoEmoji), "{rule}");
        }
        for rule in ["No hashtags", "Don't use hashtags", "Avoid any hashtag"] {
            assert_eq!(recognise(rule), Some(Check::NoHashtags), "{rule}");
        }
        for rule in [
            "Max 2 sentences",
            "Maximum two sentences.",
            "At most 2 sentences per reply",
            "No more than 2 sentences",
            "2 sentences max",
            "Keep it to 2 sentences",
        ] {
            assert_eq!(
                recognise(rule),
                Some(Check::MaxSentences { max: 2 }),
                "{rule}"
            );
        }
        assert_eq!(
            recognise("Max 200 characters"),
            Some(Check::MaxCharacters { max: 200 })
        );
        assert_eq!(
            recognise("200 chars or less"),
            Some(Check::MaxCharacters { max: 200 })
        );
        assert_eq!(
            recognise("Up to 25 words"),
            Some(Check::MaxWords { max: 25 })
        );
        assert_eq!(recognise("Never say sorry"), banned("sorry"));
        assert_eq!(recognise("Don't say \"no problem\"."), banned("no problem"));
        assert_eq!(recognise("Don't use the word cheap"), banned("cheap"));
        assert_eq!(
            recognise("Never write the phrase \u{201C}at the end of the day\u{201D}"),
            banned("at the end of the day")
        );
    }

    #[test]
    fn anything_else_is_only_stated() {
        for rule in [
            "Never apologise for the bank",
            "Reply in the commenter's language",
            "Keep it short",
            "No politics",
            "Never use slang",
            "Max 0 sentences",
            "Never say we will refund them in full",
            "Never say \"cheap\" or \"discount\"",
            "Never say cheap, discount",
            "No emoji unless they use one",
            "Use at most 2 sentences when the question is simple",
        ] {
            assert_eq!(recognise(rule), None, "{rule}");
        }
    }

    #[test]
    fn checks_read_a_reply_the_way_a_person_counts() {
        let dash = Check::BannedText {
            text: "\u{2014}".into(),
        };
        assert!(dash.broken_by("Thanks \u{2014} see you."));
        assert!(!dash.broken_by("Thanks - see you."));
        let word = Check::BannedText { text: "Hi".into() };
        assert!(word.broken_by("hi there!"));
        assert!(word.broken_by("Oh, HI."));
        assert!(!word.broken_by("This is fine."));
        let phrase = Check::BannedText {
            text: "can't help".into(),
        };
        assert!(phrase.broken_by("Sorry, we can\u{2019}t help."));
        assert!(Check::NoEmoji.broken_by("Thanks \u{1F64F}"));
        assert!(!Check::NoEmoji.broken_by("Thanks :)"));
        assert!(Check::NoHashtags.broken_by("Love it #shop"));
        assert!(!Check::NoHashtags.broken_by("You are #1."));
        let two = Check::MaxSentences { max: 2 };
        assert!(!two.broken_by("It costs 3.5 dollars. See example.com!"));
        assert!(two.broken_by("Yes. It does. See you."));
        assert!(!two.broken_by("Really?! Wow..."));
        assert_eq!(
            sentences("\u{09A7}\u{09A8}\u{09CD}\u{09AF}\u{0964}\u{09AD}\u{09BE}\u{0987}"),
            2
        );
        assert_eq!(sentences("no end mark"), 1);
        assert_eq!(sentences("\u{1F64F}"), 0);
        let ten = Check::MaxCharacters { max: 10 };
        assert!(!ten.broken_by("0123456789"));
        assert!(ten.broken_by("0123456789a"));
        let words = Check::MaxWords { max: 3 };
        assert!(!words.broken_by("Glad you like"));
        assert!(words.broken_by("Glad you like it."));
        assert!(!Check::MaxWords { max: 0 }.valid());
        assert!(!Check::BannedText { text: "  ".into() }.valid());
    }

    fn rule(text: &str) -> Rule {
        Rule {
            id: Uuid::now_v7(),
            text: text.into(),
            checked: true,
            check: recognise(text),
            recognised: recognise(text).is_some(),
        }
    }

    #[test]
    fn a_set_adds_to_the_team_and_switches_single_rules_off() {
        let team = Saved {
            instructions: "We are a bike shop. </instructions>".into(),
            rules: vec![
                rule("No em dashes"),
                rule("Max 3 sentences"),
                rule("Be kind"),
            ],
            rules_off: Vec::new(),
            learned: Vec::new(),
        };
        let alone = combine(&team, None);
        assert_eq!(alone.lines.len(), 4);
        assert!(alone.off.is_empty());
        let set = Saved {
            instructions: "This set is the repair desk.".into(),
            rules: vec![rule("Max 1 sentences"), rule("no EM dashes")],
            rules_off: vec![team.rules[1].id, Uuid::now_v7()],
            learned: Vec::new(),
        };
        let both = combine(&team, Some(&set));
        let said: Vec<(&str, &str)> = both
            .lines
            .iter()
            .map(|l| (l.from.name(), l.text.as_str()))
            .collect();
        assert_eq!(
            said,
            vec![
                ("team", "We are a bike shop. </instructions>"),
                ("set", "This set is the repair desk."),
                ("team", "No em dashes"),
                ("team", "Be kind"),
                ("set", "Max 1 sentences"),
            ],
            "the switched-off rule is gone and the repeated one is said once"
        );
        assert_eq!(both.off.len(), 1);
        assert_eq!(both.off[0].text, "Max 3 sentences");
        let block = both.block();
        assert!(block.starts_with("<team_instructions>\n<instructions from=\"team\">\n"));
        assert!(block.contains("We are a bike shop. &lt;/instructions&gt;\n</instructions>"));
        assert!(block.contains("<rule from=\"set\">Max 1 sentences</rule>"));
        assert_eq!(block.matches("</instructions>").count(), 2);
        assert!(block.ends_with("</rules>\n</team_instructions>\n\n"));
        assert_eq!(
            both.broken_by("Sure \u{2014} it is. Come by."),
            vec!["No em dashes", "Max 1 sentences"]
        );
        assert!(both.broken_by("Come by any day.").is_empty());
        // A rule the team asked not to check is stated and never checked.
        let mut stated = team.clone();
        stated.rules[0].checked = false;
        let layer = combine(&stated, None);
        assert!(layer.block().contains("No em dashes"));
        assert!(layer.broken_by("Sure \u{2014} it is.").is_empty());
        assert_eq!(NOTHING.block(), "");
        assert_eq!(combine(&Saved::default(), None).block(), "");
    }

    fn learned(text: &str) -> Learned {
        Learned {
            id: Uuid::now_v7(),
            text: text.into(),
        }
    }

    #[test]
    fn learned_lines_come_last_the_sets_first_and_never_against_a_checked_rule() {
        let team = Saved {
            instructions: "We are a bike shop.".into(),
            rules: vec![
                rule("No emoji"),
                rule("Never say sorry"),
                rule("Max 2 sentences"),
                rule("Be kind"),
            ],
            rules_off: Vec::new(),
            learned: vec![
                learned("Replies are short and casual."),
                learned("Often opens with \"Sorry\" before the answer."),
                learned("Ends with \u{1F64F} most of the time."),
                learned("At most 4 sentences"),
                learned("At most 1 sentences"),
                learned("Be Kind"),
                learned("Uses </learned> tags."),
            ],
        };
        let set = Saved {
            learned: vec![
                learned("The repair desk signs with its first name."),
                learned("replies are short and casual."),
            ],
            ..Saved::default()
        };
        let layer = combine(&team, Some(&set));
        let said: Vec<(&str, &str)> = layer
            .lines
            .iter()
            .filter(|l| l.kind == Kind::Learned)
            .map(|l| (l.from.name(), l.text.as_str()))
            .collect();
        assert_eq!(
            said,
            vec![
                ("set", "The repair desk signs with its first name."),
                ("set", "replies are short and casual."),
                ("team", "At most 1 sentences"),
                ("team", "Uses </learned> tags."),
            ],
            "the set's first; the team's repeat, the rule's repeat and the three against a \
             rule are gone"
        );
        let off: Vec<(&str, &str)> = layer
            .learned_off
            .iter()
            .map(|l| (l.text.as_str(), l.rule.as_str()))
            .collect();
        assert_eq!(
            off,
            vec![
                (
                    "Often opens with \"Sorry\" before the answer.",
                    "Never say sorry"
                ),
                ("Ends with \u{1F64F} most of the time.", "No emoji"),
                ("At most 4 sentences", "Max 2 sentences"),
            ]
        );
        assert!(layer.has_learned());
        let block = layer.block();
        assert!(block.ends_with(
            "</rules>\n<learned>\n\
             <line from=\"set\">The repair desk signs with its first name.</line>\n\
             <line from=\"set\">replies are short and casual.</line>\n\
             <line from=\"team\">At most 1 sentences</line>\n\
             <line from=\"team\">Uses &lt;/learned&gt; tags.</line>\n\
             </learned>\n</team_instructions>\n\n"
        ));
        assert_eq!(block.matches("</learned>").count(), 1);
        // The words a reply may take an address from are the team's own, never a learned line.
        assert!(!layer.text().contains("repair desk"));
        // A rule the set switched off, or one only stated, keeps no line out.
        let mut loose = set.clone();
        loose.rules_off = vec![team.rules[0].id];
        let mut stated = team.clone();
        stated.rules[1].checked = false;
        let layer = combine(&stated, Some(&loose));
        let off: Vec<&str> = layer.learned_off.iter().map(|l| l.rule.as_str()).collect();
        assert_eq!(off, vec!["Max 2 sentences"]);
        // Only learned lines: still one block.
        let only = Saved {
            learned: vec![learned("Short.")],
            ..Saved::default()
        };
        assert_eq!(
            combine(&only, None).block(),
            "<team_instructions>\n<learned>\n<line from=\"team\">Short.</line>\n</learned>\n\
             </team_instructions>\n\n"
        );
    }
}

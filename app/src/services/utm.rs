//! UTM tags on the links of a post (`socialreins_core::utm` rewrites them). A team has a
//! template (`teams.utm`, off unless it says `on`) and a post may carry its own (`posts.utm`),
//! whose fields win. Tagging happens at publish time, per network, and never fails a post: text
//! the tags would push over the network's limit goes out as written.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use socialreins_core::{
    post,
    utm::{self, Params},
};
use utoipa::ToSchema;

/// A UTM template, a team's or a post's own. Every field is optional.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema, JsonSchema)]
pub struct Template {
    /// Tag the links of the post. A post's `on` wins over its team's; absent means the team's
    /// (off when the team has no template).
    pub on: Option<bool>,
    /// `utm_source`. Absent: the network's name (`x`, `linkedin`, ...), so each network tags
    /// its own.
    pub source: Option<String>,
    /// `utm_medium`. Absent: `social`.
    pub medium: Option<String>,
    /// `utm_campaign`. Absent: the name of the post's list, else none.
    pub campaign: Option<String>,
}

impl Template {
    /// The template as it is saved: each value lower case with dashes (`utm::slug`), a blank
    /// one gone. `Err` names the first field with text that no tag can carry.
    pub fn normal(&self) -> Result<Self, &'static str> {
        let one = |v: &Option<String>, name| match v.as_deref().map(str::trim) {
            None | Some("") => Ok(None),
            Some(v) => utm::slug(v).map(Some).ok_or(name),
        };
        Ok(Self {
            on: self.on,
            source: one(&self.source, "source")?,
            medium: one(&self.medium, "medium")?,
            campaign: one(&self.campaign, "campaign")?,
        })
    }

    /// A template stored in a row; an unreadable one counts as none.
    pub fn stored(v: Option<&serde_json::Value>) -> Option<Self> {
        v.and_then(|v| serde_json::from_value(v.clone()).ok())
    }
}

/// What a post is saved with: its own fields over its team's, and `on` settled, so a team
/// that later turns tags on, off or changes its campaign never changes a post already made.
pub fn snapshot(team: Option<&Template>, post: Option<&Template>) -> Template {
    let pick = |f: fn(&Template) -> Option<&String>| {
        post.and_then(f).or_else(|| team.and_then(f)).cloned()
    };
    Template {
        on: Some(
            post.and_then(|p| p.on)
                .or_else(|| team.and_then(|t| t.on))
                .unwrap_or(false),
        ),
        source: pick(|t| t.source.as_ref()),
        medium: pick(|t| t.medium.as_ref()),
        campaign: pick(|t| t.campaign.as_ref()),
    }
}

/// The tags for a post on `platform`, or `None` when its links stay as written: the post's
/// own template over the team's, `list` (the post's list name) the campaign of last resort.
pub fn params(
    team: Option<&Template>,
    post: Option<&Template>,
    platform: &str,
    list: Option<&str>,
) -> Option<Params> {
    // A post that says `on` either way carries its own whole template (`snapshot`): the team's
    // is read only for a post made before the team's template, or by an old brain.
    let team = team.filter(|_| post.and_then(|p| p.on).is_none());
    let pick = |f: fn(&Template) -> Option<&String>| post.and_then(f).or_else(|| team.and_then(f));
    let on = post.and_then(|p| p.on).or_else(|| team.and_then(|t| t.on));
    on.unwrap_or(false).then(|| Params {
        source: pick(|t| t.source.as_ref())
            .cloned()
            .unwrap_or_else(|| platform.to_owned()),
        medium: pick(|t| t.medium.as_ref())
            .cloned()
            .unwrap_or_else(|| "social".to_owned()),
        campaign: pick(|t| t.campaign.as_ref())
            .cloned()
            .or_else(|| list.and_then(utm::slug)),
    })
}

/// `text` tagged for `platform`; `text` itself when tagging changes nothing or would take it
/// over the network's length limit.
pub fn tagged(platform: &str, text: &str, p: &Params) -> String {
    let tagged = utm::tag(text, p);
    let over = |t: &str| {
        post::check(platform, t, &[])
            .iter()
            .any(|x| x.invalid == post::Invalid::TooLong)
    };
    if tagged == text || over(&tagged) {
        text.to_owned()
    } else {
        tagged
    }
}

/// A first comment, tagged the same way, within its own limit.
pub fn tagged_comment(platform: &str, text: &str, p: &Params) -> String {
    let tagged = utm::tag(text, p);
    match post::check_first_comment(platform, Some(&tagged)) {
        None => tagged,
        Some(_) => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(on: Option<bool>, campaign: Option<&str>) -> Template {
        Template {
            on,
            campaign: campaign.map(Into::into),
            ..Default::default()
        }
    }

    #[test]
    fn off_unless_the_team_or_the_post_says_on() {
        assert!(params(None, None, "x", None).is_none());
        assert!(params(Some(&t(None, Some("a"))), None, "x", None).is_none());
        assert!(params(Some(&t(Some(true), None)), None, "x", None).is_some());
        assert!(params(None, Some(&t(Some(true), None)), "x", None).is_some());
    }

    #[test]
    fn a_snapshot_settles_on_and_ignores_the_team_afterwards() {
        let team = t(Some(true), Some("spring"));
        let own = snapshot(Some(&team), None);
        assert_eq!(own.on, Some(true));
        assert_eq!(own.campaign.as_deref(), Some("spring"));
        // The team turns tags off and renames its campaign: the post keeps what it was made with.
        let later = t(Some(false), Some("autumn"));
        let p = params(Some(&later), Some(&own), "x", None).unwrap();
        assert_eq!(p.campaign.as_deref(), Some("spring"));
        // Made while the team had no tags: it stays untagged when the team turns them on.
        let none = snapshot(None, None);
        assert_eq!(none.on, Some(false));
        assert!(params(Some(&t(Some(true), Some("x"))), Some(&none), "x", None).is_none());
        // The post's own fields win over the team's.
        let mine = snapshot(Some(&team), Some(&t(None, Some("summer"))));
        assert_eq!(mine.campaign.as_deref(), Some("summer"));
    }

    #[test]
    fn a_post_can_turn_a_teams_tags_off_and_override_a_field() {
        let team = t(Some(true), Some("spring"));
        assert!(params(Some(&team), Some(&t(Some(false), None)), "x", None).is_none());
        let p = params(Some(&team), Some(&t(None, Some("summer"))), "x", None).unwrap();
        assert_eq!(p.campaign.as_deref(), Some("summer"));
        let p = params(Some(&team), None, "linkedin", Some("Ignored List")).unwrap();
        assert_eq!(
            (p.source.as_str(), p.medium.as_str(), p.campaign.as_deref()),
            ("linkedin", "social", Some("spring"))
        );
    }

    #[test]
    fn the_list_names_the_campaign_when_nothing_else_does() {
        let p = params(Some(&t(Some(true), None)), None, "x", Some("Launch Week!")).unwrap();
        assert_eq!(p.campaign.as_deref(), Some("launch-week"));
        assert!(params(Some(&t(Some(true), None)), None, "x", None)
            .unwrap()
            .campaign
            .is_none());
    }

    #[test]
    fn normal_slugs_values_and_refuses_what_no_tag_can_carry() {
        let n = Template {
            on: Some(true),
            source: Some(" Newsletter ".into()),
            medium: Some(String::new()),
            campaign: Some("Spring Launch".into()),
        }
        .normal()
        .unwrap();
        assert_eq!(n.source.as_deref(), Some("newsletter"));
        assert_eq!(n.medium, None);
        assert_eq!(n.campaign.as_deref(), Some("spring-launch"));
        let bad = Template {
            campaign: Some("!!!".into()),
            ..Default::default()
        };
        assert_eq!(bad.normal(), Err("campaign"));
    }

    #[test]
    fn tags_that_would_pass_a_networks_limit_are_not_added() {
        let p = Params {
            source: "bluesky".into(),
            medium: "social".into(),
            campaign: Some("spring-launch".into()),
        };
        // 270 characters fit Bluesky's 300; the tags (about 60) do not.
        let text = format!("{} https://example.com/a", "a".repeat(270));
        assert_eq!(tagged("bluesky", &text, &p), text);
        assert!(tagged("linkedin", &text, &p).contains("utm_source=bluesky"));
        // X counts every link as 23, so the same text is tagged there (and it fits).
        let short = format!("{} https://example.com/a", "a".repeat(250));
        assert!(tagged("x", &short, &p).contains("utm_source="));
        assert_eq!(tagged("bluesky", "hello", &p), "hello");
    }
}

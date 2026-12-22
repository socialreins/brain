//! Short links with click counts (`socialreins_core::short` does the
//! rewriting). A team has a switch (`teams.short_links`, off by default) and every post carries
//! its own setting, settled when it is saved (`posts.short_links`; null is off), so a team that
//! turns the switch on never changes a post it already made. At publish time, after the UTM
//! tags, each `http(s)` link of the body, the thread parts and the first comment becomes
//! `<SHORT_LINK_BASE>/l/<code>`: one code per post and link (`short_links`, a post is one
//! network's), kept, so a retry sends the same codes. The stored text is never changed, and a
//! post without the setting goes through none of this.

use std::{borrow::Cow, collections::HashMap};

use crate::database::{ConnectionTrait, DbBackend, DbErr, Statement, Value};
use socialreins_core::{
    post, short,
    utm::{self, Params},
};
use uuid::Uuid;

use crate::models::Post;

/// The request header in which the web app hands on the `User-Agent` of the visitor it is
/// redirecting, so a click can be told from a crawler or a link preview. Never stored.
pub const VISITOR_AGENT: &str = "x-visitor-user-agent";

/// Times a new code is drawn again when the one before it is taken, before giving up.
const DRAWS: usize = 5;

fn sql(text: &str, values: Vec<Value>) -> Statement {
    Statement::from_sql_and_values(DbBackend::Postgres, text, values)
}

fn too_long(platform: &str, text: &str) -> bool {
    post::check(platform, text, &[])
        .iter()
        .any(|p| p.invalid == post::Invalid::TooLong)
}

/// One text of a post as it is about to go out: with its UTM tags, and whether its links are
/// then swapped for short links (`sent`).
pub struct Planned {
    text: String,
    short: bool,
}

impl Planned {
    /// The links that need a code.
    fn targets(&self, base: &str) -> Vec<String> {
        if self.short {
            short::targets(&self.text, base)
        } else {
            Vec::new()
        }
    }

    /// The text the network gets: its links swapped for the short links of `codes`.
    pub fn sent(&self, base: &str, codes: &HashMap<String, String>) -> String {
        if self.short {
            short::replace(&self.text, base, |url| codes.get(url).cloned())
        } else {
            self.text.clone()
        }
    }
}

fn plan(
    text: &str,
    tags: Option<&Params>,
    base: Option<&str>,
    fits: impl Fn(&str) -> bool,
    as_before: impl FnOnce() -> String,
) -> Planned {
    if let Some(base) = base {
        // A short link is as long whatever it points at, so the tags cost the text nothing
        // here and are not weighed against the limit the way `utm::tagged` weighs them.
        let full = tags.map_or_else(|| text.to_owned(), |t| utm::tag(text, t));
        let sized = short::sized(&full, base);
        if sized != full && fits(&sized) {
            return Planned {
                text: full,
                short: true,
            };
        }
    }
    Planned {
        text: as_before(),
        short: false,
    }
}

/// A body or thread part for `platform`. Without `base` (short links off for the post) it is
/// exactly what went out before short links existed: `utm::tagged`, or `text` itself. With it,
/// the links are swapped when the result fits the network's limit; text that fits as written
/// but not with short links (a short link can be longer than the link) goes out as before.
pub fn body(platform: &str, text: &str, tags: Option<&Params>, base: Option<&str>) -> Planned {
    plan(
        text,
        tags,
        base,
        |t| !too_long(platform, t),
        || match tags {
            Some(t) => crate::services::utm::tagged(platform, text, t),
            None => text.to_owned(),
        },
    )
}

/// A first comment, the same way within its own limit.
pub fn comment(platform: &str, text: &str, tags: Option<&Params>, base: Option<&str>) -> Planned {
    plan(
        text,
        tags,
        base,
        |t| post::check_first_comment(platform, Some(t)).is_none(),
        || match tags {
            Some(t) => crate::services::utm::tagged_comment(platform, text, t),
            None => text.to_owned(),
        },
    )
}

/// `text` as a save measures it: with short links in place of its links when the post has
/// them on (`base`), the text as written is over the network's limit and the shortened one is
/// not, since that is then what goes out; else as written, so every other answer is the one a
/// post without short links gets.
pub fn measured<'a>(platform: &str, text: &'a str, base: Option<&str>) -> Cow<'a, str> {
    let Some(base) = base.filter(|_| too_long(platform, text)) else {
        return Cow::Borrowed(text);
    };
    let sized = short::sized(text, base);
    if too_long(platform, &sized) {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(sized)
    }
}

/// `measured`, for a first comment and its own limit.
pub fn measured_comment<'a>(platform: &str, text: &'a str, base: Option<&str>) -> Cow<'a, str> {
    let over = |t: &str| post::check_first_comment(platform, Some(t)).is_some();
    let Some(base) = base.filter(|_| over(text)) else {
        return Cow::Borrowed(text);
    };
    let sized = short::sized(text, base);
    if over(&sized) {
        Cow::Borrowed(text)
    } else {
        Cow::Owned(sized)
    }
}

/// The codes of the links `texts` need for `post`: the ones the post already has (a retry, a
/// second account of the network, a re-publish) and a new one for each link it has none for.
/// Nothing is asked of the database when no text has a link to shorten.
pub async fn codes(
    db: &impl ConnectionTrait,
    post: &Post,
    base: &str,
    texts: &[&Planned],
) -> Result<HashMap<String, String>, DbErr> {
    let mut wanted: Vec<String> = Vec::new();
    for url in texts.iter().flat_map(|t| t.targets(base)) {
        if !wanted.contains(&url) {
            wanted.push(url);
        }
    }
    if wanted.is_empty() {
        return Ok(HashMap::new());
    }
    let mut known = known(db, post.id).await?;
    wanted.retain(|url| !known.contains_key(url));
    for url in wanted {
        let code = mint(db, post, &url).await?;
        known.insert(url, code);
    }
    Ok(known)
}

/// The codes `post` already has, by link. Makes none.
pub async fn known(
    db: &impl ConnectionTrait,
    post: Uuid,
) -> Result<HashMap<String, String>, DbErr> {
    let rows = db
        .query_all_raw(sql(
            "SELECT url, code FROM short_links WHERE post_id = $1",
            vec![post.into()],
        ))
        .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("", "url")?, r.try_get("", "code")?)))
        .collect()
}

/// The code of `url` for `post`, made now unless another target of the post made it a moment
/// ago. A code that is taken, or was a deleted link's (`short_link_tombstones`), is drawn again.
async fn mint(db: &impl ConnectionTrait, post: &Post, url: &str) -> Result<String, DbErr> {
    // Either unique index may refuse the row: the code's, or the post and link's.
    let insert = "INSERT INTO short_links (id, code, team_id, post_id, platform, url) \
        SELECT $1, $2, $3, $4, $5, $6 \
        WHERE NOT EXISTS (SELECT 1 FROM short_link_tombstones WHERE code = $2) \
        ON CONFLICT DO NOTHING RETURNING code";
    let find =
        "SELECT code FROM short_links WHERE post_id = $1 AND md5(url) = md5($2) AND url = $2";
    for _ in 0..DRAWS {
        let made = db
            .query_one_raw(sql(
                insert,
                vec![
                    Uuid::now_v7().into(),
                    short::code().into(),
                    post.team_id.into(),
                    post.id.into(),
                    post.platform.clone().into(),
                    url.into(),
                ],
            ))
            .await?;
        if let Some(r) = made {
            return r.try_get("", "code");
        }
        let there = db
            .query_one_raw(sql(find, vec![post.id.into(), url.into()]))
            .await?;
        if let Some(r) = there {
            return r.try_get("", "code");
        }
    }
    Err(DbErr::Custom("no free short link code".into()))
}

/// Clicks on the short links of each post in `ids`, all days together. A post with no short
/// link has no entry, which a reader shows as "no number", not as 0.
pub async fn clicks_of(
    db: &impl ConnectionTrait,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, i64>, DbErr> {
    let mut map = HashMap::new();
    if ids.is_empty() {
        return Ok(map);
    }
    let rows = db
        .query_all_raw(sql(
            "SELECT l.post_id, COALESCE(sum(c.clicks), 0)::bigint AS clicks FROM short_links l \
             LEFT JOIN short_link_clicks c ON c.link_id = l.id \
             WHERE l.post_id = ANY($1) GROUP BY l.post_id",
            vec![ids.to_vec().into()],
        ))
        .await?;
    for r in rows {
        map.insert(r.try_get("", "post_id")?, r.try_get("", "clicks")?);
    }
    Ok(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "https://sr.example";

    fn tags() -> Params {
        Params {
            source: "bluesky".into(),
            medium: "social".into(),
            campaign: Some("spring-launch".into()),
        }
    }

    fn codes(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(u, c)| ((*u).to_owned(), (*c).to_owned()))
            .collect()
    }

    #[test]
    fn without_the_setting_the_text_is_what_went_out_before() {
        let t = tags();
        let none = HashMap::new();
        for platform in [
            "bluesky",
            "threads",
            "linkedin",
            "facebook",
            "instagram",
            "youtube",
            "x",
            "tiktok",
            "pinterest",
            "telegram",
        ] {
            for text in [
                "",
                "no link",
                "see https://example.com/a?x=1#top, (https://two.example/b) and https://bit.ly/x.",
                "দেখুন https://example.com/a। 見て https://example.com/b。",
            ] {
                let plain = body(platform, text, None, None);
                assert_eq!(plain.sent(BASE, &none), text, "{platform}");
                assert!(plain.targets(BASE).is_empty());
                let tagged = body(platform, text, Some(&t), None);
                assert_eq!(
                    tagged.sent(BASE, &none),
                    crate::services::utm::tagged(platform, text, &t),
                    "{platform}"
                );
                assert!(tagged.targets(BASE).is_empty());
                let c = comment(platform, text, None, None);
                assert_eq!(c.sent(BASE, &none), text);
                let c = comment(platform, text, Some(&t), None);
                assert_eq!(
                    c.sent(BASE, &none),
                    crate::services::utm::tagged_comment(platform, text, &t)
                );
            }
        }
    }

    #[test]
    fn links_are_tagged_first_and_then_shortened() {
        let t = tags();
        let p = body(
            "bluesky",
            "see https://example.com/a.",
            Some(&t),
            Some(BASE),
        );
        let target =
            "https://example.com/a?utm_source=bluesky&utm_medium=social&utm_campaign=spring-launch";
        assert_eq!(p.targets(BASE), [target]);
        assert_eq!(
            p.sent(BASE, &codes(&[(target, "AbcdEfg")])),
            "see https://sr.example/l/AbcdEfg."
        );
        // Without tags the link itself is the target.
        let p = body("bluesky", "see https://example.com/a.", None, Some(BASE));
        assert_eq!(p.targets(BASE), ["https://example.com/a"]);
        // A link with no code (it cannot happen after `codes`) stays as written.
        assert_eq!(p.sent(BASE, &HashMap::new()), "see https://example.com/a.");
    }

    #[test]
    fn tags_that_only_fit_behind_a_short_link_are_kept() {
        // 270 characters and a link: the tags alone would pass Bluesky's 300, so a post
        // without short links goes out untagged. Behind a short link they cost nothing.
        let t = tags();
        let text = format!("{} https://example.com/a", "a".repeat(260));
        assert_eq!(crate::services::utm::tagged("bluesky", &text, &t), text);
        let p = body("bluesky", &text, Some(&t), Some(BASE));
        assert_eq!(p.targets(BASE).len(), 1);
        assert!(p.targets(BASE)[0].contains("utm_campaign=spring-launch"));
    }

    #[test]
    fn text_that_fits_only_with_short_links_goes_out_with_them() {
        let long = format!("https://example.com/{}", "p".repeat(200));
        let text = format!("{} {long}", "a".repeat(250));
        assert!(too_long("bluesky", &text));
        let p = body("bluesky", &text, None, Some(BASE));
        let sent = p.sent(BASE, &codes(&[(&long, "AbcdEfg")]));
        assert!(sent.ends_with(" https://sr.example/l/AbcdEfg"), "{sent}");
        assert!(!too_long("bluesky", &sent));
        // A save measures it the same way, and only when the post has short links on.
        assert!(!too_long(
            "bluesky",
            &measured("bluesky", &text, Some(BASE))
        ));
        assert_eq!(measured("bluesky", &text, None), text.as_str());
    }

    #[test]
    fn text_that_fits_as_written_but_not_shortened_goes_out_as_written() {
        // `https://e.co` is shorter than any short link: 290 characters fit, 310 would not.
        let text = format!("{} https://e.co", "a".repeat(287));
        assert!(!too_long("bluesky", &text));
        assert!(too_long("bluesky", &short::sized(&text, BASE)));
        let p = body("bluesky", &text, None, Some(BASE));
        assert!(p.targets(BASE).is_empty());
        assert_eq!(p.sent(BASE, &HashMap::new()), text);
        // X counts every link as 23, so the same text is shortened there.
        let p = body("x", "see https://e.co", None, Some(BASE));
        assert_eq!(p.targets(BASE), ["https://e.co"]);
    }

    #[test]
    fn text_over_the_limit_either_way_is_measured_as_written() {
        let text = format!("{} https://example.com/a", "a".repeat(400));
        assert_eq!(measured("bluesky", &text, Some(BASE)), text.as_str());
        // And goes out as before, for the network to refuse as before.
        let p = body("bluesky", &text, None, Some(BASE));
        assert_eq!(p.sent(BASE, &HashMap::new()), text);
    }

    #[test]
    fn a_first_comment_has_its_own_limit() {
        let long = format!("https://example.com/{}", "p".repeat(300));
        // Instagram's comment limit is far under its caption's.
        let limit = post::INSTAGRAM_COMMENT_MAX_CHARS;
        let text = format!("{} {long}", "a".repeat(limit - 100));
        assert!(post::check_first_comment("instagram", Some(&text)).is_some());
        let p = comment("instagram", &text, None, Some(BASE));
        assert_eq!(p.targets(BASE), std::slice::from_ref(&long));
        let fitted = measured_comment("instagram", &text, Some(BASE));
        assert!(post::check_first_comment("instagram", Some(&fitted)).is_none());
        assert_eq!(measured_comment("instagram", &text, None), text.as_str());
        // A network with no first comment plans nothing.
        let p = comment("bluesky", "see https://example.com/a", None, Some(BASE));
        assert!(p.targets(BASE).is_empty());
    }

    #[test]
    fn links_that_are_already_short_need_no_code() {
        let text = "https://bit.ly/x and https://sr.example/l/AbcdEfg and mailto:a@b.co";
        let p = body("linkedin", text, None, Some(BASE));
        assert!(p.targets(BASE).is_empty());
        assert_eq!(p.sent(BASE, &HashMap::new()), text);
        // With UTM tags a link under `/l/` is tagged as it always was (it may be a link in
        // bio), and still gets no code.
        let p = body("linkedin", text, Some(&tags()), Some(BASE));
        assert!(p.targets(BASE).is_empty());
        assert!(p
            .sent(BASE, &HashMap::new())
            .starts_with("https://bit.ly/x and https://sr.example/l/AbcdEfg?utm_source="));
    }
}

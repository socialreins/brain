//! UTM tags on the links of a post's text. Pure: `tag` rewrites `http(s)` links only, never
//! one that already has a `utm_` parameter, a shortener's link, or text that is not a link, and
//! keeps the fragment. What a tag costs a network's limit is the caller's check (`post::check`).

use crate::post::links;

/// The longest value of one tag, after `slug`.
pub const MAX_VALUE: usize = 100;

/// What goes into the tags; `campaign` is left out of a link when `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Params {
    pub source: String,
    pub medium: String,
    pub campaign: Option<String>,
}

/// Hosts whose links are redirects to somewhere else: a parameter added to one is dropped, or
/// breaks the link, so they are left alone (a subdomain of one counts too).
const SHORTENERS: &[&str] = &[
    "bit.ly",
    "t.co",
    "tinyurl.com",
    "ow.ly",
    "buff.ly",
    "lnkd.in",
    "is.gd",
    "goo.gl",
    "rebrand.ly",
    "cutt.ly",
    "shorturl.at",
    "t.ly",
    "tiny.cc",
    "bl.ink",
    "fb.me",
    "amzn.to",
    "wp.me",
    "dlvr.it",
    "j.mp",
    "trib.al",
];

/// A tag value as saved: lower case, runs of anything but letters and digits as one `-`,
/// none at the ends, at most `MAX_VALUE` characters. `None` when nothing is left.
pub fn slug(value: &str) -> Option<String> {
    let mut out = String::new();
    for c in value.trim().chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.trim_end_matches('-').chars().take(MAX_VALUE).collect();
    let out = out.trim_end_matches('-').to_owned();
    (!out.is_empty()).then_some(out)
}

/// `text` with the parameters on each of its links that can take them.
pub fn tag(text: &str, params: &Params) -> String {
    rewrite(text, |url| tag_url(url, params))
}

/// `text` with each of its `http(s)` links (`post::links`) swapped for what `change` answers;
/// `None` keeps the link as written. A link cut at a `)` that belongs to it
/// (`.../Foo_(bar)`) is never offered: it is left as written. The one walk over a post's links
/// that rewrites them, for tags and for short links (`short`).
pub fn rewrite(text: &str, mut change: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    let mut at = 0;
    for link in links(text) {
        out.push_str(&text[at..link.start]);
        let cut = text[link.end..].starts_with(')') && unbalanced(&link.url);
        match (cut, (!cut).then(|| change(&link.url)).flatten()) {
            (false, Some(changed)) => out.push_str(&changed),
            _ => out.push_str(&link.url),
        }
        at = link.end;
    }
    out.push_str(&text[at..]);
    out
}

fn unbalanced(url: &str) -> bool {
    url.matches('(').count() > url.matches(')').count()
}

/// The parts of an `http(s)` link: scheme, everything up to the query, the query and the
/// fragment. `None` for anything else.
fn parts(url: &str) -> Option<(&'static str, &str, Option<&str>, Option<&str>)> {
    let (scheme, rest) = match url.strip_prefix("https://") {
        Some(r) => ("https://", r),
        None => ("http://", url.strip_prefix("http://")?),
    };
    let (rest, fragment) = match rest.split_once('#') {
        Some((r, f)) => (r, Some(f)),
        None => (rest, None),
    };
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    Some((scheme, path, query, fragment))
}

/// The host of an `http(s)` link, lower case, without user info or port; `None` when it is
/// no such link or has no host.
pub fn host(url: &str) -> Option<String> {
    let (_, path, _, _) = parts(url)?;
    let authority = path.split('/').next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    let host = host
        .split(':')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// Whether `host` (lower case) is a known shortener's, or a subdomain of one.
pub fn shortener(host: &str) -> bool {
    SHORTENERS
        .iter()
        .any(|s| host == *s || host.ends_with(&format!(".{s}")))
}

/// One link with the parameters, or `None` when it stays as it is.
pub fn tag_url(url: &str, params: &Params) -> Option<String> {
    let (scheme, path, query, fragment) = parts(url)?;
    if shortener(&host(url)?) {
        return None;
    }
    let query = query.unwrap_or_default();
    let has_utm = query.split('&').any(|pair| {
        let key = pair.split('=').next().unwrap_or_default();
        key.as_bytes()
            .get(..4)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"utm_"))
    });
    if has_utm {
        return None;
    }
    let mut added = format!(
        "utm_source={}&utm_medium={}",
        encode(&params.source),
        encode(&params.medium)
    );
    if let Some(c) = &params.campaign {
        added.push_str(&format!("&utm_campaign={}", encode(c)));
    }
    let kept = query.trim_end_matches('&');
    let join = if kept.is_empty() { "" } else { "&" };
    let frag = fragment.map_or(String::new(), |f| format!("#{f}"));
    Some(format!("{scheme}{path}?{kept}{join}{added}{frag}"))
}

/// Percent-encodes everything outside the unreserved set; a letter of any script is kept as
/// its UTF-8 bytes.
fn encode(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(source: &str) -> Params {
        Params {
            source: source.into(),
            medium: "social".into(),
            campaign: Some("spring-launch".into()),
        }
    }

    const TAGS: &str = "utm_source=x&utm_medium=social&utm_campaign=spring-launch";

    #[test]
    fn tags_a_plain_link_and_keeps_the_text_around_it() {
        assert_eq!(
            tag("Read https://example.com/a now.", &p("x")),
            format!("Read https://example.com/a?{TAGS} now.")
        );
        assert_eq!(
            tag("no links, only @mentions #tags", &p("x")),
            "no links, only @mentions #tags"
        );
        assert_eq!(tag("", &p("x")), "");
    }

    #[test]
    fn each_network_gets_its_own_source() {
        let t = tag("https://example.com", &p("linkedin"));
        assert!(t.contains("utm_source=linkedin&"), "{t}");
    }

    #[test]
    fn keeps_the_query_and_the_fragment() {
        assert_eq!(
            tag("https://example.com/a?id=7#top", &p("x")),
            format!("https://example.com/a?id=7&{TAGS}#top")
        );
        assert_eq!(
            tag("https://example.com/a#top", &p("x")),
            format!("https://example.com/a?{TAGS}#top")
        );
        // A `?` at the end is the sentence's, as `links` reads it; a query ending in `&` is the link's.
        assert_eq!(
            tag("Is it https://example.com/a?", &p("x")),
            format!("Is it https://example.com/a?{TAGS}?")
        );
        assert_eq!(
            tag("https://example.com/a?id=7&", &p("x")),
            format!("https://example.com/a?id=7&{TAGS}")
        );
    }

    #[test]
    fn never_tags_twice_whatever_the_case() {
        for url in [
            "https://example.com/?utm_source=news",
            "https://example.com/?a=1&utm_campaign=x",
            "https://example.com/?UTM_Medium=email#f",
        ] {
            assert_eq!(tag(url, &p("x")), url);
        }
        // `utm` without the underscore is an ordinary parameter.
        assert!(tag("https://example.com/?utmx=1", &p("x")).contains("utm_source="));
    }

    #[test]
    fn a_multibyte_query_key_is_no_reason_to_panic() {
        // Byte 4 falls inside the `é`: slicing the key there would panic.
        let t = tag(
            "https://example.com/?aaaé=1 and https://example.com/?ééé=2",
            &p("x"),
        );
        assert_eq!(t.matches("utm_source=x").count(), 2, "{t}");
    }

    #[test]
    fn leaves_what_is_not_an_http_link_alone() {
        for text in [
            "mailto:a@b.com",
            "ftp://example.com/a",
            "example.com/a",
            "www.example.com",
            "see HTTPS://EXAMPLE.COM",
            "x@https://example.com",
            "https://",
            "https:///path",
        ] {
            assert_eq!(tag(text, &p("x")), text, "{text}");
        }
        assert!(
            tag("http://example.com/a", &p("x")).starts_with("http://example.com/a?utm_source=")
        );
    }

    #[test]
    fn mentions_are_untouched_and_an_at_sign_in_a_path_is_part_of_the_link() {
        let t = tag(
            "cc @acme and @bob@host.social, see https://medium.com/@acme/post",
            &p("x"),
        );
        assert!(
            t.starts_with(
                "cc @acme and @bob@host.social, see https://medium.com/@acme/post?utm_source=x"
            ),
            "{t}"
        );
        assert_eq!(t.matches("utm_source").count(), 1);
    }

    #[test]
    fn shortened_links_are_left_alone() {
        for url in [
            "https://bit.ly/3abc",
            "https://t.co/Xyz",
            "http://go.bit.ly/a",
            "https://BIT.LY/a",
            "https://tinyurl.com/a?x=1",
        ] {
            assert_eq!(tag(url, &p("x")), url);
        }
        // A look-alike host is a real site.
        assert!(tag("https://notbit.ly/a", &p("x")).contains("utm_source="));
    }

    #[test]
    fn several_links_each_get_tags_once() {
        let t = tag(
            "a https://one.com/x b (https://two.com/y) c https://one.com/x?utm_source=z",
            &p("x"),
        );
        assert_eq!(t.matches("utm_source=x").count(), 2, "{t}");
        assert!(t.contains("https://one.com/x?utm_source=z"), "{t}");
        assert!(t.contains("(https://two.com/y?utm_source=x"), "{t}");
        assert!(t.contains("spring-launch) c"), "{t}");
    }

    #[test]
    fn tags_stop_before_the_sentence_mark_of_bengali_and_cjk_text() {
        let t = tag("দেখুন https://example.com/a। আরও", &p("x"));
        assert!(
            t.contains(&format!("https://example.com/a?{TAGS}। আরও")),
            "{t}"
        );
        let t = tag("見て https://example.com/b。", &p("x"));
        assert!(t.ends_with(&format!("?{TAGS}。")), "{t}");
    }

    #[test]
    fn a_link_with_its_own_parentheses_is_left_alone() {
        let url = "https://en.wikipedia.org/wiki/Foo_(bar)";
        assert_eq!(tag(url, &p("x")), url);
        assert_eq!(tag(&format!("see {url}."), &p("x")), format!("see {url}."));
    }

    #[test]
    fn the_campaign_is_optional_and_values_are_encoded() {
        let none = Params {
            campaign: None,
            ..p("x")
        };
        assert_eq!(
            tag("https://example.com", &none),
            "https://example.com?utm_source=x&utm_medium=social"
        );
        let odd = Params {
            source: "a b&c".into(),
            medium: "social".into(),
            campaign: Some("বাংলা".into()),
        };
        let t = tag("https://example.com/", &odd);
        assert!(t.contains("utm_source=a%20b%26c"), "{t}");
        assert!(t.contains("utm_campaign=%E0%A6"), "{t}");
    }

    #[test]
    fn port_and_userinfo_do_not_hide_a_shortener() {
        assert_eq!(tag("https://bit.ly:443/a", &p("x")), "https://bit.ly:443/a");
        assert_eq!(
            tag("https://user@bit.ly/a", &p("x")),
            "https://user@bit.ly/a"
        );
        assert!(tag("https://example.com:8080/a", &p("x")).contains("8080/a?utm_source="));
    }

    #[test]
    fn slug_makes_a_tag_value() {
        assert_eq!(
            slug("  Spring Launch 2027! ").as_deref(),
            Some("spring-launch-2027")
        );
        assert_eq!(slug("___").as_deref(), None);
        assert_eq!(slug("").as_deref(), None);
        assert_eq!(slug("a--b").as_deref(), Some("a-b"));
        assert_eq!(slug(&"a".repeat(300)).unwrap().len(), MAX_VALUE);
        assert_eq!(slug("বাংলা").as_deref(), Some("বাংলা"));
    }
}

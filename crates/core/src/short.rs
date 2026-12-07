//! Short links: a post's `http(s)` links swapped for `<base>/l/<code>` when it publishes. Pure:
//! `replace` walks the links exactly as the UTM tags do (`utm::rewrite`), so the two never
//! disagree about where a link ends; the codes themselves are kept by the caller.

use crate::utm;

/// Characters of a code.
pub const CODE_CHARS: usize = 7;

/// Letters and digits that are not mistaken for one another when read aloud or copied by
/// hand: no `0`, `O`, `o`, `1`, `I`, `i` or `l`.
const ALPHABET: &[u8] = b"23456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghjkmnpqrstuvwxyz";

/// A code's worth of characters that is never a code (`0` is not in the alphabet): what a
/// link is swapped for when only the length of the result matters (`sized`).
pub const PLACEHOLDER: &str = "0000000";

/// The longest link that gets a short link; a longer one is left as written.
pub const MAX_TARGET_BYTES: usize = 2048;

/// A new random code: `CODE_CHARS` of `ALPHABET`, each equally likely, with at least one
/// capital letter. The capital keeps a code from ever being a link in bio handle, which
/// shares the `/l/` address and is lower case only (`bio::handle`).
pub fn code() -> String {
    loop {
        let mut out = String::with_capacity(CODE_CHARS);
        while out.len() < CODE_CHARS {
            let mut bytes = [0u8; 16];
            getrandom::fill(&mut bytes).expect("the OS random source is available");
            // 220 is the largest multiple of 55 in a byte; higher bytes would favour some.
            let fair = bytes.iter().filter(|b| **b < 220);
            out.extend(fair.map(|b| ALPHABET[usize::from(b % 55)] as char));
            out.truncate(CODE_CHARS);
        }
        if is_code(&out) {
            return out;
        }
    }
}

/// Whether `s` has the shape of a code: anything else is no short link, without a lookup.
pub fn is_code(s: &str) -> bool {
    s.len() == CODE_CHARS
        && s.bytes().all(|b| ALPHABET.contains(&b))
        && s.bytes().any(|b| b.is_ascii_uppercase())
}

/// The short link of `code` under `base` (no trailing slash).
pub fn link(base: &str, code: &str) -> String {
    format!("{base}/l/{code}")
}

/// Whether `url` gets a short link: an `http(s)` link with a host, at most
/// `MAX_TARGET_BYTES` long, that is not already a short link, ours (anything under
/// `<base>/l/`) or a known shortener's (`utm::shortener`).
pub fn shortens(url: &str, base: &str) -> bool {
    let Some(host) = utm::host(url) else {
        return false;
    };
    url.len() <= MAX_TARGET_BYTES && !utm::shortener(&host) && !ours(url, &host, base)
}

/// Whether `url` (with `host`) is under `<base>/l/`, whatever its scheme.
fn ours(url: &str, host: &str, base: &str) -> bool {
    let after_scheme = |u: &str| u.split_once("://").map(|(_, rest)| rest.to_owned());
    let (Some(base_host), Some(rest), Some(base_rest)) =
        (utm::host(base), after_scheme(url), after_scheme(base))
    else {
        return false;
    };
    // The path of each, after its authority.
    let path = |rest: &str| {
        rest.find('/')
            .map_or(String::new(), |i| rest[i..].to_owned())
    };
    host == base_host && path(&rest).starts_with(&format!("{}/l/", path(&base_rest)))
}

/// The links of `text` that get a short link, each once, in the order they appear.
pub fn targets(text: &str, base: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    utm::rewrite(text, |url| {
        if shortens(url, base) && !found.iter().any(|f| f == url) {
            found.push(url.to_owned());
        }
        None
    });
    found
}

/// `text` with each link that `shortens` swapped for the short link of the code `code_of`
/// answers for it; a link it has no code for stays as written.
pub fn replace(text: &str, base: &str, code_of: impl Fn(&str) -> Option<String>) -> String {
    utm::rewrite(text, |url| {
        shortens(url, base)
            .then(|| code_of(url))
            .flatten()
            .map(|code| link(base, &code))
    })
}

/// `text` as long as it will be with short links: every link that `shortens` swapped for a
/// short link of `PLACEHOLDER`. For length checks before any code exists.
pub fn sized(text: &str, base: &str) -> String {
    replace(text, base, |_| Some(PLACEHOLDER.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utm::{tag, Params};

    const BASE: &str = "https://sr.example";

    /// A code per link, by where it first appears: `AAAAAA2`, `AAAAAA3`, ...
    fn shortened(text: &str) -> String {
        let all = targets(text, BASE);
        replace(text, BASE, |url| {
            let i = all.iter().position(|u| u == url)?;
            Some(format!("AAAAAA{}", i + 2))
        })
    }

    #[test]
    fn codes_are_seven_characters_without_look_alikes_and_never_a_handle() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..2000 {
            let c = code();
            assert!(is_code(&c), "{c}");
            assert!(!c.contains(['0', 'O', 'o', '1', 'I', 'i', 'l']), "{c}");
            assert!(c.bytes().any(|b| b.is_ascii_uppercase()), "{c}");
            // A link in bio handle is lower case, so no code is one.
            assert_ne!(c, c.to_ascii_lowercase());
            seen.insert(c);
        }
        assert!(seen.len() > 1990, "codes repeat: {}", seen.len());
        assert_eq!(ALPHABET.len(), 55);
        for bad in [
            "",
            "abc",
            "abcdefg",
            "ABCDEF0",
            "ABCDEFGH",
            "ABC-EFG",
            PLACEHOLDER,
        ] {
            assert!(!is_code(bad), "{bad}");
        }
        assert!(is_code("Abcdefg"));
    }

    #[test]
    fn every_link_is_swapped_and_the_text_around_it_stays() {
        assert_eq!(
            shortened("Read https://example.com/a and https://other.org/b?x=1#top now"),
            "Read https://sr.example/l/AAAAAA2 and https://sr.example/l/AAAAAA3 now"
        );
        assert_eq!(
            shortened("no links, @mention #tag"),
            "no links, @mention #tag"
        );
        assert_eq!(shortened(""), "");
    }

    #[test]
    fn the_same_link_twice_is_one_code() {
        let text = "https://example.com/a then https://example.com/b then https://example.com/a";
        assert_eq!(
            targets(text, BASE),
            ["https://example.com/a", "https://example.com/b"]
        );
        assert_eq!(
            shortened(text),
            "https://sr.example/l/AAAAAA2 then https://sr.example/l/AAAAAA3 then https://sr.example/l/AAAAAA2"
        );
    }

    #[test]
    fn tags_go_on_first_and_the_short_link_points_at_the_tagged_link() {
        let p = Params {
            source: "x".into(),
            medium: "social".into(),
            campaign: None,
        };
        let tagged = tag("see https://example.com/a.", &p);
        assert_eq!(
            targets(&tagged, BASE),
            ["https://example.com/a?utm_source=x&utm_medium=social"]
        );
        assert_eq!(shortened(&tagged), "see https://sr.example/l/AAAAAA2.");
    }

    #[test]
    fn a_link_ends_where_the_sentence_does() {
        assert_eq!(
            shortened("Is it https://example.com/a? Yes (https://example.com/b)."),
            "Is it https://sr.example/l/AAAAAA2? Yes (https://sr.example/l/AAAAAA3)."
        );
        assert_eq!(
            shortened("go to https://example.com/a!"),
            "go to https://sr.example/l/AAAAAA2!"
        );
        // Bengali and CJK sentence marks follow a link with no space.
        assert_eq!(
            shortened("দেখুন https://example.com/a। আরও"),
            "দেখুন https://sr.example/l/AAAAAA2। আরও"
        );
        assert_eq!(
            shortened("見て https://example.com/b。"),
            "見て https://sr.example/l/AAAAAA2。"
        );
        assert_eq!(
            targets("見て https://example.com/b。", BASE),
            ["https://example.com/b"]
        );
    }

    #[test]
    fn short_links_and_what_is_no_http_link_are_left_alone() {
        for text in [
            "https://bit.ly/3abc",
            "https://t.co/Xyz",
            "http://go.bit.ly/a",
            "https://sr.example/l/AAAAAA2",
            "http://SR.example/l/acme",
            "https://sr.example:443/l/AAAAAA2?x=1",
            "mailto:a@b.com",
            "ftp://example.com/a",
            "example.com/a",
            "www.example.com",
            "https://",
            "https:///path",
            // Cut at its own `)`: the link finder cannot tell where it ends.
            "https://en.wikipedia.org/wiki/Foo_(bar)",
        ] {
            assert_eq!(shortened(text), text, "{text}");
            assert!(targets(text, BASE).is_empty(), "{text}");
        }
        // Another page of our own site is an ordinary link, and so is a look-alike host.
        for text in [
            "https://sr.example/pricing",
            "https://sr.example/links/a",
            "https://notsr.example/l/a",
            "http://example.com/a",
        ] {
            assert_eq!(shortened(text), "https://sr.example/l/AAAAAA2", "{text}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_TARGET_BYTES));
        assert_eq!(shortened(&long), long);
    }

    #[test]
    fn a_base_with_a_path_keeps_it() {
        let base = "https://sr.example/app";
        assert_eq!(link(base, "AAAAAA2"), "https://sr.example/app/l/AAAAAA2");
        assert!(!shortens("https://sr.example/app/l/AAAAAA2", base));
        assert!(shortens("https://sr.example/l/AAAAAA2", base));
    }

    #[test]
    fn sized_is_as_long_as_the_real_thing() {
        let text = "a https://example.com/a/very/long/path?x=1 b https://e.co c";
        assert_eq!(sized(text, BASE).len(), shortened(text).len());
        assert_eq!(
            sized(text, BASE),
            "a https://sr.example/l/0000000 b https://sr.example/l/0000000 c"
        );
        // Sizing what is already sized changes nothing: the placeholder is under `/l/`.
        assert_eq!(sized(&sized(text, BASE), BASE), sized(text, BASE));
    }
}

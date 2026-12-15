//! The mails brain writes, as framework `Mailable`s: a notice (plain text, with a branded HTML
//! version made from it), a newsletter (the sender's own text and HTML, with the one-click
//! unsubscribe headers) and a contact message (plain text with a `Reply-To`).
use laravel::mail::{Address, Mailable, Message};

const ONE_CLICK: &str = "List-Unsubscribe=One-Click";

/// What makes a mail a newsletter: the name it comes from (the address stays ours) and the URL
/// a mail provider posts to when the reader unsubscribes there (RFC 8058).
#[derive(Clone, Copy)]
pub struct List<'a> {
    pub from_name: &'a str,
    pub unsubscribe: &'a str,
}

/// Mail we write (sign-in links, notices): the text, and the same text as a branded HTML page.
/// `web_url` is the web app, which serves the logo.
pub struct Notice {
    pub subject: String,
    pub body: String,
    pub web_url: String,
}

impl Mailable for Notice {
    fn build(&self) -> laravel::Result<Message> {
        Ok(Message::new()
            .subject(self.subject.clone())
            .text(self.body.clone())
            .html(html(&self.subject, &self.body, &self.web_url)))
    }
}

/// A newsletter: the caller's own text and HTML, from `list.from_name`, with the
/// `List-Unsubscribe` and `List-Unsubscribe-Post` headers.
pub struct Newsletter {
    pub from_name: String,
    pub unsubscribe: String,
    pub subject: String,
    pub text: String,
    pub html: String,
}

impl Mailable for Newsletter {
    fn build(&self) -> laravel::Result<Message> {
        // The address is the transport's own; only the name is read.
        Ok(Message::new()
            .from(Address::new("newsletter@example.com").with_name(self.from_name.clone()))
            .subject(self.subject.clone())
            .header("List-Unsubscribe", format!("<{}>", self.unsubscribe))
            .header("List-Unsubscribe-Post", ONE_CLICK)
            .text(self.text.clone())
            .html(self.html.clone()))
    }
}

/// Plain text only, with a `Reply-To` address: a contact form message, whose text a stranger wrote.
pub struct Contact {
    pub reply_to: Option<String>,
    pub subject: String,
    pub body: String,
}

impl Mailable for Contact {
    fn build(&self) -> laravel::Result<Message> {
        let mut message = Message::new()
            .subject(self.subject.clone())
            .text(self.body.clone());
        if let Some(reply_to) = &self.reply_to {
            message = message.reply_to(reply_to.as_str());
        }
        Ok(message)
    }
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// The HTML version of a plain-text mail: the subject as a heading, each paragraph, and every
/// line that is only a link as a button. A line ending in `:` right before a link is the
/// button's label ("Confirm my email:"). Everything is escaped; only `http(s)` links are linked.
/// Tables and inline styles, because mail clients ignore most CSS. The logo above it is the web
/// app's own icon (`{web_url}/icon-192.png`), so a self-hosted install shows its own.
fn html(subject: &str, text: &str, web_url: &str) -> String {
    const INK: &str = "#121212";
    const SOFT: &str = "#57534e";
    const SIGNAL: &str = "#c2330a";
    let is_link = |l: &str| {
        (l.starts_with("https://") || l.starts_with("http://")) && !l.contains(char::is_whitespace)
    };
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let mut body = String::new();
    for (i, line) in lines.iter().enumerate() {
        if is_link(line) {
            let label = match i.checked_sub(1).map(|p| lines[p]) {
                Some(prev) if prev.ends_with(':') && !is_link(prev) => prev.trim_end_matches(':'),
                _ => "Open link",
            };
            let url = escape(line);
            // The colour and padding sit on the cell: Outlook ignores them on a link.
            body.push_str(&format!(
                "<table role=\"presentation\" cellpadding=\"0\" cellspacing=\"0\" \
                 style=\"margin:24px 0 8px\"><tr><td bgcolor=\"{INK}\" style=\"background:{INK};\
                 border-radius:999px;padding:12px 22px\"><a href=\"{url}\" style=\"color:#ffffff;\
                 font-weight:700;text-decoration:none\">{}</a></td></tr></table>\
                 <p style=\"margin:0 0 20px;font-size:13px;line-height:1.5;color:{SOFT}\">Or copy \
                 this link: <a href=\"{url}\" style=\"color:{SIGNAL};word-break:break-all\">{url}</a></p>",
                escape(label)
            ));
        } else if line.ends_with(':') && lines.get(i + 1).is_some_and(|n| is_link(n)) {
            // Shown on the button instead.
        } else {
            body.push_str(&format!(
                "<p style=\"margin:0 0 16px\">{}</p>",
                escape(line)
            ));
        }
    }
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"color-scheme\" content=\"light\">\
         <meta name=\"supported-color-schemes\" content=\"light\"><title>{title}</title></head>\
         <body style=\"margin:0;padding:0;background:#faf8f6\">\
         <table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" \
         style=\"background:#faf8f6\"><tr><td align=\"center\" style=\"padding:32px 16px\">\
         <table role=\"presentation\" width=\"100%\" cellpadding=\"0\" cellspacing=\"0\" \
         style=\"max-width:560px;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,\
         Helvetica,Arial,sans-serif;color:{INK}\">\
         <tr><td style=\"padding:0 4px 16px;font-size:20px;font-weight:800;letter-spacing:-0.02em\">\
         <img src=\"{web}/icon-192.png\" width=\"28\" height=\"28\" alt=\"\" \
         style=\"display:inline-block;vertical-align:middle;border:0;border-radius:6px\"> \
         <span style=\"vertical-align:middle\">SocialReins</span></td></tr>\
         <tr><td style=\"background:#ffffff;border:1px solid #e7e5e4;border-radius:16px;\
         padding:32px 28px;font-size:16px;line-height:1.55\">\
         <h1 style=\"margin:0 0 20px;font-size:24px;line-height:1.25;font-weight:800;\
         letter-spacing:-0.02em\">{title}</h1>{body}</td></tr>\
         <tr><td style=\"padding:16px 4px 0;font-size:13px;line-height:1.5;color:{SOFT}\">\
         SocialReins, the open-source social media manager.</td></tr>\
         </table></td></tr></table></body></html>",
        title = escape(subject),
        web = escape(web_url)
    )
}

#[cfg(test)]
mod tests {
    use super::html;

    #[test]
    fn html_turns_a_labelled_link_into_a_button_and_escapes_everything() {
        let text =
            "Thanks, <b>Ann & co</b>.\n\nConfirm my email:\nhttps://x.test/v?token=a&b=\"c\"\n\n\
                    Not a link: javascript:alert(1)\nhttps://x.test/plain\n";
        let page = html("Hi <you>", text, "https://web.test/\"><b");
        // The header is the web app's icon beside the name, its address escaped.
        let logo = "<img src=\"https://web.test/&quot;&gt;&lt;b/icon-192.png\" width=\"28\" \
                    height=\"28\" alt=\"\" style=\"display:inline-block;vertical-align:middle;\
                    border:0;border-radius:6px\"> <span style=\"vertical-align:middle\">\
                    SocialReins</span>";
        assert!(page.contains(logo), "{page}");
        assert!(page.contains("<h1 style=") && page.contains(">Hi &lt;you&gt;</h1>"));
        assert!(page.contains("Thanks, &lt;b&gt;Ann &amp; co&lt;/b&gt;."));
        // The label moves onto the button and is not repeated as a paragraph.
        let href = "href=\"https://x.test/v?token=a&amp;b=&quot;c&quot;\"";
        assert_eq!(page.matches(href).count(), 2);
        assert!(page.contains(">Confirm my email</a>"));
        assert!(!page.contains("Confirm my email:"));
        // A line that is not an http(s) link stays text; a bare link gets a default label.
        assert!(page.contains("<p style=\"margin:0 0 16px\">Not a link: javascript:alert(1)</p>"));
        assert!(!page.contains("href=\"javascript"));
        assert!(page.contains(">Open link</a>"));
    }
}

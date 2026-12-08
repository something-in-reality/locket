//! The pages, plain HTML forms with no script, and the message that mails a link.

use std::fmt::Write as _;

use locket::mail::Message;

use crate::link;

/// Returns the page that asks for an address, posting it to `/`: for a person signed in as
/// `person`, where one is, to be sent on to `to`.
pub fn address(to: Option<&str>, person: Option<&str>) -> String {
    let mut body = String::new();
    if let Some(person) = person {
        let _ = write!(body, "<p>You are signed in as {}.</p>", escape(person));
    }
    body.push_str(concat!(
        r#"<form method="post" action="/">"#,
        r#"<label for="address">Email address</label>"#,
        r#"<input id="address" name="address" type="email" autocomplete="email" required autofocus>"#,
    ));
    hidden(&mut body, "to", to);
    body.push_str(r#"<button type="submit">Send a link</button></form>"#);
    page("Sign in", &body)
}

/// Returns the page that follows an address: the same whether a link was mailed to it or not.
pub fn sent(address: &str) -> String {
    let text = format!(
        "If {address} may sign in, a link to sign in is on its way to it. The link works once, \
         for {} minutes.",
        link::LIFETIME.as_secs() / 60
    );
    message("Check your mail", &text)
}

/// Returns the page of a link whose token names `address`, whose button posts `token` to
/// [`link::PATH`]: the link is used once the person asks, not when the page is fetched.
pub fn link(address: &str, token: &str, to: Option<&str>) -> String {
    let mut body = format!(
        r#"<p>Sign in as {}.</p><form method="post" action="{}">"#,
        escape(address),
        link::PATH
    );
    hidden(&mut body, "token", Some(token));
    hidden(&mut body, "to", to);
    body.push_str(r#"<button type="submit" autofocus>Sign in</button></form>"#);
    page("Sign in", &body)
}

/// Returns the page that says the person is signed in as `address`.
pub fn signed_in(address: &str) -> String {
    page(
        "Signed in",
        &format!("<p>You are signed in as {}.</p>", escape(address)),
    )
}

/// Returns the page of a link that has expired, is not one, or has been used.
pub fn refused() -> String {
    let mut body = String::from("<p>This link has expired or has been used.</p>");
    body.push_str(r#"<p><a href="/">Ask for another</a></p>"#);
    page("Not signed in", &body)
}

/// Returns the page that says `text` under the title `title`.
pub fn message(title: &str, text: &str) -> String {
    page(title, &format!("<p>{}</p>", escape(text)))
}

/// Returns the message from `from` that mails `address` the link `url` to sign in to `domain`.
pub fn mail(from: &str, address: &str, url: &str, domain: &str) -> Message {
    let text = format!(
        "Sign in to {domain} with this link:\n\n{url}\n\nIt works once, for {} minutes. If you \
         did not ask for it, ignore this message.\n",
        link::LIFETIME.as_secs() / 60
    );
    Message {
        from: from.to_owned(),
        to: vec![address.to_owned()],
        subject: format!("Sign in to {domain}"),
        text,
        html: None,
    }
}

/// Appends a hidden field `name` of `value` to `body`, where there is a value.
fn hidden(body: &mut String, name: &str, value: Option<&str>) {
    if let Some(value) = value {
        let _ = write!(
            body,
            r#"<input type="hidden" name="{name}" value="{}">"#,
            escape(value)
        );
    }
}

/// Returns the document titled `title` whose main content is `body`.
fn page(title: &str, body: &str) -> String {
    format!(
        concat!(
            "<!doctype html>",
            r#"<html lang="en"><head><meta charset="utf-8">"#,
            r#"<meta name="viewport" content="width=device-width, initial-scale=1">"#,
            "<title>{title}</title></head>",
            "<body><main><h1>{title}</h1>{body}</main></body></html>",
        ),
        title = escape(title),
        body = body,
    )
}

/// Returns `text` with the characters HTML gives meaning to replaced by their references.
fn escape(text: &str) -> String {
    text.chars()
        .fold(String::with_capacity(text.len()), |mut escaped, c| {
            match c {
                '&' => escaped.push_str("&amp;"),
                '<' => escaped.push_str("&lt;"),
                '>' => escaped.push_str("&gt;"),
                '"' => escaped.push_str("&quot;"),
                '\'' => escaped.push_str("&#39;"),
                c => escaped.push(c),
            }
            escaped
        })
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn a_page_escapes_what_it_is_given() {
        let page = link(
            "<a>@example.org",
            "t",
            Some(r#"https://x.example.org/?a="b"&c"#),
        );
        assert!(page.contains("&lt;a&gt;@example.org"));
        assert!(page.contains(r#"value="https://x.example.org/?a=&quot;b&quot;&amp;c""#));
        assert!(!page.contains("<a>"));
    }

    #[test]
    fn the_forms_carry_where_the_person_is_sent() {
        let page = address(Some("https://app.example.org/"), None);
        assert!(page.contains(r#"name="to" value="https://app.example.org/""#));
        assert!(!address(None, None).contains(r#"name="to""#));
    }

    #[test]
    fn the_page_after_an_address_does_not_say_whether_a_link_was_mailed() {
        expect![[r#"<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Check your mail</title></head><body><main><h1>Check your mail</h1><p>If alice@example.org may sign in, a link to sign in is on its way to it. The link works once, for 15 minutes.</p></main></body></html>"#]]
        .assert_eq(&sent("alice@example.org"));
    }

    #[test]
    fn the_message_mails_the_link_to_the_address_alone() {
        let url = "https://sign-in.example.org/link?token=t";
        let message = mail(
            "sign-in@example.org",
            "alice@example.org",
            url,
            "example.org",
        );
        assert_eq!(message.from, "sign-in@example.org");
        assert_eq!(message.to, ["alice@example.org"]);
        assert_eq!(message.subject, "Sign in to example.org");
        expect![[r#"
            Sign in to example.org with this link:

            https://sign-in.example.org/link?token=t

            It works once, for 15 minutes. If you did not ask for it, ignore this message.
        "#]]
        .assert_eq(&message.text);
    }

    #[test]
    fn no_page_has_a_script() {
        for page in [
            address(None, Some("a@example.org")),
            link("a@example.org", "t", None),
            refused(),
        ] {
            assert!(!page.contains("<script"));
        }
    }
}

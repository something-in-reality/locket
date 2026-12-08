//! The pages: plain HTML forms, with no script.

use std::fmt::Write as _;

/// Returns the page that asks for an address, posting it to `/code`: for a person signed in as
/// `person`, where one is, to be sent back to `to`.
pub(crate) fn address(to: Option<&str>, person: Option<&str>) -> String {
    let mut body = String::new();
    if let Some(person) = person {
        let _ = write!(body, "<p>You are signed in as {}.</p>", escape(person));
    }
    body.push_str(concat!(
        r#"<form method="post" action="/code">"#,
        r#"<label for="address">Email address</label>"#,
        r#"<input id="address" name="address" type="email" autocomplete="email" required autofocus>"#,
    ));
    hidden(&mut body, "to", to);
    body.push_str(r#"<button type="submit">Send a code</button></form>"#);
    page("Sign in", &body)
}

/// Returns the page that asks for the code mailed to `address`, posting it to `/session`, with
/// the note that the code entered was wrong where `wrong`.
pub(crate) fn code(address: &str, to: Option<&str>, wrong: bool) -> String {
    let mut body = String::new();
    if wrong {
        body.push_str(r#"<p role="alert">That code is wrong or has expired.</p>"#);
    }
    let _ = write!(body, "<p>A code was sent to {}.</p>", escape(address));
    body.push_str(concat!(
        r#"<form method="post" action="/session">"#,
        r#"<label for="code">Code</label>"#,
        r#"<input id="code" name="code" inputmode="numeric" autocomplete="one-time-code" required autofocus>"#,
    ));
    hidden(&mut body, "address", Some(address));
    hidden(&mut body, "to", to);
    body.push_str(r#"<button type="submit">Sign in</button></form>"#);
    body.push_str(r#"<p><a href="/">Use another address</a></p>"#);
    page("Enter your code", &body)
}

/// Returns the page that says the person is signed in as `address`.
pub(crate) fn signed_in(address: &str) -> String {
    page(
        "Signed in",
        &format!("<p>You are signed in as {}.</p>", escape(address)),
    )
}

/// Returns the page that says `text` under the title `title`.
pub(crate) fn message(title: &str, text: &str) -> String {
    page(title, &format!("<p>{}</p>", escape(text)))
}

/// Returns the subject and text of the message that mails `code` for `domain`.
pub(crate) fn mail(code: &str, domain: &str) -> (String, String) {
    let subject = format!("Your code for {domain}");
    let text = format!(
        "Your code to sign in to {domain} is:\n\n{code}\n\nIt expires in 10 to 20 minutes. \
         If you did not ask for it, ignore this message.\n"
    );
    (subject, text)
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
    use super::*;

    #[test]
    fn escapes_what_it_is_given() {
        let page = code(
            "<a>@example.org",
            Some(r#"https://x.example.org/?a="b"&c"#),
            false,
        );
        assert!(page.contains("&lt;a&gt;@example.org"));
        assert!(page.contains(r#"value="https://x.example.org/?a=&quot;b&quot;&amp;c""#));
        assert!(!page.contains("<a>"));
    }

    #[test]
    fn carries_the_target_through_its_forms() {
        let page = address(Some("https://app.example.org/"), None);
        assert!(page.contains(r#"name="to" value="https://app.example.org/""#));
        assert!(!address(None, None).contains(r#"name="to""#));
    }

    #[test]
    fn has_no_script() {
        for page in [
            address(None, Some("a@example.org")),
            code("a@example.org", None, true),
        ] {
            assert!(!page.contains("<script"));
        }
    }
}

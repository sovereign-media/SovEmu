//! The server's own small pages that ask before doing something on the person's behalf: signing
//! out (`/oauth/logout`) and signing a phone app in (`/oauth/consent`). One form, one button that
//! posts it, and a link back home.

use axum::http::HeaderValue;
use axum::http::header::CACHE_CONTROL;
use axum::response::{Html, IntoResponse, Response};

/// A question page. `title` is the heading; `text` is trusted HTML under it (escape what goes in
/// it); `fields` are posted to `action` as hidden inputs, escaped here; `go` labels the button
/// and `back` the link home. Never cached, and never shown in a frame, so another site cannot
/// get a click on the button.
#[derive(Debug)]
pub(crate) struct Question<'a> {
    pub(crate) title: &'a str,
    pub(crate) text: &'a str,
    pub(crate) action: &'a str,
    pub(crate) fields: &'a [(&'a str, &'a str)],
    pub(crate) go: &'a str,
    pub(crate) back: &'a str,
}

impl Question<'_> {
    pub(crate) fn page(&self) -> Response {
        let Self { title, text, action, fields, go, back } = self;
        let fields: String = fields
            .iter()
            .map(|(name, value)| {
                format!(
                    r#"<input type="hidden" name="{}" value="{}">"#,
                    escape(name),
                    escape(value)
                )
            })
            .collect();
        let page = format!(
            r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1"><title>{title}</title>
<style>body{{font-family:system-ui,sans-serif;background:#111;color:#eee;display:grid;place-items:center;min-height:90vh;margin:0;padding:0 1em}}
form{{text-align:center;max-width:28em}}button{{font:inherit;padding:.6em 1.6em;margin:.4em;border-radius:.4em;border:0;cursor:pointer}}
.go{{background:#3b82f6;color:#fff}}a{{color:#9cf}}p.note{{color:#aaa}}</style></head>
<body><form method="post" action="{action}"><h1>{title}</h1>{text}{fields}
<p><button class="go" type="submit">{go}</button></p><p><a href="/">{back}</a></p></form></body></html>"#,
            title = escape(title),
            action = escape(action),
            go = escape(go),
            back = escape(back),
        );
        let mut response = Html(page).into_response();
        response.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response.headers_mut().insert("x-frame-options", HeaderValue::from_static("DENY"));
        response
    }
}

/// Text made safe inside HTML, attributes included.
pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_what_it_shows_and_is_never_cached_or_framed() {
        assert_eq!(escape(r#"<b a="x">&'"#), "&lt;b a=&quot;x&quot;&gt;&amp;&#39;");
        let response = Question {
            title: "Sign out?",
            text: "",
            action: "/oauth/logout",
            fields: &[("state", r#""><script>"#)],
            go: "Sign out",
            back: "Stay",
        }
        .page();
        assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
        assert_eq!(response.headers()["x-frame-options"], "DENY");
    }
}

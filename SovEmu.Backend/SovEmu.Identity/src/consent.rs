//! The phone apps' consent page.
//!
//! The apps sign in through the system browser and come back on a private-use scheme
//! (`media.sovereign.sovemu:/oauth2redirect`), which any app on the phone can claim. PKCE keeps a
//! code from being stolen out of another app's sign-in, but it cannot stop an app that starts its
//! own: if the browser is already signed in at the server, the code would be issued without the
//! person seeing anything. So a browser signed in earlier is asked first (RFC 8252 section 8.6);
//! a browser that has just signed in for this request has already answered.

use axum::http::HeaderValue;
use axum::http::header::CACHE_CONTROL;
use axum::response::{Html, IntoResponse, Response};

/// A sign-in at most this old counts as the person's answer: they typed their password for the
/// request in front of them.
pub(crate) const FRESH_SIGN_IN_SECS: i64 = 120;

/// Whether an authorization request's query sends its code to the phone apps' scheme.
pub(crate) fn for_the_apps(query: &str) -> bool {
    url::form_urlencoded::parse(query.as_bytes())
        .any(|(k, v)| k == "redirect_uri" && v == crate::provider::MOBILE_REDIRECT)
}

/// The page asking whether to sign the app in as `username`; it posts `request` (the
/// authorization request, path and query) back to `/oauth/consent`.
pub(crate) fn page(username: &str, server: &str, request: &str) -> Response {
    let username = html_escape(username);
    let server = html_escape(server);
    let request = html_escape(request);
    let page = format!(
        r#"<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1"><title>Sign in to the SovEmu app?</title>
<style>body{{font-family:system-ui,sans-serif;background:#111;color:#eee;display:grid;place-items:center;min-height:90vh;margin:0;padding:0 1em}}
form{{text-align:center;max-width:28em}}button{{font:inherit;padding:.6em 1.6em;margin:.4em;border-radius:.4em;border:0;cursor:pointer}}
.go{{background:#3b82f6;color:#fff}}a{{color:#9cf}}p.note{{color:#aaa}}</style></head>
<body><form method="post" action="/oauth/consent"><h1>Sign in to the SovEmu app?</h1>
<p>The app will be signed in to {server} as <strong>{username}</strong>.</p>
<p class="note">Continue only if you just chose to sign in from the SovEmu app on this device.</p>
<input type="hidden" name="request" value="{request}">
<p><button class="go" type="submit">Continue</button></p><p><a href="/">Cancel</a></p></form></body></html>"#
    );
    let mut response = Html(page).into_response();
    response.headers_mut().insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert("x-frame-options", HeaderValue::from_static("DENY"));
    response
}

/// Text made safe inside HTML, attributes included.
fn html_escape(text: &str) -> String {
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
    fn only_the_apps_redirect_asks() {
        let apps = format!(
            "client_id=m&redirect_uri={}&state=s",
            url::form_urlencoded::byte_serialize(crate::provider::MOBILE_REDIRECT.as_bytes())
                .collect::<String>()
        );
        assert!(for_the_apps(&apps));
        assert!(!for_the_apps(
            "client_id=w&redirect_uri=https%3A%2F%2Fa.test%2Fauth%2Fcallback%2F"
        ));
        assert!(!for_the_apps(""));
    }

    #[test]
    fn the_page_escapes_what_it_shows() {
        assert_eq!(html_escape(r#"<b a="x">&'"#), "&lt;b a=&quot;x&quot;&gt;&amp;&#39;");
        let response = page("<b>", "https://a.test", "/oauth/authorize?a=1");
        assert_eq!(response.headers()[CACHE_CONTROL], "no-store");
    }
}

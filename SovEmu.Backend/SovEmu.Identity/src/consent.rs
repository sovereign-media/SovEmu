//! The phone apps' consent page.
//!
//! The apps sign in through the system browser and come back on a private-use scheme
//! (`media.sovereign.sovemu:/oauth2redirect`), which any app on the phone can claim. PKCE keeps a
//! code from being stolen out of another app's sign-in, but it cannot stop an app that starts its
//! own: if the browser is already signed in at the server, the code would be issued without the
//! person seeing anything. So a browser signed in earlier is asked first (RFC 8252 section 8.6);
//! a browser that has just signed in for this request has already answered.

use axum::response::Response;

use crate::question::{Question, escape};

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
    let text = format!(
        "<p>The app will be signed in to {} as <strong>{}</strong>.</p>\n\
         <p class=\"note\">Continue only if you just chose to sign in from the SovEmu app on this \
         device.</p>",
        escape(server),
        escape(username)
    );
    Question {
        title: "Sign in to the SovEmu app?",
        text: &text,
        action: "/oauth/consent",
        fields: &[("request", request)],
        go: "Continue",
        back: "Cancel",
    }
    .page()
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
}

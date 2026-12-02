//! ScreenScraper's HTTP side: its credentials, every request (through the source's
//! [`Gate`](crate::info::resilience::Gate)), and what its answers mean.
//!
//! Requests carry developer credentials (`devid`/`devpassword`) and optionally a user account
//! (`ssid`/`sspassword`). Its media URLs carry the same credentials: they are stripped from what
//! a lookup gives ([`strip_credentials`]) and added again only when a file is fetched
//! ([`Client::authorize`]), so no credential is ever stored, logged or shown.
//!
//! ScreenScraper reports errors in French, often as text with a 200: [`translate`] sorts them by
//! text and status, and [`MESSAGES`] gives each its English words (the API doc's table, and the
//! texts other scrapers match), so an admin never sees the French. A sorted answer is a
//! [`Try`]: busy and thread-limit answers, timeouts and 5xx are tried again; a used-up quota
//! pauses the source until midnight UTC; refused developer credentials stop it.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::parse;
use crate::info::resilience::{Ended, Gate, Refused, Try, retry_after};
use crate::info::{
    Account, MediaError, MediaKind, MediaRef, MediaStream, MetaError, Progress, Quota, SourceState,
    Step,
};

/// A lookup's longest wait for its whole answer.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(30);
/// A media file's longest wait for its answer to start, and between parts of its body.
const MEDIA_FIRST_BYTE: Duration = Duration::from_secs(30);
const MEDIA_IDLE: Duration = Duration::from_secs(60);
/// A media file's longest transfer (a large video on a slow link).
const MEDIA_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Query parameters that hold credentials.
const CREDENTIAL_PARAMS: &[&str] = &["devid", "devpassword", "ssid", "sspassword"];

#[derive(Clone)]
pub struct Credentials {
    pub dev_id: String,
    pub dev_password: String,
    pub user: Option<(String, String)>,
}

/// Never prints a secret.
impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("user", &self.user.as_ref().map(|(u, _)| u))
            .finish_non_exhaustive()
    }
}

/// `url` without its credential parameters.
pub(crate) fn strip_credentials(url: &str) -> String {
    let Ok(mut parsed) = reqwest::Url::parse(url) else { return url.to_owned() };
    if !parsed.query_pairs().any(|(k, _)| CREDENTIAL_PARAMS.contains(&k.as_ref())) {
        return url.to_owned();
    }
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| !CREDENTIAL_PARAMS.contains(&k.as_ref()))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        parsed.set_query(None);
    } else {
        parsed.query_pairs_mut().clear().extend_pairs(kept);
    }
    parsed.into()
}

/// `url` asking for an image at most `max_px` wide and high: `mediaJeu.php` scales images
/// (`maxwidth`, `maxheight`; it does not crop), so box art arrives at the size it is shown
/// rather than as a full scan. Other URLs are left as they are.
pub(crate) fn sized(url: &str, max_px: Option<u32>) -> String {
    let (Some(px), Ok(mut parsed)) = (max_px.filter(|p| *p > 0), reqwest::Url::parse(url)) else {
        return url.to_owned();
    };
    if !parsed.path().ends_with("mediaJeu.php") {
        return url.to_owned();
    }
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| k != "maxwidth" && k != "maxheight")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    parsed
        .query_pairs_mut()
        .clear()
        .extend_pairs(kept)
        .append_pair("maxwidth", &px.to_string())
        .append_pair("maxheight", &px.to_string());
    parsed.into()
}

/// What a kind of answer means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    NotFound,
    /// Busy: wait and ask again.
    Retry,
    Unauthorized,
    /// Closed for now: tried again, and the source pauses if it stays closed.
    Unavailable,
    Quota,
    /// The request was wrong: this one fails, the source goes on.
    Other,
}

/// ScreenScraper's messages, by a piece of their French text (lower case, matched with and
/// without accents), with what they mean and their English words. From the API doc's error
/// table (webapi2.php) and the texts Skyscraper, ES-DE and Batocera match; most specific first.
pub(crate) const MESSAGES: &[(&[&str], Kind, &str)] = &[
    (&["rom/iso/dossier non trouv"], Kind::NotFound, "No ROM, ISO or folder matches this file."),
    (&["jeu non trouv"], Kind::NotFound, "No game matches."),
    (&["nomedia"], Kind::NotFound, "ScreenScraper has no such file."),
    (&["non trouv"], Kind::NotFound, "Not found."),
    (&["contient un chemin d'acc"], Kind::Other, "The ROM file name contains a path."),
    (&["champ crc, md5 ou sha1 erron"], Kind::Other, "The CRC, MD5 or SHA-1 field is malformed."),
    (&["nom du fichier rom"], Kind::Other, "The ROM file name is not valid."),
    (
        &["il manque des champs obligatoires", "il manque"],
        Kind::Other,
        "Required fields are missing from the request.",
    ),
    (&["problème avec l'url", "probleme avec l'url"], Kind::Other, "The request is empty."),
    (
        &["identifiants utilisateur"],
        Kind::Unauthorized,
        "Login error: the user account was refused (SovEmu__Metadata__ScreenScraper__Username, \
         SovEmu__Metadata__ScreenScraper__Password).",
    ),
    (
        &["identifiants développeur", "identifiants developpeur"],
        Kind::Unauthorized,
        "Login error: the developer credentials were refused (SovEmu__Metadata__ScreenScraper__DevId, \
         SovEmu__Metadata__ScreenScraper__DevPassword).",
    ),
    (&["erreur de login"], Kind::Unauthorized, "Login error: the credentials were refused."),
    (
        &["blacklist"],
        Kind::Unauthorized,
        "This software has been blacklisted by ScreenScraper (not compliant, or an outdated \
         version).",
    ),
    (
        &["totalement fermé", "totalement ferme"],
        Kind::Unavailable,
        "The API is closed: the server has serious problems.",
    ),
    (
        &["fermé pour les non membres", "ferme pour les non membres", "closed for non"],
        Kind::Retry,
        "The API is closed to non-members and inactive members for now: the server is busy.",
    ),
    (
        &["threads par minute", "threads per minute"],
        Kind::Retry,
        "The account's threads per minute are used up: requests must slow down.",
    ),
    (&["leecher"], Kind::Retry, "The threads allowed to non-contributing users are all in use."),
    (
        &["nombre de threads autoris", "maximum threads"],
        Kind::Retry,
        "The account's threads are all in use: requests must slow down.",
    ),
    (
        &["votre quota de scrape", "quota"],
        Kind::Quota,
        "The daily scrape quota is used up; it starts again tomorrow.",
    ),
    (
        &["faite du tri", "faites du tri"],
        Kind::Quota,
        "Too many unrecognised ROMs today; ScreenScraper asks to tidy the files and try again \
         tomorrow.",
    ),
];

/// What a status means when its text says nothing more (the API doc's table).
fn by_status(code: u16) -> Option<(Kind, &'static str)> {
    Some(match code {
        400 => (Kind::Other, "The request was malformed."),
        401 => (Kind::Retry, "The API is closed to non-members for now: the server is busy."),
        403 => (Kind::Unauthorized, "Login error: the developer credentials were refused."),
        404 => (Kind::NotFound, "Not found."),
        423 => (Kind::Unavailable, "The API is closed: the server has serious problems."),
        426 => (Kind::Unauthorized, "This software has been blacklisted by ScreenScraper."),
        429 => (Kind::Retry, "The account's threads are all in use: requests must slow down."),
        430 => (Kind::Quota, "The daily scrape quota is used up; it starts again tomorrow."),
        431 => (Kind::Quota, "Too many unrecognised ROMs today; try again tomorrow."),
        _ => return None,
    })
}

/// The kind and English words of a message, from its text, else its status.
pub(crate) fn translate(status: u16, body: &str) -> (Kind, String) {
    let lower = body.to_lowercase();
    if let Some((_, kind, english)) =
        MESSAGES.iter().find(|(needles, _, _)| needles.iter().any(|n| lower.contains(n)))
    {
        return (*kind, (*english).to_owned());
    }
    if let Some((kind, english)) = by_status(status) {
        return (kind, english.to_owned());
    }
    let shown: String = body.trim().chars().take(120).collect();
    let english = if shown.starts_with('<') || shown.is_empty() {
        format!("Unexpected answer (HTTP {status}).")
    } else {
        format!("Unexpected answer (HTTP {status}): {shown}")
    };
    // A server error is worth trying again.
    let kind = if (500..600).contains(&status) { Kind::Unavailable } else { Kind::Other };
    (kind, english)
}

/// What a lookup's answer is, once it is not an error.
#[derive(Debug, PartialEq)]
pub(crate) enum Answer {
    /// A game (or not-a-game) in XML.
    Xml(String),
    /// No game matches.
    NotFound,
    /// The user account was refused: ask again as a guest.
    UserRefused,
}

/// Whether an answer refuses the user account (not the developer credentials): "Erreur de
/// login : Vérifier les identifiants utilisateurs !".
fn refuses_user(body: &str) -> bool {
    body.to_lowercase().contains("identifiants utilisateur")
}

/// Sorts a lookup's answer: an XML game, or what its text and status mean, in English.
pub(crate) fn classify(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
    body: String,
) -> Try<Answer> {
    if status.is_success() && body.trim_start().starts_with('<') {
        return Try::Done(Answer::Xml(body));
    }
    if refuses_user(&body) {
        return Try::Done(Answer::UserRefused);
    }
    let (kind, english) = translate(status.as_u16(), &body);
    if !body.trim().is_empty() && !body.trim_start().starts_with('<') {
        tracing::debug!(status = status.as_u16(), text = %body.trim().chars().take(200).collect::<String>(), "ScreenScraper said");
    }
    by_kind(kind, english, headers, Answer::NotFound)
}

/// What a kind of answer comes to, `found_nothing` for not found.
fn by_kind<T>(
    kind: Kind,
    english: String,
    headers: &reqwest::header::HeaderMap,
    found_nothing: T,
) -> Try<T> {
    match kind {
        Kind::NotFound => Try::Done(found_nothing),
        Kind::Retry | Kind::Unavailable => {
            Try::Transient { reason: english, after: retry_after(headers) }
        }
        Kind::Unauthorized => Try::Refused(english),
        Kind::Quota => Try::Quota(english),
        // A request that was wrong, or a 200 with text no table knows: this one fails.
        Kind::Other => Try::Final(english),
    }
}

/// A source's state from a refusal.
fn unavailable(r: Refused) -> SourceState {
    match r {
        Refused::Paused { until, reason } => SourceState::Paused { until, reason },
        Refused::Stopped { reason } => SourceState::Stopped { reason },
    }
}

/// ScreenScraper's HTTP client: its credentials, its account as last described, and its gate.
#[derive(Debug)]
pub(crate) struct Client {
    pub(crate) base: String,
    credentials: Credentials,
    http: reqwest::Client,
    /// The pause between request starts when the account gives no per-minute limit.
    delay: Duration,
    /// Requests open at once: at most this many (0: as many as the account allows).
    thread_cap: usize,
    pub(crate) gate: Gate,
    quota: Mutex<Option<Quota>>,
    account: Mutex<Option<Account>>,
    /// ScreenScraper refused the user account: requests go on as a guest, without it.
    user_refused: AtomicBool,
}

impl Client {
    pub(crate) fn new(
        base: String,
        credentials: Credentials,
        http: reqwest::Client,
        delay: Duration,
        thread_cap: usize,
    ) -> Self {
        Self {
            base,
            credentials,
            http,
            delay,
            thread_cap,
            // One request at a time until the account says more.
            gate: Gate::new(1, delay),
            quota: Mutex::new(None),
            account: Mutex::new(None),
            user_refused: AtomicBool::new(false),
        }
    }

    pub(crate) fn account(&self) -> Option<Account> {
        self.account.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn quota(&self) -> Option<Quota> {
        self.quota.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Requests open at once: the account's threads (one until it is known), capped.
    pub(crate) fn threads(&self) -> usize {
        let allowed = self.account().and_then(|a| a.threads).unwrap_or(1).max(1) as usize;
        match self.thread_cap {
            0 => allowed,
            cap => allowed.min(cap),
        }
    }

    /// The pause between request starts: the account's per-minute limit spread evenly, else
    /// the configured delay.
    pub(crate) fn interval(&self) -> Duration {
        match self.account().and_then(|a| a.requests_per_minute) {
            Some(n) if n > 0 => Duration::from_secs(60) / n,
            _ => self.delay,
        }
    }

    /// Keeps the account and quota an answer carries, and resizes the gate to fit.
    pub(crate) fn learn(&self, xml: &str) {
        if let Some(q) = parse::quota(xml) {
            *self.quota.lock().unwrap_or_else(|e| e.into_inner()) = Some(q);
        }
        let Some(new) = parse::account(xml) else { return };
        {
            // Answers carry more or less of the account: keep what an answer leaves out.
            let mut known = self.account.lock().unwrap_or_else(|e| e.into_inner());
            let old = known.take().unwrap_or_default();
            let mut details = new.details;
            for d in old.details {
                if !details.iter().any(|n| n.key == d.key) {
                    details.push(d);
                }
            }
            *known = Some(Account {
                user: new.user.or(old.user),
                threads: new.threads.or(old.threads),
                requests_per_minute: new.requests_per_minute.or(old.requests_per_minute),
                requests_per_day: new.requests_per_day.or(old.requests_per_day),
                details,
            });
        }
        self.gate.limiter.resize(self.threads());
        self.gate.limiter.set_interval(self.interval());
    }

    /// The credentials and software name every request carries.
    fn identity(&self) -> Vec<(&'static str, String)> {
        let c = &self.credentials;
        let mut query: Vec<(&str, String)> = vec![
            ("devid", c.dev_id.clone()),
            ("devpassword", c.dev_password.clone()),
            ("softname", concat!("SovEmu ", env!("CARGO_PKG_VERSION")).to_owned()),
            ("output", "xml".to_owned()),
        ];
        if let Some((user, password)) = self.user() {
            query.push(("ssid", user.clone()));
            query.push(("sspassword", password.clone()));
        }
        query
    }

    /// The user account to sign requests with: none for a guest, or once ScreenScraper refused it.
    pub(crate) fn user(&self) -> Option<&(String, String)> {
        self.credentials.user.as_ref().filter(|_| !self.user_refused.load(Ordering::SeqCst))
    }

    pub(crate) fn refuse_user(&self) {
        self.user_refused.store(true, Ordering::SeqCst);
    }

    /// A media URL a lookup gave, with this account's credentials added again.
    pub(crate) fn authorize(&self, url: &str) -> String {
        let Ok(mut parsed) = reqwest::Url::parse(&strip_credentials(url)) else {
            return url.to_owned();
        };
        {
            let mut query = parsed.query_pairs_mut();
            for (k, v) in self.identity().into_iter().filter(|(k, _)| CREDENTIAL_PARAMS.contains(k))
            {
                query.append_pair(k, &v);
            }
        }
        parsed.into()
    }

    /// Asks `endpoint` (`jeuInfos.php`, `ssuserInfos.php`) with the credentials and `query`,
    /// through the gate.
    pub(crate) async fn ask(
        &self,
        endpoint: &str,
        query: &[(&str, String)],
        progress: Progress<'_>,
    ) -> Result<Answer, MetaError> {
        let url = format!("{}/{endpoint}", self.base);
        progress(Step::Waiting);
        let ended = self
            .gate
            .run(
                || {
                    let mut q = self.identity();
                    q.extend(query.iter().map(|(k, v)| (*k, v.clone())));
                    let request = self.http.get(&url).query(&q).timeout(LOOKUP_TIMEOUT);
                    progress(Step::Asking);
                    async move {
                        let response = match request.send().await {
                            Ok(r) => r,
                            Err(e) => {
                                return Try::Transient {
                                    reason: format!("no answer ({})", e.without_url()),
                                    after: None,
                                };
                            }
                        };
                        let (status, headers) = (response.status(), response.headers().clone());
                        match response.text().await {
                            Ok(body) => classify(status, &headers, body),
                            Err(e) => Try::Transient {
                                reason: format!("no answer ({})", e.without_url()),
                                after: None,
                            },
                        }
                    }
                },
                &|| progress(Step::Waiting),
            )
            .await;
        match ended {
            Ended::Done(answer, _slot) => Ok(answer),
            Ended::Failed(reason) => Err(MetaError::Failed(reason)),
            Ended::Refused(r) => Err(MetaError::Unavailable(unavailable(r))),
        }
    }

    /// Fetches a media file a lookup gave, through the gate; its slot is held until the body
    /// is read.
    pub(crate) async fn media(
        &self,
        media: &MediaRef,
        kind: MediaKind,
        max_px: Option<u32>,
    ) -> Result<MediaStream, MediaError> {
        let url =
            sized(&self.authorize(media.as_str()), if kind.is_picture() { max_px } else { None });
        let ended = self
            .gate
            .run(
                || {
                    let request = self.http.get(&url).timeout(MEDIA_TIMEOUT);
                    async move {
                        let response =
                            match tokio::time::timeout(MEDIA_FIRST_BYTE, request.send()).await {
                                Ok(Ok(r)) => r,
                                Ok(Err(e)) => {
                                    return Try::Transient {
                                        reason: format!("no answer ({})", e.without_url()),
                                        after: None,
                                    };
                                }
                                Err(_) => {
                                    return Try::Transient {
                                        reason: "no answer (timed out)".into(),
                                        after: None,
                                    };
                                }
                            };
                        media_answer(response).await
                    }
                },
                &|| {},
            )
            .await;
        match ended {
            Ended::Done(response, slot) => Ok(MediaStream::new(response, MEDIA_IDLE, Some(slot))),
            Ended::Failed(reason) => Err(MediaError::Failed(reason)),
            Ended::Refused(r) => Err(MediaError::Unavailable(unavailable(r))),
        }
    }
}

/// Whether a media answer is a file: an error status, or text where a file should be (a refusal
/// or `NOMEDIA`, often with a 200), is sorted as a lookup's would be.
async fn media_answer(response: reqwest::Response) -> Try<reqwest::Response> {
    let status = response.status();
    let textual = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|t| t.to_str().ok())
        .is_some_and(|t| t.starts_with("text/") || t.contains("html") || t.contains("xml"));
    if status.is_success() && !textual {
        return Try::Done(response);
    }
    let headers = response.headers().clone();
    let body = response.text().await.unwrap_or_default();
    let (kind, english) = translate(status.as_u16(), &body);
    match kind {
        Kind::NotFound => Try::Final(english),
        _ => match by_kind(kind, english, &headers, ()) {
            Try::Done(()) => Try::Final("Not found.".into()),
            Try::Transient { reason, after } => Try::Transient { reason, after },
            Try::Final(r) => Try::Final(r),
            Try::Quota(r) => Try::Quota(r),
            Try::Refused(r) => Try::Refused(r),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;
    use reqwest::header::HeaderMap;

    fn kind_of(t: Try<Answer>) -> &'static str {
        match t {
            Try::Done(Answer::Xml(_)) => "xml",
            Try::Done(Answer::NotFound) => "not found",
            Try::Done(Answer::UserRefused) => "user refused",
            Try::Transient { .. } => "transient",
            Try::Final(_) => "final",
            Try::Quota(_) => "quota",
            Try::Refused(_) => "refused",
        }
    }

    #[test]
    fn sorts_answers_by_status_and_text() {
        let code = |c| StatusCode::from_u16(c).unwrap();
        let h = HeaderMap::new();
        let of = |s, b: &str| kind_of(classify(s, &h, b.to_owned()));
        assert_eq!(of(StatusCode::OK, "<Data/>"), "xml");
        assert_eq!(
            of(StatusCode::NOT_FOUND, "Erreur : Rom/Iso/Dossier non trouvée !"),
            "not found"
        );
        assert_eq!(of(StatusCode::OK, "Erreur : Jeu non trouvée !"), "not found");
        assert_eq!(of(code(401), "API fermé pour les non membres"), "transient");
        assert_eq!(of(code(429), ""), "transient");
        assert_eq!(of(StatusCode::OK, "Le nombre maximum threads est atteint"), "transient");
        assert_eq!(
            of(code(403), "Erreur de login : Vérifier vos identifiants développeur !"),
            "refused"
        );
        assert_eq!(
            of(code(403), "Erreur de login : Vérifier les identifiants utilisateurs !"),
            "user refused"
        );
        assert_eq!(of(StatusCode::OK, "Le logiciel de scrape utilisé a été blacklisté"), "refused");
        assert_eq!(of(code(423), "API totalement fermé"), "transient");
        assert_eq!(of(code(430), "Votre quota de scrape est dépassé"), "quota");
        assert_eq!(of(code(431), ""), "quota");
        assert_eq!(of(StatusCode::BAD_GATEWAY, "<html>"), "transient", "a server error");
        assert_eq!(of(StatusCode::OK, "something else"), "final");
    }

    #[test]
    fn every_documented_message_is_understood_in_english() {
        // The API doc's error table (webapi2.php), verbatim, and the texts other scrapers match.
        let cases: &[(u16, &str, Kind)] = &[
            (400, "problème avec l'url", Kind::Other),
            (400, "Il manque des champs obligatoires dans l'url", Kind::Other),
            (
                400,
                "Erreur dans le nom du fichier rom : celui-ci contient un chemin d'accés",
                Kind::Other,
            ),
            (400, "Champ crc, md5 ou sha1 erroné", Kind::Other),
            (400, "Problème dans le nom du fichier rom", Kind::Other),
            (401, "API fermé pour les non membres ou les membres inactifs", Kind::Retry),
            (200, "API closed for non-registered members", Kind::Retry),
            (403, "Erreur de login : Vérifier vos identifiants développeur !", Kind::Unauthorized),
            // Not in the doc's table: what ssuserInfos.php answers without a user account.
            (403, "Erreur de login : Vérifier les identifiants utilisateurs !", Kind::Unauthorized),
            (404, "Erreur : Jeu non trouvée !", Kind::NotFound),
            (404, "Erreur : Rom/Iso/Dossier non trouvée !", Kind::NotFound),
            (200, "NOMEDIA", Kind::NotFound),
            (423, "API totalement fermé", Kind::Unavailable),
            (
                426,
                "Le logiciel de scrape utilisé a été blacklisté (non conforme / version obsolète)",
                Kind::Unauthorized,
            ),
            (429, "Le nombre de threads autorisé pour le membre est atteint", Kind::Retry),
            (
                429,
                "Le nombre de threads par minute autorisé pour le membre est atteint",
                Kind::Retry,
            ),
            (429, "The maximum threads allowed to leecher users is already used", Kind::Retry),
            (429, "The maximum threads is already used", Kind::Retry),
            (430, "Votre quota de scrape est dépassé pour aujourd'hui !", Kind::Quota),
            (431, "Faite du tri dans vos fichiers roms et repassez demain !", Kind::Quota),
        ];
        let french = ["é", "è", "erreur", "fermé", "dépassé", "trouvée", "vos ", " du "];
        for (status, text, kind) in cases {
            let (got, english) = translate(*status, text);
            assert_eq!(got, *kind, "{text}");
            let lower = english.to_lowercase();
            assert!(!french.iter().any(|f| lower.contains(f)), "{text} → {english}");
            // The same text with a 200 means the same (ScreenScraper often sends one).
            assert_eq!(translate(200, text).0, *kind, "{text} with a 200");
        }
        // Bare statuses, and text no table knows.
        assert_eq!(translate(430, "").0, Kind::Quota);
        assert_eq!(translate(429, "").0, Kind::Retry);
        assert_eq!(translate(502, "<html>").1, "Unexpected answer (HTTP 502).");
    }

    fn client(user: Option<(&str, &str)>) -> Client {
        Client::new(
            super::super::DEFAULT_BASE.into(),
            Credentials {
                dev_id: "dev2".into(),
                dev_password: "pw2".into(),
                user: user.map(|(u, p)| (u.into(), p.into())),
            },
            reqwest::Client::new(),
            Duration::from_millis(1200),
            0,
        )
    }

    #[test]
    fn media_urls_are_stored_without_credentials_and_fetched_with_them() {
        let url = "https://neoclone.screenscraper.fr/api2/mediaJeu.php?devid=dev&devpassword=pw\
                   &softname=SovEmu&ssid=me&sspassword=secret&systemeid=3&jeuid=1234\
                   &media=box-2D(us)";
        let stored = strip_credentials(url);
        assert!(!stored.contains("pw") && !stored.contains("secret") && !stored.contains("ssid"));
        assert!(stored.contains("jeuid=1234") && stored.contains("softname=SovEmu"), "{stored}");
        assert_eq!(
            strip_credentials("https://x.invalid/box%20us.png"),
            "https://x.invalid/box%20us.png"
        );
        let c = client(Some(("me2", "secret2")));
        let signed = reqwest::Url::parse(&c.authorize(&stored)).unwrap();
        let q: std::collections::HashMap<_, _> = signed.query_pairs().into_owned().collect();
        assert_eq!(
            (q["devid"].as_str(), q["devpassword"].as_str(), q["ssid"].as_str()),
            ("dev2", "pw2", "me2")
        );
        assert_eq!(q["sspassword"], "secret2");
        assert_eq!((q["jeuid"].as_str(), q["media"].as_str()), ("1234", "box-2D(us)"));
        // A refused user account is not sent with media either.
        c.refuse_user();
        let guest = c.authorize(&stored);
        assert!(!guest.contains("ssid") && guest.contains("devid=dev2"), "{guest}");
        let dbg = format!("{:?}", c);
        assert!(!dbg.contains("pw2") && !dbg.contains("secret2"), "{dbg}");
    }

    #[test]
    fn images_are_asked_for_at_their_size_and_videos_as_they_are() {
        let image = "https://x.invalid/api2/mediaJeu.php?jeuid=1&media=box-2D(us)&maxwidth=50";
        let q = |url: &str| -> std::collections::HashMap<String, String> {
            reqwest::Url::parse(url).unwrap().query_pairs().into_owned().collect()
        };
        let big = sized(image, Some(1000));
        assert_eq!((q(&big)["maxwidth"].as_str(), q(&big)["maxheight"].as_str()), ("1000", "1000"));
        assert_eq!(q(&big)["media"], "box-2D(us)");
        assert_eq!(sized(image, None), image, "full size");
        let video = "https://x.invalid/api2/mediaVideoJeu.php?media=video";
        assert_eq!(sized(video, Some(1000)), video, "videos are not scaled");
    }

    #[tokio::test]
    async fn learns_the_account_and_sizes_the_gate_from_it() {
        let xml = "<Data><ssuser><id>someone</id><niveau>1</niveau><contribution>2</contribution>\
                   <maxthreads>2</maxthreads><maxdownloadspeed>128</maxdownloadspeed>\
                   <requeststoday>5</requeststoday><requestskotoday>1</requestskotoday>\
                   <maxrequestsperdmin>40</maxrequestsperdmin>\
                   <maxrequestsperday>20000</maxrequestsperday>\
                   <maxrequestskoperday>2000</maxrequestskoperday></ssuser></Data>";
        let fresh = client(None);
        assert_eq!((fresh.threads(), fresh.interval()), (1, Duration::from_millis(1200)));
        let learnt = client(None);
        learnt.learn(xml);
        assert_eq!(learnt.threads(), 2, "the account's threads");
        assert_eq!(learnt.gate.limiter.threads(), 2);
        assert_eq!(learnt.interval(), Duration::from_millis(1500), "40 a minute, evenly");
        assert_eq!(learnt.gate.limiter.interval(), Duration::from_millis(1500));
        assert_eq!(learnt.quota().unwrap().requests_today, 5);
        // A later answer with less of the account keeps what was learnt.
        learnt.learn("<Data><ssuser><requeststoday>6</requeststoday></ssuser></Data>");
        assert_eq!(learnt.threads(), 2);
        assert_eq!(learnt.account().unwrap().detail("level"), Some("1"));
        let capped = Client::new(
            "x".into(),
            Credentials { dev_id: "d".into(), dev_password: "p".into(), user: None },
            reqwest::Client::new(),
            Duration::ZERO,
            1,
        );
        capped.learn(xml);
        assert_eq!(capped.threads(), 1, "capped by the setting");
        assert_eq!(capped.gate.limiter.threads(), 1);
    }
}

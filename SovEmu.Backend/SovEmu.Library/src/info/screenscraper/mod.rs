//! ScreenScraper (screenscraper.fr): the database retro frontends scrape from.
//!
//! `jeuInfos.php` identifies a game by MD5 + size + file name within a system (or by its own id
//! once known) and answers in XML ([`parse`]). Every answer carries the account (`ssuser`): its
//! limits size the source's gate (threads, pacing), and `ssuserInfos.php` reads it without
//! spending a lookup ([`Provider::prepare`]). Requests, credentials and what answers mean are
//! [`client`]'s.
//!
//! Only [`ScreenScraper::new`], [`Settings`] and [`Credentials`] are public: the server sees a
//! [`Provider`].

mod client;
mod parse;

use std::time::Duration;

pub use client::Credentials;

use crate::info::{
    Account, BoxFuture, Found, LookupInput, MediaError, MediaKind, MediaRef, MediaStream,
    MetaError, Progress, Provider, Quota, SourceState,
};
use client::{Answer, Client};

pub const DEFAULT_BASE: &str = "https://api.screenscraper.fr/api2";

/// How ScreenScraper is asked.
#[derive(Debug, Clone)]
pub struct Settings {
    /// The API's base URL (`SovEmu__Metadata__ScreenScraper__Url`).
    pub base: String,
    pub credentials: Credentials,
    /// Region and language preferences, most preferred first (empty: the defaults).
    pub regions: Vec<String>,
    pub languages: Vec<String>,
    /// The pause between request starts when the account gives no per-minute limit
    /// (ScreenScraper asks for about a second on free accounts).
    pub delay: Duration,
    /// At most this many requests open at once, below what the account allows (0: no cap).
    pub threads: usize,
}

impl Settings {
    /// The defaults, with developer credentials and no user account.
    pub fn new(dev_id: impl Into<String>, dev_password: impl Into<String>) -> Self {
        Self {
            base: DEFAULT_BASE.to_owned(),
            credentials: Credentials {
                dev_id: dev_id.into(),
                dev_password: dev_password.into(),
                user: None,
            },
            regions: Vec::new(),
            languages: Vec::new(),
            delay: Duration::from_millis(1200),
            threads: 0,
        }
    }
}

#[derive(Debug)]
pub struct ScreenScraper {
    client: Client,
    regions: Vec<String>,
    languages: Vec<String>,
}

/// The note an admin sees when ScreenScraper refuses the user account.
const USER_REFUSED: &str = "ScreenScraper did not accept the user account \
    (SovEmu__Metadata__ScreenScraper__Username, SovEmu__Metadata__ScreenScraper__Password): \
    looking games up as a guest, with a guest's limits";

impl ScreenScraper {
    pub fn new(settings: Settings, http: reqwest::Client) -> Self {
        let clean = |v: Vec<String>, default: &[&str]| -> Vec<String> {
            let v: Vec<String> =
                v.into_iter().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
            if v.is_empty() { default.iter().map(|s| (*s).to_owned()).collect() } else { v }
        };
        Self {
            regions: clean(settings.regions, parse::DEFAULT_REGIONS),
            languages: clean(settings.languages, parse::DEFAULT_LANGUAGES),
            client: Client::new(
                settings.base,
                settings.credentials,
                http,
                settings.delay,
                settings.threads,
            ),
        }
    }

    /// Reads the account (`ssuserInfos.php`), which spends no lookup. It needs a user account
    /// (without one ScreenScraper answers "check the user credentials"), so a guest skips it and
    /// learns its limits from the lookups' own answers. A user account ScreenScraper refuses is
    /// noted, and lookups go on as a guest.
    async fn check_account(&self) -> Result<Vec<String>, MetaError> {
        if self.client.user().is_none() {
            return Ok(Vec::new());
        }
        match self.client.ask("ssuserInfos.php", &[], &|_| {}).await {
            Ok(Answer::Xml(body)) => {
                self.client.learn(&body);
                if self.client.account().is_some_and(|a| a.detail("level") == Some("0")) {
                    self.client.refuse_user();
                    return Ok(vec![USER_REFUSED.to_owned()]);
                }
                Ok(Vec::new())
            }
            Ok(Answer::UserRefused) => {
                self.client.refuse_user();
                Ok(vec![USER_REFUSED.to_owned()])
            }
            // Not every server answers it (mirrors, older ones): the first lookup tells instead.
            Ok(Answer::NotFound) | Err(MetaError::Failed(_)) => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    /// The query for `input`: by the game's id once known, else by the file.
    fn query(system: u32, input: &LookupInput) -> Vec<(&'static str, String)> {
        let mut query = vec![("systemeid", system.to_string())];
        if let Some(id) = input.known_ids.get("screenscraper") {
            query.push(("gameid", id.clone()));
        } else {
            query.push(("romtype", "rom".to_owned()));
            query.push(("romnom", input.file_name.clone()));
            query.push(("romtaille", input.size.to_string()));
            if let Some(md5) = &input.md5 {
                query.push(("md5", md5.clone()));
            }
        }
        query
    }

    async fn look_up(
        &self,
        input: &LookupInput,
        progress: Progress<'_>,
    ) -> Result<Option<Found>, MetaError> {
        let Some(system) = parse::system_id(&input.system) else { return Ok(None) };
        let query = Self::query(system, input);
        loop {
            match self.client.ask("jeuInfos.php", &query, progress).await? {
                Answer::Xml(body) => {
                    self.client.learn(&body);
                    return Ok(parse::parse_with(&body, &self.regions, &self.languages)
                        .map(|info| Found { info, id: parse::game_id(&body) }));
                }
                Answer::NotFound => return Ok(None),
                // The user account refused mid-job: ask again as a guest.
                Answer::UserRefused if self.client.user().is_some() => {
                    tracing::warn!("ScreenScraper refused the user account: going on as a guest");
                    self.client.refuse_user();
                }
                Answer::UserRefused => {
                    return Err(MetaError::Failed(
                        "Login error: the credentials were refused.".into(),
                    ));
                }
            }
        }
    }
}

impl Provider for ScreenScraper {
    fn id(&self) -> &'static str {
        "screenscraper"
    }

    fn name(&self) -> &'static str {
        "ScreenScraper"
    }

    fn wants_md5(&self) -> bool {
        true
    }

    fn media_kinds(&self) -> &'static [MediaKind] {
        &MediaKind::ALL
    }

    fn prepare(&self) -> BoxFuture<'_, Result<Vec<String>, MetaError>> {
        Box::pin(self.check_account())
    }

    fn has_accounts(&self) -> bool {
        true
    }

    fn account(&self) -> Option<Account> {
        // A guest's account is the one answers describe, without a user name.
        self.client.account().map(|mut a| {
            if self.client.user().is_none() {
                a.user = None;
            }
            a
        })
    }

    fn quota(&self) -> Option<Quota> {
        self.client.quota()
    }

    fn state(&self) -> SourceState {
        self.client.gate.breaker.state()
    }

    fn threads(&self) -> usize {
        self.client.threads()
    }

    fn lookup<'a>(
        &'a self,
        input: &'a LookupInput,
        progress: Progress<'a>,
    ) -> BoxFuture<'a, Result<Option<Found>, MetaError>> {
        Box::pin(self.look_up(input, progress))
    }

    fn fetch_media<'a>(
        &'a self,
        media: &'a MediaRef,
        kind: MediaKind,
        max_px: Option<u32>,
    ) -> BoxFuture<'a, Result<MediaStream, MediaError>> {
        Box::pin(self.client.media(media, kind, max_px))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_by_game_id_once_known() {
        let mut input = LookupInput {
            system: "nes".into(),
            title: "Castlevania".into(),
            file_name: "Castlevania (USA).nes".into(),
            size: 131088,
            md5: Some("abc".into()),
            known_ids: Default::default(),
        };
        let keys =
            |q: Vec<(&'static str, String)>| q.into_iter().map(|(k, _)| k).collect::<Vec<_>>();
        let by_file = keys(ScreenScraper::query(3, &input));
        assert!(by_file.contains(&"md5") && by_file.contains(&"romnom"), "{by_file:?}");
        assert!(!by_file.contains(&"gameid"));
        input.known_ids.insert("screenscraper".into(), "1234".into());
        let by_id = keys(ScreenScraper::query(3, &input));
        assert!(by_id.contains(&"gameid") && !by_id.contains(&"md5"), "{by_id:?}");
    }

    #[test]
    fn settings_keep_the_defaults_unless_given() {
        let ss = ScreenScraper::new(Settings::new("d", "p"), reqwest::Client::new());
        assert_eq!(ss.regions[0], "us");
        let mut s = Settings::new("d", "p");
        s.regions = vec![" JP ".into(), "".into()];
        let ss = ScreenScraper::new(s, reqwest::Client::new());
        assert_eq!(ss.regions, ["jp"]);
        assert_eq!(ss.media_kinds().len(), 4);
    }

    /// A ScreenScraper media endpoint that answers `answers` in turn (status, content type,
    /// body), and the queries it was sent.
    async fn mock(
        answers: Vec<(u16, &'static str, &'static [u8])>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use axum::extract::RawQuery;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let (log, answers) = (seen.clone(), std::sync::Arc::new(std::sync::Mutex::new(answers)));
        let app = axum::Router::new().route(
            "/api2/mediaVideoJeu.php",
            axum::routing::get(move |RawQuery(q): RawQuery| {
                let (log, answers) = (log.clone(), answers.clone());
                async move {
                    log.lock().unwrap().push(q.unwrap_or_default());
                    let mut a = answers.lock().unwrap();
                    let (status, kind, body) = if a.len() > 1 { a.remove(0) } else { a[0] };
                    (
                        axum::http::StatusCode::from_u16(status).unwrap(),
                        [(axum::http::header::CONTENT_TYPE, kind)],
                        body.to_vec(),
                    )
                }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, seen)
    }

    fn quick(base: &str) -> ScreenScraper {
        let mut settings = Settings::new("dev", "secretpw");
        settings.base = format!("{base}/api2");
        settings.credentials.user = Some(("me".into(), "mine".into()));
        settings.delay = Duration::ZERO;
        let mut ss = ScreenScraper::new(settings, reqwest::Client::new());
        ss.client.gate.policy.waits = vec![Duration::from_millis(5); 3];
        ss
    }

    async fn read(mut stream: MediaStream) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(c) = stream.chunk().await.unwrap() {
            out.extend_from_slice(&c);
        }
        out
    }

    const MP4: &[u8] = b"\0\0\0\x18ftypisom";

    #[tokio::test]
    async fn fetches_media_with_credentials_retrying_a_busy_answer() {
        let (base, seen) = mock(vec![(429, "text/plain", b""), (200, "video/mp4", MP4)]).await;
        let ss = quick(&base);
        let media = MediaRef::new(format!("{base}/api2/mediaVideoJeu.php?jeuid=1&media=video"));
        let stream = ss.fetch_media(&media, MediaKind::Video, Some(1000)).await.unwrap();
        assert_eq!(read(stream).await, MP4);
        let sent = seen.lock().unwrap().clone();
        assert_eq!(sent.len(), 2, "the 429 was tried again");
        assert!(
            sent[1].contains("devpassword=secretpw") && sent[1].contains("ssid=me"),
            "{sent:?}"
        );
        assert!(!sent[1].contains("maxwidth"), "videos are not scaled");
        assert_eq!(ss.state(), SourceState::Ready);
    }

    #[tokio::test]
    async fn a_missing_file_fails_at_once_and_a_quota_pauses_the_source() {
        let (base, seen) = mock(vec![(200, "text/html", b"NOMEDIA")]).await;
        let ss = quick(&base);
        let media = MediaRef::new(format!("{base}/api2/mediaVideoJeu.php?media=video"));
        let e = ss.fetch_media(&media, MediaKind::Video, None).await.unwrap_err();
        assert_eq!(e, MediaError::Failed("ScreenScraper has no such file.".into()));
        assert_eq!(seen.lock().unwrap().len(), 1, "not tried again");
        assert!(!e.to_string().contains("secretpw"));

        let (base, _) = mock(vec![(430, "text/plain", b"Votre quota de scrape est depasse")]).await;
        let ss = quick(&base);
        let media = MediaRef::new(format!("{base}/api2/mediaVideoJeu.php?media=video"));
        let e = ss.fetch_media(&media, MediaKind::Video, None).await.unwrap_err();
        assert!(matches!(e, MediaError::Unavailable(SourceState::Paused { .. })), "{e:?}");
        assert!(matches!(ss.state(), SourceState::Paused { .. }));
        // Paused: nothing more is sent until the reset.
        let again = ss.fetch_media(&media, MediaKind::Video, None).await.unwrap_err();
        assert!(matches!(again, MediaError::Unavailable(_)));
    }

    #[tokio::test]
    async fn no_answer_never_names_the_url() {
        // Nothing listens on port 1.
        let ss = quick("http://127.0.0.1:1");
        let media = MediaRef::new("http://127.0.0.1:1/api2/mediaVideoJeu.php?media=video");
        let e = ss.fetch_media(&media, MediaKind::Video, None).await.unwrap_err().to_string();
        assert!(e.starts_with("no answer ("), "{e}");
        assert!(!e.contains("secretpw") && !e.contains("mine") && !e.contains("api2"), "{e}");
    }
}

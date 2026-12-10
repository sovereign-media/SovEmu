//! Game information services: what each knows about a game ([`GameInfo`]) and the clients that
//! ask them. Every source is a [`Provider`], and everything specific to one stays behind it: how
//! it is asked, its credentials, its limits and how it fails, and how its media are fetched
//! ([`Provider::fetch_media`]). The server knows none by name: [`build`] makes the configured
//! ones, and a source can be replaced or added by changing only this crate.
//!
//! - [`fbneo`]: FinalBurn Neo's own DATs, for arcade and Neo Geo sets. No account needed.
//! - [`screenscraper`]: ScreenScraper, by MD5 + size + file name. Needs developer credentials.
//!
//! Every request a source makes goes through its [`resilience::Gate`]: its account's threads and
//! pacing, retries of transient failures, and a circuit breaker that pauses it.

pub mod fbneo;
pub(crate) mod resilience;
pub mod screenscraper;

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use md5::{Digest, Md5};

/// Where a source keeps one of a game's pictures or its video: given by the source in
/// [`GameInfo`], stored as it is, and handed back to the same source to fetch it
/// ([`Provider::fetch_media`]). Only that source knows what it means; it never holds a
/// credential.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MediaRef(String);

impl MediaRef {
    pub fn new(handle: impl Into<String>) -> Self {
        Self(handle.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A kind of media a game has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaKind {
    /// Front box art.
    BoxArt,
    /// A screenshot, shown behind the game.
    Screenshot,
    /// The game's logo.
    Marquee,
    /// A gameplay video (MP4).
    Video,
}

impl MediaKind {
    pub const ALL: [MediaKind; 4] =
        [MediaKind::BoxArt, MediaKind::Screenshot, MediaKind::Marquee, MediaKind::Video];

    /// As it is stored: `box_art`, `screenshot`, `marquee`, `video`.
    pub fn key(self) -> &'static str {
        match self {
            MediaKind::BoxArt => "box_art",
            MediaKind::Screenshot => "screenshot",
            MediaKind::Marquee => "marquee",
            MediaKind::Video => "video",
        }
    }

    pub fn from_key(key: &str) -> Option<MediaKind> {
        MediaKind::ALL.into_iter().find(|k| k.key() == key)
    }

    /// A picture (not a video).
    pub fn is_picture(self) -> bool {
        self != MediaKind::Video
    }
}

/// What a source knows about a game. Every field is optional; sources fill each other's gaps.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GameInfo {
    pub title: Option<String>,
    pub description: Option<String>,
    pub release_date: Option<String>,
    pub developer: Option<String>,
    pub publisher: Option<String>,
    pub genre: Option<String>,
    pub players: Option<String>,
    /// 0 to 1.
    pub rating: Option<f64>,
    /// The ESRB's age rating, as [`Esrb::code`] gives it (`"E10+"`).
    pub esrb: Option<String>,
    /// Ways to play ("Single player, Multiplayer (simultaneous)"), comma-separated.
    pub modes: Option<String>,
    /// The series and families it belongs to ("Castlevania"), comma-separated.
    pub series: Option<String>,
    /// Its themes ("Horror, Fantasy"), comma-separated.
    pub themes: Option<String>,
    pub box_art: Option<MediaRef>,
    /// A screenshot of the game, shown behind it (the `image` artwork).
    pub screenshot: Option<MediaRef>,
    /// Its logo (the `marquee` artwork).
    pub marquee: Option<MediaRef>,
    pub video: Option<MediaRef>,
}

impl GameInfo {
    /// Fills this one's missing fields from `other`.
    pub fn merge(&mut self, other: GameInfo) {
        macro_rules! fill {
            ($($f:ident),*) => { $( if self.$f.is_none() { self.$f = other.$f; } )* };
        }
        fill!(
            title,
            description,
            release_date,
            developer,
            publisher,
            genre,
            players,
            rating,
            esrb,
            modes,
            series,
            themes,
            box_art,
            screenshot,
            marquee,
            video
        );
    }

    /// Whether the fields a game page shows are all present.
    pub fn complete(&self) -> bool {
        self.description.is_some() && self.release_date.is_some() && self.box_art.is_some()
    }

    /// Its media of `kind`.
    pub fn media(&self, kind: MediaKind) -> Option<&MediaRef> {
        match kind {
            MediaKind::BoxArt => self.box_art.as_ref(),
            MediaKind::Screenshot => self.screenshot.as_ref(),
            MediaKind::Marquee => self.marquee.as_ref(),
            MediaKind::Video => self.video.as_ref(),
        }
    }
}

/// The ESRB's age ratings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Esrb {
    EarlyChildhood,
    Everyone,
    Everyone10Plus,
    Teen,
    Mature,
    AdultsOnly,
    RatingPending,
}

impl Esrb {
    pub const ALL: [Esrb; 7] = [
        Esrb::EarlyChildhood,
        Esrb::Everyone,
        Esrb::Everyone10Plus,
        Esrb::Teen,
        Esrb::Mature,
        Esrb::AdultsOnly,
        Esrb::RatingPending,
    ];

    /// As the ESRB writes it, and as it is stored: `EC`, `E`, `E10+`, `T`, `M`, `AO`, `RP`.
    pub fn code(self) -> &'static str {
        match self {
            Esrb::EarlyChildhood => "EC",
            Esrb::Everyone => "E",
            Esrb::Everyone10Plus => "E10+",
            Esrb::Teen => "T",
            Esrb::Mature => "M",
            Esrb::AdultsOnly => "AO",
            Esrb::RatingPending => "RP",
        }
    }

    /// Its badge's file name in a decoration set's `ratings/esrb/` (`e10` for E10+).
    pub fn file_stem(self) -> &'static str {
        match self {
            Esrb::EarlyChildhood => "ec",
            Esrb::Everyone => "e",
            Esrb::Everyone10Plus => "e10",
            Esrb::Teen => "t",
            Esrb::Mature => "m",
            Esrb::AdultsOnly => "ao",
            Esrb::RatingPending => "rp",
        }
    }

    /// A rating as a source writes it: the code in any case, with or without "ESRB" before it
    /// ("ESRB - T", "e10"), and "K-A" (Kids to Adults, the ESRB's name for E until 1998).
    pub fn parse(text: &str) -> Option<Esrb> {
        let upper = text.trim().to_ascii_uppercase();
        let code: String = upper
            .strip_prefix("ESRB")
            .unwrap_or(&upper)
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '+')
            .collect();
        match code.trim_end_matches('+') {
            "EC" => Some(Esrb::EarlyChildhood),
            "E" | "KA" => Some(Esrb::Everyone),
            "E10" => Some(Esrb::Everyone10Plus),
            "T" => Some(Esrb::Teen),
            "M" => Some(Esrb::Mature),
            "AO" => Some(Esrb::AdultsOnly),
            "RP" => Some(Esrb::RatingPending),
            _ => None,
        }
    }
}

/// A future a [`Provider`] returns (boxed, so providers can sit in one list).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What a provider is doing for the game being looked up, for the job's progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Hashing the file (the job does this, for providers that match by hash).
    Hashing,
    /// Waiting for an answer.
    Asking,
    /// Waiting before asking: pacing between requests, or before trying again.
    Waiting,
}

/// One more thing a source says about its account or quota, shown to admins as given
/// (ScreenScraper: its level, its contribution, lookups today that found nothing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detail {
    /// Stable: `level`, `contribution`, `misses_today`, …
    pub key: &'static str,
    /// For people.
    pub label: &'static str,
    pub value: String,
}

/// A service's own count of today's requests, as it reports it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Quota {
    pub requests_today: u64,
    pub max_requests_per_day: Option<u64>,
    pub details: Vec<Detail>,
}

/// What a service says about the account a source uses. Every field is optional; a service
/// reports what it knows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Account {
    /// The user name, when signed in as a user; none for a guest.
    pub user: Option<String>,
    /// Requests the account may have open at once.
    pub threads: Option<u32>,
    pub requests_per_minute: Option<u32>,
    pub requests_per_day: Option<u64>,
    pub details: Vec<Detail>,
}

impl Account {
    /// The detail `key`'s value.
    pub fn detail(&self, key: &str) -> Option<&str> {
        self.details.iter().find(|d| d.key == key).map(|d| d.value.as_str())
    }
}

/// Whether a source is asked now.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceState {
    Ready,
    /// Not asked until then (busy, or its daily quota used up), and why.
    Paused {
        until: SystemTime,
        reason: String,
    },
    /// Not asked until the server restarts (its credentials were refused), and why.
    Stopped {
        reason: String,
    },
}

/// What a provider found: the information, and the service's own id for the game, which a
/// later lookup passes back ([`LookupInput::known_ids`]) to fetch it directly.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Found {
    pub info: GameInfo,
    pub id: Option<String>,
}

/// Reports a provider's [`Step`] while it looks a game up.
pub type Progress<'a> = &'a (dyn Fn(Step) + Send + Sync);

/// A media file being fetched: its body is read a chunk at a time, and the source's request
/// slot is held until it is dropped.
#[derive(Debug)]
pub struct MediaStream {
    response: reqwest::Response,
    idle: Duration,
    _slot: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl MediaStream {
    pub(crate) fn new(
        response: reqwest::Response,
        idle: Duration,
        slot: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> Self {
        Self { response, idle, _slot: slot }
    }

    /// Its size, when the source said.
    pub fn content_length(&self) -> Option<u64> {
        self.response.content_length()
    }

    /// The next part of the body; none at its end. Waiting longer than the source allows for
    /// a part fails it.
    pub async fn chunk(&mut self) -> Result<Option<bytes::Bytes>, MediaError> {
        match tokio::time::timeout(self.idle, self.response.chunk()).await {
            Ok(Ok(chunk)) => Ok(chunk),
            Ok(Err(e)) => Err(MediaError::Failed(format!("no answer ({})", e.without_url()))),
            Err(_) => Err(MediaError::Failed("no answer (stopped sending)".into())),
        }
    }
}

/// Why a media file was not fetched.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaError {
    /// The source is paused or stopped: not tried now, and not a failed attempt.
    Unavailable(SourceState),
    /// This file failed (after the request's retries): a failed attempt, and why.
    Failed(String),
}

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(SourceState::Paused { reason, .. }) => write!(f, "paused: {reason}"),
            Self::Unavailable(SourceState::Stopped { reason }) => write!(f, "stopped: {reason}"),
            Self::Unavailable(SourceState::Ready) => f.write_str("not available"),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

/// A game-information source.
pub trait Provider: Send + Sync + std::fmt::Debug {
    /// Stable id, stored with what it found (`fbneo`, `screenscraper`).
    fn id(&self) -> &'static str;
    /// Shown to admins.
    fn name(&self) -> &'static str;
    /// Whether it matches files by MD5: the job hashes a file only for a provider that does,
    /// and only when it does not know the game's id yet.
    fn wants_md5(&self) -> bool {
        false
    }
    /// The kinds of media it has for games. A game it finds without one has none at this
    /// source (rather than not having been asked).
    fn media_kinds(&self) -> &'static [MediaKind] {
        &[]
    }
    /// Once before a job's lookups (and once at startup): checks the account and learns its
    /// limits. Returns notes for the admin (an account that was not accepted, say).
    fn prepare(&self) -> BoxFuture<'_, Result<Vec<String>, MetaError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    /// Whether it signs in with a user account (shown as a guest without one).
    fn has_accounts(&self) -> bool {
        false
    }
    /// The account it uses, as the service last described it.
    fn account(&self) -> Option<Account> {
        None
    }
    /// Today's quota as the service last reported it.
    fn quota(&self) -> Option<Quota> {
        None
    }
    /// Whether it is asked now.
    fn state(&self) -> SourceState {
        SourceState::Ready
    }
    /// Requests it takes at once: a job runs this many lookups together. The source keeps to it
    /// itself, for its lookups and downloads together.
    fn threads(&self) -> usize {
        1
    }
    /// What it knows about `input`: `Ok(None)` when it does not know the game.
    fn lookup<'a>(
        &'a self,
        input: &'a LookupInput,
        progress: Progress<'a>,
    ) -> BoxFuture<'a, Result<Option<Found>, MetaError>>;
    /// Fetches media it gave ([`GameInfo`]), a picture at most `max_px` wide and high where it
    /// can scale it.
    fn fetch_media<'a>(
        &'a self,
        media: &'a MediaRef,
        kind: MediaKind,
        max_px: Option<u32>,
    ) -> BoxFuture<'a, Result<MediaStream, MediaError>> {
        let _ = (media, kind, max_px);
        Box::pin(async { Err(MediaError::Failed("this source has no media".into())) })
    }
}

/// What a lookup knows about the file.
#[derive(Debug, Clone)]
pub struct LookupInput {
    /// SovEmu system id (`nes`, `psx`, …).
    pub system: String,
    /// The title parsed from the file name.
    pub title: String,
    /// The file name, extension included.
    pub file_name: String,
    pub size: u64,
    /// Lower-case hex MD5 of the file, when it was small enough to hash.
    pub md5: Option<String>,
    /// The game's id at each provider that found it before, by provider id.
    pub known_ids: BTreeMap<String, String>,
}

/// Why a lookup did not answer. Never carries a URL or a credential.
#[derive(Debug, Clone, PartialEq)]
pub enum MetaError {
    /// The source is paused or stopped: the game is asked again later.
    Unavailable(SourceState),
    /// This lookup failed (after its retries): the game is asked again next time.
    Failed(String),
}

impl std::fmt::Display for MetaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(SourceState::Paused { reason, .. }) => write!(f, "paused: {reason}"),
            Self::Unavailable(SourceState::Stopped { reason }) => write!(f, "stopped: {reason}"),
            Self::Unavailable(SourceState::Ready) => f.write_str("not available"),
            Self::Failed(m) => f.write_str(m),
        }
    }
}

impl From<reqwest::Error> for MetaError {
    fn from(e: reqwest::Error) -> Self {
        Self::Failed(format!("no answer ({})", e.without_url()))
    }
}

/// Files hashed for MD5 matching at most this big (disc images are matched by name and size).
const MAX_HASH_BYTES: u64 = 64 * 1024 * 1024;

pub fn md5_file(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() > MAX_HASH_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    Some(hex::encode(Md5::digest(&bytes)))
}

/// The HTTP client every source uses: a product name in the user agent, and a connect timeout.
/// Each request sets its own overall timeout (a lookup's is short, a video's long). Fails when
/// TLS can't be set up: no CA certificate could be loaded (`SSL_CERT_FILE` names a file that is
/// missing or unreadable, or the system has none).
pub fn http_client() -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .user_agent(concat!("SovEmu/", env!("CARGO_PKG_VERSION")))
        .build()
}

/// The sources there are, by id.
pub const KNOWN: &[&str] = &["fbneo", "screenscraper"];

/// What [`build`] makes the sources from.
#[derive(Debug, Clone)]
pub struct Sources {
    /// The sources to ask, in order (`SovEmu__Metadata__Sources`).
    pub ids: Vec<String>,
    /// Where FinalBurn Neo's DATs are kept.
    pub fbneo_dir: PathBuf,
    /// ScreenScraper's settings; none when there are no developer credentials.
    pub screenscraper: Option<screenscraper::Settings>,
}

/// The configured sources, in the order they are asked, and a note for each one named but not
/// usable.
pub type Built = (Vec<Arc<dyn Provider>>, Vec<String>);

/// The sources `sources.ids` names, in its order, and a note for each one named but not usable
/// (ScreenScraper without developer credentials, or every source when the server can't make
/// HTTPS connections). An unknown id is an error.
pub fn build(sources: Sources) -> Result<Built, String> {
    if let Some(other) = sources
        .ids
        .iter()
        .map(|s| s.trim().to_lowercase())
        .find(|id| !id.is_empty() && !KNOWN.contains(&id.as_str()))
    {
        return Err(format!(
            "SovEmu__Metadata__Sources: unknown source {other:?} (known: {})",
            KNOWN.join(", ")
        ));
    }
    let http = match http_client() {
        Ok(http) => http,
        Err(e) => {
            let note = format!(
                "no game information is looked up: the server can't make HTTPS connections \
                 (check SSL_CERT_FILE and the system's CA certificates): {}",
                error_chain(&e)
            );
            return Ok((Vec::new(), vec![note]));
        }
    };
    let mut providers: Vec<Arc<dyn Provider>> = Vec::new();
    let mut notes = Vec::new();
    for id in sources.ids.iter().map(|s| s.trim().to_lowercase()) {
        if providers.iter().any(|p| p.id() == id) {
            continue;
        }
        match id.as_str() {
            "" => {}
            "fbneo" => providers
                .push(Arc::new(fbneo::FbNeoDats::new(sources.fbneo_dir.clone(), http.clone()))),
            "screenscraper" => match &sources.screenscraper {
                Some(settings) => providers.push(Arc::new(screenscraper::ScreenScraper::new(
                    settings.clone(),
                    http.clone(),
                ))),
                None => notes.push(
                    "ScreenScraper: this build has no developer credentials of its own \
                     (release images do), and SovEmu__Metadata__ScreenScraper__DevId and \
                     SovEmu__Metadata__ScreenScraper__DevPassword are not set, so it is not asked"
                        .to_owned(),
                ),
            },
            _ => unreachable!("unknown sources were rejected above"),
        }
    }
    Ok((providers, notes))
}

/// An error and its sources, joined: reqwest's own message ("builder error") says little.
fn error_chain(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        text.push_str(": ");
        text.push_str(&s.to_string());
        source = s.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn esrb_ratings_as_sources_write_them() {
        for (text, want) in [
            ("T", Some(Esrb::Teen)),
            ("e10+", Some(Esrb::Everyone10Plus)),
            ("E10", Some(Esrb::Everyone10Plus)),
            ("ESRB - M", Some(Esrb::Mature)),
            ("K-A", Some(Esrb::Everyone)),
            (" AO ", Some(Esrb::AdultsOnly)),
            ("12", None),
            ("", None),
        ] {
            assert_eq!(Esrb::parse(text), want, "{text:?}");
        }
        for r in Esrb::ALL {
            assert_eq!(Esrb::parse(r.code()), Some(r), "its own code reads back");
        }
    }

    #[test]
    fn merge_keeps_earlier_fields() {
        let mut a = GameInfo { title: Some("Metal Slug".into()), ..GameInfo::default() };
        a.merge(GameInfo {
            title: Some("METAL SLUG".into()),
            description: Some("Run and gun.".into()),
            video: Some(MediaRef::new("v")),
            ..GameInfo::default()
        });
        assert_eq!(a.title.as_deref(), Some("Metal Slug"));
        assert_eq!(a.description.as_deref(), Some("Run and gun."));
        assert_eq!(a.media(MediaKind::Video), Some(&MediaRef::new("v")));
        assert!(!a.complete());
    }

    #[test]
    fn media_kinds_read_back_from_their_keys() {
        for k in MediaKind::ALL {
            assert_eq!(MediaKind::from_key(k.key()), Some(k));
        }
        assert!(!MediaKind::Video.is_picture() && MediaKind::BoxArt.is_picture());
    }

    #[test]
    fn hashes_small_files() {
        let p = std::env::temp_dir().join(format!("sovemu-md5-{}", std::process::id()));
        std::fs::write(&p, b"abc").unwrap();
        assert_eq!(md5_file(&p).as_deref(), Some("900150983cd24fb0d6963f7d28e17f72"));
        std::fs::remove_file(p).ok();
    }

    #[tokio::test]
    async fn builds_the_sources_named_in_order() {
        let sources = |ids: &[&str], ss: bool| Sources {
            ids: ids.iter().map(|s| (*s).to_owned()).collect(),
            fbneo_dir: std::env::temp_dir(),
            screenscraper: ss.then(|| screenscraper::Settings::new("d", "p")),
        };
        let ids = |r: Built| (r.0.iter().map(|p| p.id()).collect::<Vec<_>>(), r.1.len());
        assert_eq!(
            ids(build(sources(&["fbneo", "screenscraper"], false)).unwrap()),
            (vec!["fbneo"], 1)
        );
        assert_eq!(
            ids(build(sources(&["screenscraper", "FBNeo", "fbneo"], true)).unwrap()),
            (vec!["screenscraper", "fbneo"], 0)
        );
        let err = build(sources(&["launchbox"], true)).err().unwrap();
        assert!(err.contains("launchbox") && err.contains("screenscraper"), "{err}");
    }

    /// Without a CA certificate (`SSL_CERT_FILE` and `SSL_CERT_DIR` naming missing ones), no source is built and
    /// a note says why, where building the client used to panic and stop the server. Run in a
    /// child process, so the variable is set only there. Linux only, as the image is: macOS reads
    /// its certificates from the Keychain whatever the variables say.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn without_ca_certificates_no_source_is_built() {
        if std::env::var_os("SOVEMU_TEST_NO_CA").is_some() {
            let (providers, notes) = build(Sources {
                ids: vec!["fbneo".into(), "screenscraper".into()],
                fbneo_dir: std::env::temp_dir(),
                screenscraper: Some(screenscraper::Settings::new("d", "p")),
            })
            .unwrap();
            assert!(providers.is_empty());
            assert_eq!(notes.len(), 1, "{notes:?}");
            assert!(notes[0].contains("can't make HTTPS connections"), "{notes:?}");
            // An unknown source is still an error, before the client is tried.
            assert!(build(Sources { ids: vec!["launchbox".into()], ..sources_none() }).is_err());
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "info::tests::without_ca_certificates_no_source_is_built"])
            .env("SOVEMU_TEST_NO_CA", "1")
            .env("SSL_CERT_FILE", "/nonexistent/sovemu-test-ca.pem")
            .env("SSL_CERT_DIR", "/nonexistent/sovemu-test-certs")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{text}{}", String::from_utf8_lossy(&out.stderr));
        assert!(text.contains("1 passed"), "the child ran no test: {text}");
    }

    #[cfg(target_os = "linux")]
    fn sources_none() -> Sources {
        Sources { ids: Vec::new(), fbneo_dir: std::env::temp_dir(), screenscraper: None }
    }

    #[test]
    fn a_failed_request_never_names_its_url() {
        let e = MetaError::Failed("no answer (timed out)".into());
        assert_eq!(e.to_string(), "no answer (timed out)");
    }
}

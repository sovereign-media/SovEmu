//! ScreenScraper's XML answers (`jeuInfos.php`, `ssuserInfos.php`), read into the neutral types:
//! [`GameInfo`] with its media as [`MediaRef`]s (their URLs without credentials), and the
//! account's [`Account`] and [`Quota`] with ScreenScraper's own extras as details.

use serde::Deserialize;

use super::client::strip_credentials;
use crate::info::{Account, Detail, GameInfo, MediaRef, Quota};

/// SovEmu system id → ScreenScraper `systemeid`.
pub(crate) fn system_id(system: &str) -> Option<u32> {
    Some(match system {
        "megadrive" => 1,
        "mastersystem" => 2,
        "nes" => 3,
        "snes" => 4,
        "gb" => 9,
        "gbc" => 10,
        "gba" => 12,
        "gamegear" => 21,
        "psx" => 57,
        "fbneo" => 75,
        "neogeo" => 142,
        "sg1000" => 109,
        "segacd" => 20,
        "sega32x" => 19,
        "pcengine" => 31,
        "pcenginecd" => 114,
        "atari2600" => 26,
        "atari7800" => 41,
        "lynx" => 28,
        "ngp" => 25,
        "ngpc" => 82,
        "wswan" => 45,
        "wswanc" => 46,
        "virtualboy" => 11,
        "intellivision" => 115,
        "colecovision" => 48,
        "vectrex" => 102,
        "n64" => 14,
        "dreamcast" => 23,
        // Not yet checked against systemesListe.php (as ES-DE and Batocera use them).
        "gamecube" => 13,
        "ps2" => 58,
        _ => return None,
    })
}

/// Default region preference for names, dates and media: USA first, as most sets are.
pub(crate) const DEFAULT_REGIONS: &[&str] = &["us", "wor", "eu", "ss", "uk", "jp"];
pub(crate) const DEFAULT_LANGUAGES: &[&str] = &["en", "wor"];

/// A `jeuInfos.php` or `ssuserInfos.php` answer: the parts SovEmu reads (quick-xml ignores the
/// rest). A game comes as `<Data><jeu>`, or in a list as `<Data><jeux><jeu>`.
#[derive(Debug, Default, Deserialize)]
struct Answer {
    #[serde(default)]
    ssuser: Option<User>,
    #[serde(default)]
    jeu: Option<Game>,
    #[serde(default)]
    jeux: Option<Games>,
}

#[derive(Debug, Default, Deserialize)]
struct Games {
    #[serde(default)]
    jeu: Vec<Game>,
}

/// An element's text and the attributes SovEmu reads: `<nom region="us">…</nom>`,
/// `<genre id="1" langue="en">…</genre>`, `<media type="box-2D" region="us">…</media>`. Some
/// list entries name themselves inside instead (`<theme id="9"><noms><nom langue="en">…`).
#[derive(Debug, Default, Deserialize)]
struct Entry {
    #[serde(rename = "@id", default)]
    id: Option<String>,
    #[serde(rename = "@region", default)]
    region: Option<String>,
    #[serde(rename = "@langue", default)]
    language: Option<String>,
    #[serde(rename = "@type", default)]
    kind: Option<String>,
    #[serde(rename = "$text", default)]
    text: Option<String>,
    #[serde(default)]
    noms: Option<List>,
}

impl Entry {
    fn text(&self) -> Option<&str> {
        self.text.as_deref().map(str::trim).filter(|t| !t.is_empty())
    }
}

/// A list element's entries, whatever they are called (`<noms><nom>`, `<medias><media>`).
#[derive(Debug, Default, Deserialize)]
struct List {
    #[serde(rename = "$value", default)]
    entries: Vec<Entry>,
}

#[derive(Debug, Default, Deserialize)]
struct Game {
    #[serde(rename = "@id", default)]
    id: Option<String>,
    #[serde(default)]
    noms: Option<List>,
    #[serde(default)]
    synopsis: Option<List>,
    #[serde(default)]
    dates: Option<List>,
    #[serde(default)]
    genres: Option<List>,
    #[serde(default)]
    modes: Option<List>,
    #[serde(default)]
    familles: Option<List>,
    #[serde(default)]
    themes: Option<List>,
    #[serde(default)]
    classifications: Option<List>,
    #[serde(default)]
    medias: Option<List>,
    #[serde(default)]
    editeur: Option<Entry>,
    #[serde(default)]
    developpeur: Option<Entry>,
    #[serde(default)]
    joueurs: Option<Entry>,
    #[serde(default)]
    note: Option<Entry>,
}

/// The account, as every answer carries it (`<ssuser>`).
#[derive(Debug, Default, Deserialize)]
struct User {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    niveau: Option<u64>,
    #[serde(default)]
    contribution: Option<u64>,
    #[serde(default)]
    maxthreads: Option<u64>,
    #[serde(default)]
    maxdownloadspeed: Option<u64>,
    #[serde(default)]
    requeststoday: Option<u64>,
    #[serde(default)]
    requestskotoday: Option<u64>,
    #[serde(default)]
    maxrequestspermin: Option<u64>,
    /// The doc spells it this way too.
    #[serde(default)]
    maxrequestsperdmin: Option<u64>,
    #[serde(default)]
    maxrequestsperday: Option<u64>,
    #[serde(default)]
    maxrequestskoperday: Option<u64>,
}

fn read(xml: &str) -> Option<Answer> {
    quick_xml::de::from_str(xml).ok()
}

impl Answer {
    fn game(self) -> Option<Game> {
        self.jeu.or_else(|| self.jeux.and_then(|j| j.jeu.into_iter().next()))
    }
}

fn region(e: &Entry) -> Option<&str> {
    e.region.as_deref()
}

fn language(e: &Entry) -> Option<&str> {
    e.language.as_deref()
}

fn entries(list: &Option<List>) -> &[Entry] {
    list.as_ref().map_or(&[], |l| &l.entries)
}

/// The text of the entry whose `attr` comes first in `prefs`, else the first entry's.
fn pick<S: AsRef<str>>(
    entries: &[Entry],
    attr: fn(&Entry) -> Option<&str>,
    prefs: &[S],
) -> Option<String> {
    let all: Vec<(&str, &str)> =
        entries.iter().filter_map(|e| Some((attr(e).unwrap_or(""), e.text()?))).collect();
    prefs
        .iter()
        .find_map(|p| all.iter().find(|(a, _)| *a == p.as_ref()))
        .or_else(|| all.first())
        .map(|(_, t)| (*t).to_owned())
}

/// The names of a list's entries (genres, modes, families, themes), comma-separated, in order,
/// each once. An entry (one `id`) is named once per language, as `<genre id="1"
/// langue="en">Platform</genre>` or with its names inside (`<noms><nom langue="en">`): it is
/// given in the most preferred language it has, else without one, else as it first comes.
/// Entries without an id are kept in the most preferred language any of them has.
fn names<S: AsRef<str>>(list: &[Entry], languages: &[S]) -> Option<String> {
    // (entry, language, name), the entry being its id or, without one, none.
    let mut all: Vec<(Option<&str>, &str, &str)> = Vec::new();
    for entry in list {
        let id = entry.id.as_deref();
        let inner = entries(&entry.noms);
        let named: Vec<&Entry> =
            if inner.is_empty() { vec![entry] } else { inner.iter().collect() };
        for n in named {
            if let Some(text) = n.text() {
                all.push((id, n.language.as_deref().unwrap_or(""), text));
            }
        }
    }
    let best = |of: &[&(Option<&str>, &str, &str)]| -> Option<String> {
        languages
            .iter()
            .find(|l| of.iter().any(|e| e.1 == l.as_ref()))
            .map(|l| l.as_ref().to_owned())
            .or_else(|| of.iter().any(|e| e.1.is_empty()).then(String::new))
            .or_else(|| of.first().map(|e| e.1.to_owned()))
    };
    let mut out: Vec<&str> = Vec::new();
    let unnamed: Vec<_> = all.iter().filter(|e| e.0.is_none()).collect();
    let unnamed_language = best(&unnamed);
    let mut seen: Vec<&str> = Vec::new();
    for entry in &all {
        let name = match entry.0 {
            None if Some(entry.1) == unnamed_language.as_deref() => Some(entry.2),
            Some(id) if !seen.contains(&id) => {
                seen.push(id);
                let same: Vec<_> = all.iter().filter(|e| e.0 == Some(id)).collect();
                let language = best(&same);
                same.iter().find(|e| Some(e.1) == language.as_deref()).map(|e| e.2)
            }
            _ => None,
        };
        if let Some(name) = name
            && !out.contains(&name)
        {
            out.push(name);
        }
    }
    (!out.is_empty()).then(|| out.join(", "))
}

/// Parses a `jeuInfos.php` XML response with the default preferences. `None` when it holds no
/// game.
#[cfg(test)]
pub(crate) fn parse(xml: &str) -> Option<GameInfo> {
    parse_with(xml, DEFAULT_REGIONS, DEFAULT_LANGUAGES)
}

/// The game's ScreenScraper id (`<jeu id="…">`).
pub(crate) fn game_id(xml: &str) -> Option<String> {
    read(xml)?.game()?.id.filter(|id| !id.is_empty() && id != "0")
}

/// The account's quota from an answer's `ssuser` block.
pub(crate) fn quota(xml: &str) -> Option<Quota> {
    let user = read(xml)?.ssuser?;
    let mut details = vec![Detail {
        key: "misses_today",
        label: "Not found today",
        value: user.requestskotoday.unwrap_or(0).to_string(),
    }];
    if let Some(max) = user.maxrequestskoperday.filter(|n| *n > 0) {
        details.push(Detail {
            key: "max_misses_per_day",
            label: "Not found a day, at most",
            value: max.to_string(),
        });
    }
    Some(Quota {
        requests_today: user.requeststoday?,
        max_requests_per_day: user.maxrequestsperday.filter(|n| *n > 0),
        details,
    })
}

/// The account from an answer's `ssuser` block: what every source has, and ScreenScraper's own
/// level, contribution and download speed as details.
pub(crate) fn account(xml: &str) -> Option<Account> {
    let user = read(xml)?.ssuser?;
    let positive = |n: Option<u64>| n.filter(|n| *n > 0);
    let mut details = Vec::new();
    for (key, label, value) in [
        ("level", "Level", user.niveau),
        ("contribution", "Contribution", user.contribution),
        ("max_download_kbps", "Download speed, KB/s", positive(user.maxdownloadspeed)),
    ] {
        if let Some(n) = value {
            details.push(Detail { key, label, value: n.to_string() });
        }
    }
    Some(Account {
        user: user.id.map(|u| u.trim().to_owned()).filter(|u| !u.is_empty()),
        threads: positive(user.maxthreads).map(|n| n as u32),
        requests_per_minute: positive(user.maxrequestspermin)
            .or(positive(user.maxrequestsperdmin))
            .map(|n| n as u32),
        requests_per_day: positive(user.maxrequestsperday),
        details,
    })
}

/// [`parse`] with region and language preferences (most preferred first).
pub(crate) fn parse_with<S: AsRef<str>>(
    xml: &str,
    regions: &[S],
    languages: &[S],
) -> Option<GameInfo> {
    let game = read(xml)?.game()?;
    let text = |e: &Option<Entry>| e.as_ref().and_then(Entry::text).map(str::to_owned);

    let title = pick(entries(&game.noms), region, regions).map(|t| t.replace("&nbsp;", " "));
    if title.as_deref().is_some_and(|t| t.starts_with("ZZZ(notgame)")) {
        return None;
    }
    let esrb = entries(&game.classifications)
        .iter()
        .filter(|c| c.kind.as_deref().is_some_and(|t| t.eq_ignore_ascii_case("ESRB")))
        .find_map(|c| crate::info::Esrb::parse(c.text()?))
        .map(|r| r.code().to_owned());
    let rating =
        text(&game.note).and_then(|n| n.parse::<f64>().ok()).map(|n| (n / 20.0).clamp(0.0, 1.0));
    let medias = entries(&game.medias);
    let url = |m: &Entry| Some(m.text()?.replace(' ', "%20"));
    // An image of one of `kinds`: the preferred region first (a logo's words are the region's),
    // then the earlier kind; any region when none is preferred.
    let image = |kinds: &[&str]| {
        let found = medias
            .iter()
            .filter_map(|m| {
                let kind = kinds.iter().position(|k| m.kind.as_deref() == Some(*k))?;
                Some((kind, m.region.as_deref().unwrap_or(""), url(m)?))
            })
            .collect::<Vec<_>>();
        regions
            .iter()
            .find_map(|r| found.iter().filter(|h| h.1 == r.as_ref()).min_by_key(|h| h.0))
            .or_else(|| found.iter().min_by_key(|h| h.0))
            .map(|(_, _, url)| MediaRef::new(strip_credentials(url)))
    };
    // The normalised video (smaller, one encoding) where there is one, else the original.
    let video = ["video-normalized", "video"].iter().find_map(|kind| {
        medias
            .iter()
            .filter(|m| m.kind.as_deref() == Some(*kind))
            .find_map(url)
            .map(|u| MediaRef::new(strip_credentials(&u)))
    });

    Some(GameInfo {
        title,
        description: pick(entries(&game.synopsis), language, languages),
        release_date: pick(entries(&game.dates), region, regions),
        developer: text(&game.developpeur),
        publisher: text(&game.editeur),
        genre: names(entries(&game.genres), languages),
        players: text(&game.joueurs),
        rating,
        esrb,
        modes: names(entries(&game.modes), languages),
        series: names(entries(&game.familles), languages),
        themes: names(entries(&game.themes), languages),
        box_art: image(&["box-2D"]),
        // In play, else the title screen: shown behind the game, as a library's `-image` is.
        screenshot: image(&["ss", "sstitle"]),
        marquee: image(&["wheel-hd", "wheel"]),
        video,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A ScreenScraper answer, shared with the server's tests.
    pub(crate) const SAMPLE: &str = include_str!("../../../tests/fixtures/screenscraper.xml");
    /// A real `jeuInfos.php` answer (Super Mario Bros., NES), its credentials removed.
    const REAL: &str = include_str!("../../../tests/fixtures/screenscraper-real-smb.xml");

    fn url(m: &Option<MediaRef>) -> Option<&str> {
        m.as_ref().map(MediaRef::as_str)
    }

    #[test]
    fn parses_a_game_preferring_us_and_english() {
        let info = parse(SAMPLE).unwrap();
        assert_eq!(info.title.as_deref(), Some("Castlevania"));
        assert_eq!(info.description.as_deref(), Some("Simon Belmont sets out to defeat Dracula."));
        assert_eq!(info.release_date.as_deref(), Some("1987-05-01"));
        assert_eq!(info.genre.as_deref(), Some("Platform, Action"));
        assert_eq!(
            (info.developer.as_deref(), info.publisher.as_deref()),
            (Some("Konami"), Some("Konami"))
        );
        assert_eq!(info.players.as_deref(), Some("1"));
        assert_eq!(info.rating, Some(0.8), "ScreenScraper rates out of 20");
        assert_eq!(url(&info.box_art), Some("https://example.invalid/box%20us.png"));
        assert_eq!(url(&info.screenshot), Some("https://example.invalid/ss.png"));
        assert_eq!(info.esrb.as_deref(), Some("T"), "the ESRB's, not PEGI's");
        assert_eq!(info.modes.as_deref(), Some("Single player, Multiplayer (alternating)"));
        assert_eq!(info.series.as_deref(), Some("Castlevania"));
        // Names inside the entry too, and an entry with no English name in French.
        assert_eq!(info.themes.as_deref(), Some("Horror, Fantastique"));
        assert_eq!(url(&info.marquee), Some("https://example.invalid/wheel%20us.png"));
    }

    #[test]
    fn honours_region_and_language_preferences() {
        let info = parse_with(SAMPLE, &["jp"], &["fr"]).unwrap();
        assert_eq!(info.title.as_deref(), Some("Akumajou Dracula"));
        assert_eq!(info.release_date.as_deref(), Some("1986-09-26"));
        assert_eq!(info.description.as_deref(), Some("Simon Belmont part affronter Dracula."));
        assert_eq!(info.modes.as_deref(), Some("Solo, Multiplayer (alternating)"));
        assert_eq!(info.genre.as_deref(), Some("Plateforme, Action"));
        assert_eq!(url(&info.box_art), Some("https://example.invalid/box%20jp.png"));
        assert_eq!(url(&info.marquee), Some("https://example.invalid/wheel-hd%20jp.png"));
    }

    #[test]
    fn a_real_answer_has_every_kind_of_media_without_credentials() {
        let info = parse(REAL).unwrap();
        assert_eq!(info.title.as_deref(), Some("Super Mario Bros."));
        for (kind, m) in [
            ("box art", &info.box_art),
            ("screenshot", &info.screenshot),
            ("logo", &info.marquee),
            ("video", &info.video),
        ] {
            let u = url(m).unwrap_or_else(|| panic!("no {kind}"));
            assert!(!u.contains("devpassword") && !u.contains("sspassword"), "{kind}: {u}");
        }
        assert!(
            url(&info.video).unwrap().ends_with("media=video-normalized"),
            "the normalised one"
        );
        assert_eq!(game_id(REAL).as_deref(), Some("1245"));
    }

    #[test]
    fn names_without_ids_keep_one_language() {
        let xml = r#"<Data><jeu><noms><nom region="wor">X</nom></noms><genres>
            <genre langue="fr">Course</genre><genre langue="en">Racing</genre>
            <genre langue="en">Sports</genre></genres></jeu></Data>"#;
        assert_eq!(parse(xml).unwrap().genre.as_deref(), Some("Racing, Sports"));
        assert_eq!(parse(xml).unwrap().esrb, None, "no rating");
    }

    #[test]
    fn no_game_and_not_a_game() {
        assert!(parse("<Data><ssuser/></Data>").is_none());
        assert!(
            parse(
                r#"<Data><jeu><noms><nom region="wor">ZZZ(notgame) BIOS</nom></noms></jeu></Data>"#
            )
            .is_none()
        );
        assert!(parse("not xml").is_none());
    }

    #[test]
    fn picks_the_normalised_video_without_credentials() {
        let xml = r#"<Data><jeu id="1"><noms><nom region="wor">X</nom></noms><medias>
            <media type="video" format="mp4">https://x.invalid/api2/mediaVideoJeu.php?devid=d&amp;media=video</media>
            <media type="video-normalized" format="mp4">https://x.invalid/api2/mediaVideoJeu.php?devid=d&amp;media=video-normalized</media>
        </medias></jeu></Data>"#;
        assert_eq!(
            url(&parse(xml).unwrap().video),
            Some("https://x.invalid/api2/mediaVideoJeu.php?media=video-normalized")
        );
        assert_eq!(parse(SAMPLE).unwrap().video, None);
    }

    #[test]
    fn maps_every_system() {
        assert_eq!(system_id("snes"), Some(4));
        assert_eq!(system_id("psx"), Some(57));
        assert_eq!(system_id("nope"), None);
        for system in crate::systems::SYSTEMS {
            assert!(system_id(system.id).is_some(), "{} has no ScreenScraper id", system.id);
        }
    }

    #[test]
    fn reads_the_game_id_the_quota_and_the_account() {
        assert_eq!(game_id(SAMPLE).as_deref(), Some("1234"));
        assert_eq!(game_id("<Data><jeu id=\"0\"/></Data>"), None);
        let q = quota(SAMPLE).unwrap();
        assert_eq!((q.requests_today, q.max_requests_per_day), (3, Some(20000)));
        assert_eq!(quota("<Data><jeu/></Data>"), None);
        let xml = "<Data><ssuser><id>someone</id><niveau>1</niveau><contribution>2</contribution>\
                   <maxthreads>2</maxthreads><maxdownloadspeed>128</maxdownloadspeed>\
                   <requeststoday>5</requeststoday><requestskotoday>1</requestskotoday>\
                   <maxrequestsperdmin>40</maxrequestsperdmin>\
                   <maxrequestsperday>20000</maxrequestsperday></ssuser></Data>";
        let a = account(xml).unwrap();
        assert_eq!(a.user.as_deref(), Some("someone"));
        assert_eq!(
            (a.threads, a.requests_per_minute, a.requests_per_day),
            (Some(2), Some(40), Some(20000))
        );
        assert_eq!((a.detail("level"), a.detail("contribution")), (Some("1"), Some("2")));
        assert_eq!(a.detail("max_download_kbps"), Some("128"));
        let q = quota(xml).unwrap();
        assert_eq!(q.details[0].value, "1", "not found today");
    }
}

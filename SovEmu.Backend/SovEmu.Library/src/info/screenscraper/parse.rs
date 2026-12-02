//! ScreenScraper's XML answers (`jeuInfos.php`, `ssuserInfos.php`), read into the neutral types:
//! [`GameInfo`] with its media as [`MediaRef`]s (their URLs without credentials), and the
//! account's [`Account`] and [`Quota`] with ScreenScraper's own extras as details.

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

fn pick<'a, S: AsRef<str>>(
    nodes: impl Iterator<Item = roxmltree::Node<'a, 'a>>,
    attr: &str,
    prefs: &[S],
) -> Option<String> {
    let all: Vec<_> =
        nodes.filter_map(|n| Some((n.attribute(attr).unwrap_or(""), n.text()?.trim()))).collect();
    prefs
        .iter()
        .find_map(|p| all.iter().find(|(a, _)| *a == p.as_ref()))
        .or_else(|| all.first())
        .map(|(_, t)| (*t).to_owned())
        .filter(|t| !t.is_empty())
}

/// The names of a list's entries (genres, modes, families, themes), comma-separated, in order,
/// each once. An entry (one `id`) is named once per language, as `<genre id="1"
/// langue="en">Platform</genre>` or with its names inside (`<noms><nom langue="en">`): it is
/// given in the most preferred language it has, else without one, else as it first comes.
/// Entries without an id are kept in the most preferred language any of them has.
fn names<'a, S: AsRef<str>>(
    nodes: impl Iterator<Item = roxmltree::Node<'a, 'a>>,
    languages: &[S],
) -> Option<String> {
    // (entry, language, name), the entry being its id or, without one, none.
    let mut all: Vec<(Option<&str>, &str, &str)> = Vec::new();
    for node in nodes {
        let id = node.attribute("id");
        let inner: Vec<_> = node.descendants().filter(|d| d.has_tag_name("nom")).collect();
        let named = if inner.is_empty() { vec![node] } else { inner };
        for n in named {
            if let Some(text) = n.text().map(str::trim).filter(|t| !t.is_empty()) {
                all.push((id, n.attribute("langue").unwrap_or(""), text));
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
    let mut push = |name: &'a str| {
        if !out.contains(&name) {
            out.push(name);
        }
    };
    let unnamed: Vec<_> = all.iter().filter(|e| e.0.is_none()).collect();
    let unnamed_language = best(&unnamed);
    let mut seen: Vec<&str> = Vec::new();
    for entry in &all {
        match entry.0 {
            None => {
                if Some(entry.1) == unnamed_language.as_deref() {
                    push(entry.2);
                }
            }
            Some(id) if !seen.contains(&id) => {
                seen.push(id);
                let same: Vec<_> = all.iter().filter(|e| e.0 == Some(id)).collect();
                let language = best(&same);
                if let Some(e) = same.iter().find(|e| Some(e.1) == language.as_deref()) {
                    push(e.2);
                }
            }
            Some(_) => {}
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
    let doc = roxmltree::Document::parse(xml).ok()?;
    let jeu = doc.descendants().find(|n| n.has_tag_name("jeu"))?;
    jeu.attribute("id").filter(|id| !id.is_empty() && *id != "0").map(str::to_owned)
}

/// The `ssuser` block's numbers and texts.
fn ssuser(xml: &str) -> Option<Vec<(String, String)>> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let user = doc.descendants().find(|n| n.has_tag_name("ssuser"))?;
    Some(
        user.children()
            .filter(|c| c.is_element())
            .filter_map(|c| {
                let text = c.text()?.trim();
                (!text.is_empty()).then(|| (c.tag_name().name().to_owned(), text.to_owned()))
            })
            .collect(),
    )
}

/// The account's quota from an answer's `ssuser` block.
pub(crate) fn quota(xml: &str) -> Option<Quota> {
    let fields = ssuser(xml)?;
    let number =
        |tag: &str| fields.iter().find(|(k, _)| k == tag).and_then(|(_, v)| v.parse::<u64>().ok());
    let requests_today = number("requeststoday")?;
    let mut details = vec![Detail {
        key: "misses_today",
        label: "Not found today",
        value: number("requestskotoday").unwrap_or(0).to_string(),
    }];
    if let Some(max) = number("maxrequestskoperday").filter(|n| *n > 0) {
        details.push(Detail {
            key: "max_misses_per_day",
            label: "Not found a day, at most",
            value: max.to_string(),
        });
    }
    Some(Quota {
        requests_today,
        max_requests_per_day: number("maxrequestsperday").filter(|n| *n > 0),
        details,
    })
}

/// The account from an answer's `ssuser` block: what every source has, and ScreenScraper's own
/// level, contribution and limits as details.
pub(crate) fn account(xml: &str) -> Option<Account> {
    let fields = ssuser(xml)?;
    let text = |tag: &str| fields.iter().find(|(k, _)| k == tag).map(|(_, v)| v.as_str());
    let number = |tag: &str| text(tag).and_then(|t| t.parse::<u64>().ok());
    let positive = |tag: &str| number(tag).filter(|n| *n > 0);
    let mut details = Vec::new();
    for (key, label, tag) in
        [("level", "Level", "niveau"), ("contribution", "Contribution", "contribution")]
    {
        if let Some(n) = number(tag) {
            details.push(Detail { key, label, value: n.to_string() });
        }
    }
    if let Some(n) = positive("maxdownloadspeed") {
        details.push(Detail {
            key: "max_download_kbps",
            label: "Download speed, KB/s",
            value: n.to_string(),
        });
    }
    Some(Account {
        user: text("id").map(str::to_owned),
        threads: positive("maxthreads").map(|n| n as u32),
        // The doc spells it both ways.
        requests_per_minute: positive("maxrequestspermin")
            .or_else(|| positive("maxrequestsperdmin"))
            .map(|n| n as u32),
        requests_per_day: positive("maxrequestsperday"),
        details,
    })
}

/// [`parse`] with region and language preferences (most preferred first).
pub(crate) fn parse_with<S: AsRef<str>>(
    xml: &str,
    regions: &[S],
    languages: &[S],
) -> Option<GameInfo> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let jeu = doc.descendants().find(|n| {
        n.has_tag_name("jeu")
            && n.parent().is_some_and(|p| p.has_tag_name("Data") || p.has_tag_name("jeux"))
    })?;
    let child = |tag: &str| jeu.children().find(|c| c.has_tag_name(tag));
    let text = |tag: &str| {
        child(tag).and_then(|c| c.text()).map(|t| t.trim().to_owned()).filter(|t| !t.is_empty())
    };
    let list = |outer: &str, inner: &'static str| {
        child(outer)
            .into_iter()
            .flat_map(move |o| o.children().filter(move |c| c.has_tag_name(inner)))
    };

    let title = pick(list("noms", "nom"), "region", regions).map(|t| t.replace("&nbsp;", " "));
    if title.as_deref().is_some_and(|t| t.starts_with("ZZZ(notgame)")) {
        return None;
    }
    let genre = names(list("genres", "genre"), languages);
    let esrb = list("classifications", "classification")
        .filter(|c| c.attribute("type").is_some_and(|t| t.eq_ignore_ascii_case("ESRB")))
        .find_map(|c| crate::info::Esrb::parse(c.text()?))
        .map(|r| r.code().to_owned());
    let rating =
        text("note").and_then(|n| n.parse::<f64>().ok()).map(|n| (n / 20.0).clamp(0.0, 1.0));
    // An image of one of `kinds`: the preferred region first (a logo's words are the region's),
    // then the earlier kind; any region when none is preferred.
    let image = |kinds: &[&str]| {
        let found = list("medias", "media")
            .filter_map(|m| {
                let kind = kinds.iter().position(|k| m.attribute("type") == Some(*k))?;
                let url = m.text()?.trim().replace(' ', "%20");
                Some((kind, m.attribute("region").unwrap_or(""), url))
            })
            .collect::<Vec<_>>();
        regions
            .iter()
            .find_map(|r| found.iter().filter(|h| h.1 == r.as_ref()).min_by_key(|h| h.0))
            .or_else(|| found.iter().min_by_key(|h| h.0))
            .map(|(_, _, url)| MediaRef::new(strip_credentials(url)))
    };
    let box_art = image(&["box-2D"]);
    // In play, else the title screen: shown behind the game, as a library's `-image` is.
    let screenshot = image(&["ss", "sstitle"]);
    let marquee = image(&["wheel-hd", "wheel"]);
    // The normalised video (smaller, one encoding) where there is one, else the original.
    let video = ["video-normalized", "video"].iter().find_map(|kind| {
        list("medias", "media")
            .filter(|m| m.attribute("type") == Some(*kind))
            .filter_map(|m| m.text())
            .map(|t| MediaRef::new(strip_credentials(&t.trim().replace(' ', "%20"))))
            .next()
    });

    Some(GameInfo {
        title,
        description: pick(list("synopsis", "synopsis"), "langue", languages),
        release_date: pick(list("dates", "date"), "region", regions),
        developer: text("developpeur"),
        publisher: text("editeur"),
        genre,
        players: text("joueurs"),
        rating,
        esrb,
        modes: names(list("modes", "mode"), languages),
        series: names(list("familles", "famille"), languages),
        themes: names(list("themes", "theme"), languages),
        box_art,
        screenshot,
        marquee,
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

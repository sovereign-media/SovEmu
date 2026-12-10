//! Search across every system, for the clients' search pages: every word of the query, folded
//! for case and accents, in the title, the file's title, the developer, the publisher, the genre,
//! the file's tags, the series or the themes (the fields a system page's filter matches), ranked so that titles that start with the query come first, then titles that hold every
//! word, then the rest, each by title; then cut into a row per system, the system with the best
//! match first.
//!
//! The matching runs here, over a light projection of every game, rather than in SQL: SQLite's
//! `LIKE` folds ASCII case only, so "pokemon" would never find "Pokémon".

use std::collections::HashMap;

use sovemu_library::text::fold;
use sqlx::FromRow;

use crate::Catalog;
use crate::games::Game;
use crate::home;
use sovemu_identity::User;

/// Games in each system's row.
const PER_SYSTEM: usize = 20;
/// Words past this many are ignored (a pasted paragraph is not a search).
const MAX_WORDS: usize = 8;

#[derive(FromRow)]
struct Candidate {
    id: i64,
    system: String,
    title: String,
    file_title: String,
    developer: Option<String>,
    publisher: Option<String>,
    genre: Option<String>,
    tags: String,
    series: Option<String>,
    themes: Option<String>,
}

/// A game that matched: how well (lower is better), its folded title for ties, its id and system.
type Hit = (u8, String, i64, String);

/// The games matching every word of `text`, a group per system: each its best [`PER_SYSTEM`],
/// best first, and the groups in the order of their best match. Nothing for a blank query.
pub async fn search_by_system(
    state: &Catalog,
    user: &User,
    text: &str,
) -> crate::Result<Vec<(String, Vec<Game>)>> {
    let groups = group(ranked(state, text).await?, PER_SYSTEM);
    let ids: Vec<i64> = groups.iter().flat_map(|(_, ids)| ids.iter().copied()).collect();
    let mut by_id: HashMap<i64, Game> =
        games(state, user, &ids).await?.into_iter().map(|g| (g.id, g)).collect();
    Ok(groups
        .into_iter()
        .map(|(system, ids)| (system, ids.iter().filter_map(|id| by_id.remove(id)).collect()))
        .filter(|(_, games): &(String, Vec<Game>)| !games.is_empty())
        .collect())
}

/// Every matching game, best first (then by title); none for a blank query.
async fn ranked(state: &Catalog, text: &str) -> crate::Result<Vec<Hit>> {
    let folded = fold(text);
    let words: Vec<&str> = folded.split_whitespace().take(MAX_WORDS).collect();
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let (hidden, hidden_ids) = home::hidden_systems(state);
    let sql = format!(
        "SELECT g.id, g.system, COALESCE(m.title, g.title) AS title, g.title AS file_title,
                m.developer, m.publisher, m.genre, g.tags, m.series, m.themes
         FROM games g LEFT JOIN game_metadata m ON m.game_id = g.id
         WHERE 1{hidden}"
    );
    let mut q = sqlx::query_as::<_, Candidate>(&sql);
    for id in &hidden_ids {
        q = q.bind(id);
    }
    let candidates = q.fetch_all(&state.db).await?;
    let phrase = words.join(" ");
    let mut hits: Vec<Hit> = candidates
        .into_iter()
        .filter_map(|c| rank(&c, &words, &phrase).map(|r| (r, fold(&c.title), c.id, c.system)))
        .collect();
    hits.sort();
    Ok(hits)
}

/// Ranked hits cut into a group per system, each its first `per_system`; the groups in the order
/// their first hit comes.
fn group(hits: Vec<Hit>, per_system: usize) -> Vec<(String, Vec<i64>)> {
    let mut groups: Vec<(String, Vec<i64>)> = Vec::new();
    for (_, _, id, system) in hits {
        match groups.iter_mut().find(|(s, _)| *s == system) {
            Some((_, ids)) if ids.len() < per_system => ids.push(id),
            Some(_) => {}
            None => groups.push((system, vec![id])),
        }
    }
    groups
}

/// The games with `ids`, as the API shows them to `user`, in `ids`' order.
async fn games(state: &Catalog, user: &User, ids: &[i64]) -> crate::Result<Vec<Game>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let filter = format!("g.id IN ({})", vec!["?"; ids.len()].join(", "));
    let mut games =
        home::query(state, user.id, &filter, ids, "g.id", ids.len() as u32, None).await?;
    games.sort_by_key(|g| ids.iter().position(|id| *id == g.id));
    Ok(games)
}

/// How well a game matches (lower is better), or None when a word is missing.
fn rank(c: &Candidate, words: &[&str], phrase: &str) -> Option<u8> {
    let title = fold(&c.title);
    let rest = fold(&format!(
        "{} {} {} {} {} {} {}",
        c.file_title,
        c.developer.as_deref().unwrap_or(""),
        c.publisher.as_deref().unwrap_or(""),
        c.genre.as_deref().unwrap_or(""),
        c.tags,
        c.series.as_deref().unwrap_or(""),
        c.themes.as_deref().unwrap_or(""),
    ));
    if !words.iter().all(|w| title.contains(w) || rest.contains(w)) {
        return None;
    }
    Some(if title.starts_with(phrase) {
        0
    } else if words.iter().all(|w| title.contains(w)) {
        1
    } else {
        2
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(title: &str, developer: Option<&str>) -> Candidate {
        Candidate {
            id: 1,
            system: "nes".into(),
            title: title.into(),
            file_title: title.into(),
            developer: developer.map(Into::into),
            publisher: None,
            genre: None,
            tags: String::new(),
            series: None,
            themes: None,
        }
    }

    #[test]
    fn ranks_prefix_then_title_then_elsewhere() {
        let rank_of = |title: &str, dev: Option<&str>, q: &str| {
            let words: Vec<&str> = q.split_whitespace().collect();
            rank(&candidate(title, dev), &words, &words.join(" "))
        };
        assert_eq!(rank_of("Mega Man 2", None, "mega man"), Some(0));
        assert_eq!(rank_of("Rockman & Mega Man", None, "mega man"), Some(1));
        assert_eq!(rank_of("Mega Man 2", Some("Capcom"), "mega capcom"), Some(2));
        assert_eq!(rank_of("Mega Man 2", None, "mega zelda"), None);
        assert_eq!(rank_of("Pokémon Red", None, "pokemon"), Some(0));
    }

    #[test]
    fn matches_what_a_system_pages_filter_matches() {
        let c = Candidate {
            tags: "Translation".into(),
            series: Some("Mega Man".into()),
            themes: Some("Science Fiction, Robots".into()),
            ..candidate("Rockman 3", None)
        };
        let rank_of = |q: &str| {
            let words: Vec<&str> = q.split_whitespace().collect();
            rank(&c, &words, &words.join(" "))
        };
        assert_eq!(rank_of("mega man"), Some(2));
        assert_eq!(rank_of("robots"), Some(2));
        assert_eq!(rank_of("translation"), Some(2));
        assert_eq!(rank_of("rockman science"), Some(2));
        assert_eq!(rank_of("rockman sports"), None);
    }

    #[test]
    fn groups_per_system_in_the_order_of_their_best_match() {
        let hit = |r: u8, id: i64, system: &str| (r, String::new(), id, system.to_string());
        let hits = vec![
            hit(0, 1, "snes"),
            hit(0, 2, "nes"),
            hit(1, 3, "snes"),
            hit(1, 4, "snes"),
            hit(2, 5, "gb"),
        ];
        assert_eq!(
            group(hits, 2),
            vec![("snes".into(), vec![1, 3]), ("nes".into(), vec![2]), ("gb".into(), vec![5]),]
        );
        assert!(group(Vec::new(), 20).is_empty());
    }
}

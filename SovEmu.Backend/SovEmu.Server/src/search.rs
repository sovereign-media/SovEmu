//! Search across every system, for Home's search: the same matching as the clients' per-system
//! search (every word of the query, folded for case and accents, in the title, the file's title,
//! the developer, the publisher or the genre), ranked so that titles that start with the query
//! come first, then titles that hold every word, then the rest, each by title.
//!
//! `search_by_system` is the same ranking cut per system, for the clients' search pages: a row
//! per system, the system with the best match first, as Sovereign's search shows a row per kind.
//!
//! The matching runs here, over a light projection of every game, rather than in SQL: SQLite's
//! `LIKE` folds ASCII case only, so "pokemon" would never find "Pokémon".

use std::collections::HashMap;

use sovemu_library::text::fold;
use sqlx::FromRow;

use crate::AppState;
use crate::api::Game;
use crate::auth::User;
use crate::error::ApiResult;
use crate::home;

/// Results when the caller does not say; and the most it may ask for.
pub(crate) const DEFAULT_LIMIT: u32 = 48;
pub(crate) const MAX_LIMIT: u32 = 200;
/// Games per system in `search_by_system` when the caller does not say; and the most it may ask.
pub(crate) const DEFAULT_PER_SYSTEM: u32 = 20;
pub(crate) const MAX_PER_SYSTEM: u32 = 50;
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
}

/// A game that matched: how well (lower is better), its folded title for ties, its id and system.
type Hit = (u8, String, i64, String);

/// The games matching every word of `text`, best first; nothing for a blank query.
pub(crate) async fn search(
    state: &AppState,
    user: &User,
    text: &str,
    limit: u32,
) -> ApiResult<Vec<Game>> {
    let mut hits = ranked(state, text).await?;
    hits.truncate(limit.clamp(1, MAX_LIMIT) as usize);
    let ids: Vec<i64> = hits.iter().map(|h| h.2).collect();
    games(state, user, &ids).await
}

/// The games matching every word of `text`, a group per system: each its best `per_system`,
/// best first, and the groups in the order of their best match. Nothing for a blank query.
pub(crate) async fn search_by_system(
    state: &AppState,
    user: &User,
    text: &str,
    per_system: u32,
) -> ApiResult<Vec<(String, Vec<Game>)>> {
    let groups = group(ranked(state, text).await?, per_system.clamp(1, MAX_PER_SYSTEM) as usize);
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
async fn ranked(state: &AppState, text: &str) -> ApiResult<Vec<Hit>> {
    let folded = fold(text);
    let words: Vec<&str> = folded.split_whitespace().take(MAX_WORDS).collect();
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let (hidden, hidden_ids) = home::hidden_systems(state);
    let sql = format!(
        "SELECT g.id, g.system, COALESCE(m.title, g.title) AS title, g.title AS file_title,
                m.developer, m.publisher, m.genre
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
async fn games(state: &AppState, user: &User, ids: &[i64]) -> ApiResult<Vec<Game>> {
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
        "{} {} {} {}",
        c.file_title,
        c.developer.as_deref().unwrap_or(""),
        c.publisher.as_deref().unwrap_or(""),
        c.genre.as_deref().unwrap_or(""),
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

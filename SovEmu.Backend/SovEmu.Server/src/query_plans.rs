//! The queries every request or page runs must use an index: this asks SQLite how it would run
//! each (`EXPLAIN QUERY PLAN`, on the migrated schema) and fails on a plan that reads a whole
//! table. A new query on a hot path joins the list, with its index in the same migration.
//!
//! What counts as reading a whole table: a bare `SCAN <table>`, a scan that is then sorted
//! (`USE TEMP B-TREE FOR ORDER BY`: every row is read before the first is returned), and a scan
//! of an index in a query without a `LIMIT` (every entry of the index is read: a lookup by a
//! column the index does not start with). A scan of an index in the order asked for is fine
//! with a `LIMIT`: it stops early.
//!
//! Left out on purpose, each reading every game by design: Home's featured row (a daily
//! shuffle), search (matched in Rust, `sovemu_catalog::search`), and the release labels (worked out after
//! scans and lookups, not per request, `sovemu_catalog::releases`).

use sqlx::Row;

use sovemu_catalog::{collections, games, home};

/// The hot queries, by what they serve.
fn hot_queries() -> Vec<(&'static str, String)> {
    vec![
        ("a system's games", games::games_sql(games::LIST_GAMES)),
        ("a game's panel", games::games_sql(games::ONE_GAME)),
        ("Home: continue playing", home::row_sql(home::RECENT, "")),
        ("Home: recently added", home::row_sql(home::ADDED, "")),
        ("Home: favourites", home::row_sql(home::FAVOURITES, "")),
        ("Home: top rated", home::row_sql(home::TOP_RATED, "")),
        ("Home: a collection's row", collections::collection_games_sql()),
        ("Home and the menu: every listed collection's games", collections::games_of_sql(3)),
        ("every list: the user's favourites", collections::FAVOURITE_IDS.to_owned()),
        ("a game's panel: its collections", collections::OF_GAME.to_owned()),
        ("Home and the menu: a user's or the shared collections", collections::LIST.to_owned()),
        ("every list: the patch each game plays", sovemu_catalog::patches::chosen_sql(3)),
        // What removing a game (a rescan without its file) cascades into, once per game.
        ("removing a game: favourites", "SELECT 1 FROM favourites WHERE game_id = ?".into()),
        ("removing a game: history", "SELECT 1 FROM play_history WHERE game_id = ?".into()),
        ("removing a game: patch choices", "SELECT 1 FROM patch_choices WHERE game_id = ?".into()),
        ("removing a game: cheats", "SELECT 1 FROM cheats WHERE game_id = ?".into()),
        ("removing a game: collections", "SELECT 1 FROM collection_games WHERE game_id = ?".into()),
        ("removing a patch: its choices", "SELECT 1 FROM patch_choices WHERE patch_id = ?".into()),
        ("a game starting: the user's display filters", sovemu_play::display_filters::LIST.into()),
        ("Client errors: the groups", sovemu_ops::client_events::GROUPS.into()),
        ("Client errors: a group's events", sovemu_ops::client_events::EVENTS.into()),
        ("Activity: a page", sovemu_ops::activity::PAGE.into()),
        ("Statistics: totals", sovemu_play::play_stats::TOTALS.into()),
        ("Statistics: per day", sovemu_play::play_stats::DAYS.into()),
        ("Statistics: games", sovemu_play::play_stats::GAMES.into()),
        ("Statistics: players", sovemu_play::play_stats::PLAYERS.into()),
        ("Statistics: systems", sovemu_play::play_stats::SYSTEMS.into()),
    ]
}

/// The problems with a plan's steps, if any; `limited`: the query has a `LIMIT`.
fn whole_table_reads(plan: &[String], limited: bool) -> Vec<String> {
    let scans: Vec<&String> = plan.iter().filter(|step| step.starts_with("SCAN ")).collect();
    let sorted = plan.iter().any(|step| step.contains("USE TEMP B-TREE FOR ORDER BY"));
    let mut problems: Vec<String> = scans
        .iter()
        .filter(|step| !step.contains(" USING ") || !limited)
        .map(|step| format!("reads a whole table: {step}"))
        .collect();
    if sorted {
        problems.extend(scans.iter().map(|step| format!("reads every row to sort them: {step}")));
    }
    problems
}

#[tokio::test]
async fn hot_queries_use_indexes() {
    let dir = std::env::temp_dir().join(format!("sovemu-plans-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = sovemu_db::open(&dir.join("plans.db")).await.unwrap();
    let mut failures = Vec::new();
    for (name, sql) in hot_queries() {
        let explain = format!("EXPLAIN QUERY PLAN {sql}");
        let mut q = sqlx::query(&explain);
        for _ in 0..sql.matches('?').count() {
            q = q.bind(None::<i64>);
        }
        let plan: Vec<String> = q
            .fetch_all(&db)
            .await
            .unwrap()
            .iter()
            .map(|row| row.get::<String, _>("detail"))
            .collect();
        let limited = sql.to_ascii_uppercase().contains("LIMIT");
        for problem in whole_table_reads(&plan, limited) {
            failures.push(format!("{name}: {problem}\n  plan: {plan:?}"));
        }
    }
    db.close().await;
    std::fs::remove_dir_all(&dir).ok();
    assert!(failures.is_empty(), "hot queries without an index:\n{}", failures.join("\n"));
}

#[test]
fn tells_a_whole_table_read_from_an_index_read() {
    let plan = |steps: &[&str]| steps.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    // Before `games_added`: the whole table read through another index, then sorted.
    assert_eq!(
        whole_table_reads(
            &plan(&["SCAN g USING INDEX sqlite_autoindex_games_1", "USE TEMP B-TREE FOR ORDER BY"]),
            true
        )
        .len(),
        1
    );
    assert_eq!(whole_table_reads(&plan(&["SCAN games"]), true).len(), 1);
    // After: the index read in order, stopping at the limit.
    assert!(
        whole_table_reads(&plan(&["SCAN g USING COVERING INDEX games_added"]), true).is_empty()
    );
    // The same scan without a limit reads every entry: a lookup by a column the index does not
    // start with (`game_id` in an index on `(user_id, game_id)`).
    let by_game = plan(&["SCAN favourites USING COVERING INDEX sqlite_autoindex_favourites_1"]);
    assert_eq!(whole_table_reads(&by_game, false).len(), 1);
    // A lookup, and sorting the few rows it found.
    assert!(
        whole_table_reads(
            &plan(&[
                "SEARCH h USING INDEX sqlite_autoindex_play_history_1 (user_id=?)",
                "USE TEMP B-TREE FOR ORDER BY"
            ]),
            false
        )
        .is_empty()
    );
}

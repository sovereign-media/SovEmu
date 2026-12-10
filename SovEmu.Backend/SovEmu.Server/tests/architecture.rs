//! The workspace's shape, checked: which of SovEmu's crates each may depend on (the graph in
//! `CLAUDE.md`), that the areas stay free of the web framework and GraphQL, and that every SQL
//! statement names only tables its own crate owns (`sovemu_db::OWNERS`), or reads a view another
//! publishes (`sovemu_db::VIEWS`).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Each of SovEmu's crates, and the only SovEmu crates it may depend on (normal and build
/// dependencies; dev-dependencies are the tests' business). A new crate or a new edge changes
/// this, `CLAUDE.md`'s graph and the project table together.
const GRAPH: &[(&str, &[&str])] = &[
    // The worker's side: never linked by anything on the server's side.
    ("sovemu-libretro-ffi", &[]),
    ("sovemu-test-core", &["sovemu-libretro-ffi"]),
    ("sovemu-retro-host", &["sovemu-libretro-ffi"]),
    ("sovemu-media", &[]),
    ("sovemu-worker", &["sovemu-retro-host", "sovemu-media", "sovemu-protocol", "sovemu-ipc"]),
    // Shared by both sides.
    ("sovemu-protocol", &[]),
    ("sovemu-ipc", &["sovemu-protocol"]),
    // The server's side: leaves.
    ("sovemu-library", &[]),
    ("sovemu-assets", &[]),
    ("sovemu-identity", &[]),
    ("sovemu-relay", &[]),
    ("sovemu-port-mapping", &[]),
    ("sovemu-sessions", &["sovemu-library", "sovemu-protocol", "sovemu-ipc"]),
    // Foundations.
    ("sovemu-controllers", &["sovemu-library"]),
    (
        "sovemu-config",
        &[
            "sovemu-controllers",
            "sovemu-identity",
            "sovemu-ipc",
            "sovemu-library",
            "sovemu-sessions",
        ],
    ),
    ("sovemu-db", &[]),
    ("sovemu-jobs", &[]),
    // Areas, each above the ones before it.
    (
        "sovemu-settings",
        &[
            "sovemu-config",
            "sovemu-db",
            "sovemu-identity",
            "sovemu-ipc",
            "sovemu-library",
            "sovemu-sessions",
        ],
    ),
    (
        "sovemu-catalog",
        &[
            "sovemu-config",
            "sovemu-db",
            "sovemu-identity",
            "sovemu-jobs",
            "sovemu-library",
            "sovemu-sessions",
            "sovemu-settings",
        ],
    ),
    (
        "sovemu-play",
        &[
            "sovemu-assets",
            "sovemu-catalog",
            "sovemu-config",
            "sovemu-controllers",
            "sovemu-db",
            "sovemu-identity",
            "sovemu-ipc",
            "sovemu-library",
            "sovemu-port-mapping",
            "sovemu-protocol",
            "sovemu-relay",
            "sovemu-sessions",
            "sovemu-settings",
        ],
    ),
    (
        "sovemu-ops",
        &[
            "sovemu-catalog",
            "sovemu-config",
            "sovemu-db",
            "sovemu-identity",
            "sovemu-jobs",
            "sovemu-library",
            "sovemu-play",
            "sovemu-protocol",
            "sovemu-sessions",
            "sovemu-settings",
        ],
    ),
    // The API over the areas, and the binary that wires everything together.
    (
        "sovemu-api",
        &[
            "sovemu-assets",
            "sovemu-catalog",
            "sovemu-config",
            "sovemu-controllers",
            "sovemu-db",
            "sovemu-identity",
            "sovemu-ipc",
            "sovemu-jobs",
            "sovemu-library",
            "sovemu-ops",
            "sovemu-play",
            "sovemu-port-mapping",
            "sovemu-protocol",
            "sovemu-sessions",
            "sovemu-settings",
        ],
    ),
    (
        "sovemu-server",
        &[
            "sovemu-api",
            "sovemu-assets",
            "sovemu-catalog",
            "sovemu-config",
            "sovemu-db",
            "sovemu-identity",
            "sovemu-jobs",
            "sovemu-library",
            "sovemu-ops",
            "sovemu-play",
            "sovemu-sessions",
            "sovemu-settings",
        ],
    ),
];

/// The areas and foundations: their logic is reached through the API, never served by them.
const NO_WEB: &[&str] = &[
    "sovemu-controllers",
    "sovemu-config",
    "sovemu-db",
    "sovemu-jobs",
    "sovemu-settings",
    "sovemu-catalog",
    "sovemu-play",
    "sovemu-ops",
];
/// What [`NO_WEB`] crates never depend on. GraphQL derives are allowed behind an optional
/// `graphql` feature, which only the API turns on.
const WEB: &[&str] = &["axum", "async-graphql", "async-graphql-axum", "tower", "tower-http"];

#[derive(Debug)]
struct Dependency {
    name: String,
    kind: Option<String>,
    optional: bool,
}

/// The workspace's packages and their declared dependencies, from `cargo metadata`.
fn packages() -> BTreeMap<String, (PathBuf, Vec<Dependency>)> {
    let output = std::process::Command::new(env!("CARGO"))
        .args(["metadata", "--no-deps", "--format-version", "1", "--offline"])
        .current_dir(workspace())
        .output()
        .expect("cargo metadata runs");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    metadata["packages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            let dir = Path::new(p["manifest_path"].as_str().unwrap()).parent().unwrap().to_owned();
            let deps = p["dependencies"]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| Dependency {
                    name: d["name"].as_str().unwrap().to_owned(),
                    kind: d["kind"].as_str().map(str::to_owned),
                    optional: d["optional"].as_bool().unwrap_or(false),
                })
                .collect();
            (p["name"].as_str().unwrap().to_owned(), (dir, deps))
        })
        .collect()
}

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_owned()
}

#[test]
fn crates_depend_only_on_what_the_graph_allows() {
    let graph: BTreeMap<&str, BTreeSet<&str>> =
        GRAPH.iter().map(|(name, deps)| (*name, deps.iter().copied().collect())).collect();
    let mut problems = Vec::new();
    for (name, (_, deps)) in packages() {
        let Some(allowed) = graph.get(name.as_str()) else {
            problems.push(format!("{name} is not in the graph (tests/architecture.rs, CLAUDE.md)"));
            continue;
        };
        for d in deps.iter().filter(|d| d.kind.as_deref() != Some("dev")) {
            if d.name.starts_with("sovemu-") && !allowed.contains(d.name.as_str()) {
                problems
                    .push(format!("{name} depends on {}, which the graph does not allow", d.name));
            }
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn areas_have_no_web_framework() {
    let mut problems = Vec::new();
    for (name, (_, deps)) in packages() {
        if !NO_WEB.contains(&name.as_str()) {
            continue;
        }
        for d in deps.iter().filter(|d| d.kind.as_deref() != Some("dev")) {
            let graphql_feature = d.name == "async-graphql" && d.optional;
            if WEB.contains(&d.name.as_str()) && !graphql_feature {
                problems.push(format!(
                    "{name} depends on {}: an area is reached through the API",
                    d.name
                ));
            }
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// The tables and views the SQL string literals in a file's code name, each with the keyword
/// before it (`FROM`, `JOIN`, `INTO`, `UPDATE`, `TABLE`). Not its tests: a test may set up
/// another area's rows as fixtures.
fn sql_tables(source: &str) -> BTreeSet<(String, String)> {
    let code = source.split("#[cfg(test)]").next().unwrap_or_default();
    let mut tables = BTreeSet::new();
    let mut rest = code;
    while let Some(start) = rest.find('"') {
        let after = &rest[start + 1..];
        let mut end = None;
        let mut escaped = false;
        for (i, c) in after.char_indices() {
            match c {
                '\\' if !escaped => escaped = true,
                '"' if !escaped => {
                    end = Some(i);
                    break;
                }
                _ => escaped = false,
            }
        }
        let Some(end) = end else { break };
        let literal = &after[..end];
        let words: Vec<&str> =
            literal.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).collect();
        for pair in words.windows(2) {
            if matches!(pair[0], "FROM" | "JOIN" | "INTO" | "UPDATE" | "TABLE")
                && !pair[1].is_empty()
            {
                tables.insert((pair[0].to_owned(), pair[1].to_owned()));
            }
        }
        rest = &after[end + 1..];
    }
    tables
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n != "target") {
                rust_files(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Files that read every table by design, each for a reason of its own.
const EVERY_TABLE: &[(&str, &str)] = &[
    // The index check: asks SQLite how every crate's hot queries would run.
    ("SovEmu.Server/src/query_plans.rs", "checks the plans of every crate's hot queries"),
    // The whole server's tests, over HTTP, with fixtures in every table.
    ("SovEmu.Server/src/http_tests.rs", "the server's tests, with fixtures in every table"),
    // Backups copy the database file whole.
    ("SovEmu.Ops/src/backup.rs", "copies the database whole"),
    // The ownership list itself.
    ("SovEmu.Db/src/lib.rs", "the list of owners"),
];

#[test]
fn every_query_names_only_its_own_crates_tables() {
    let owners: BTreeMap<&str, &str> = sovemu_db::OWNERS.iter().copied().collect();
    let views: BTreeMap<&str, &str> = sovemu_db::VIEWS.iter().copied().collect();
    let root = workspace();
    let mut problems = Vec::new();
    for (name, (dir, _)) in packages() {
        let mut files = Vec::new();
        rust_files(&dir.join("src"), &mut files);
        for file in files {
            let relative = file.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
            if EVERY_TABLE.iter().any(|(f, _)| *f == relative) {
                continue;
            }
            let source = std::fs::read_to_string(&file).unwrap();
            for (keyword, table) in sql_tables(&source) {
                let read = matches!(keyword.as_str(), "FROM" | "JOIN");
                if let Some(owner) = views.get(table.as_str()) {
                    if !read && *owner != name {
                        problems
                            .push(format!("{relative}: {table} is a view of {owner}'s: read only"));
                    }
                    continue;
                }
                // SQLite's own (`sqlite_master`) and temporary tables are nobody's.
                let Some(owner) = owners.get(table.as_str()) else { continue };
                if *owner != name {
                    problems.push(format!("{relative}: {table} is {owner}'s; ask {owner} instead"));
                }
            }
        }
    }
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn every_table_has_an_owner() {
    let mut files: Vec<_> = std::fs::read_dir(workspace().join("SovEmu.Db/migrations"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    files.sort();
    // The tables and views the migrations leave, in the order they run.
    let mut tables = BTreeSet::new();
    for path in files {
        let sql = std::fs::read_to_string(path).unwrap();
        let words: Vec<&str> = sql
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty())
            .collect();
        for (i, w) in words.windows(2).enumerate() {
            // The name after `CREATE TABLE` or `DROP TABLE`, past `IF NOT EXISTS` / `IF EXISTS`.
            let rest = &words[i + 2..];
            let name = match rest {
                ["IF", "NOT", "EXISTS", t, ..] | ["IF", "EXISTS", t, ..] | [t, ..] => t.to_string(),
                [] => continue,
            };
            match w {
                ["CREATE", "TABLE" | "VIEW"] => {
                    tables.insert(name);
                }
                ["DROP", "TABLE" | "VIEW"] => {
                    tables.remove(&name);
                }
                _ => {}
            }
        }
    }
    let owners: BTreeSet<&str> =
        sovemu_db::OWNERS.iter().chain(sovemu_db::VIEWS).map(|(t, _)| *t).collect();
    let tables: BTreeSet<&str> = tables.iter().map(String::as_str).collect();
    let missing: Vec<_> = tables.difference(&owners).collect();
    assert!(missing.is_empty(), "tables without an owner in sovemu_db::OWNERS: {missing:?}");
    let gone: Vec<_> = owners.difference(&tables).collect();
    assert!(gone.is_empty(), "sovemu_db::OWNERS names tables no migration leaves: {gone:?}");
}

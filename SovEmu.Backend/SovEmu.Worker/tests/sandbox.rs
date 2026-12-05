//! `sovemu-worker sandbox`: what a session's sandbox lets a worker read, with a data folder laid
//! out as the server's beside the folders a game is played from.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

/// Runs `sovemu-worker sandbox`, letting in `read` and trying `try_read`, with its own temp
/// folder (`tmp`, which the sandbox lets in): its JSON report.
fn sandbox(tmp: &Path, read: &[&Path], try_read: &[&Path]) -> Value {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sovemu-worker"));
    command.env("TMPDIR", tmp).arg("sandbox");
    for path in read {
        command.arg("--read").arg(path);
    }
    for path in try_read {
        command.arg("--try-read").arg(path);
    }
    let out = command.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Whether `report` says `path` could be read inside the sandbox.
fn readable(report: &Value, path: &Path) -> bool {
    let entry = report["readable"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| Path::new(e[0].as_str().unwrap()) == path);
    entry.unwrap_or_else(|| panic!("{} not tried: {report}", path.display()))[1].as_bool().unwrap()
}

#[test]
fn a_sandboxed_worker_reads_the_library_but_not_the_servers_data() {
    let dir = std::env::temp_dir().join(format!("sovemu-sandbox-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let data = dir.join("data");
    let library = dir.join("library/nes");
    let tmp = dir.join("tmp");
    for d in [&data.join("saves/7/nes"), &data.join("saves/8/nes"), &library, &tmp] {
        std::fs::create_dir_all(d).unwrap();
    }
    let file = |path: PathBuf| {
        std::fs::write(&path, b"x").unwrap();
        path
    };
    let game = file(library.join("Game (USA).nes"));
    let secrets = file(data.join("server.json"));
    let database = file(data.join("sovemu.db"));
    let other_save = file(data.join("saves/8/nes/Game (USA).srm"));

    let report = sandbox(&tmp, &[&library], &[&game, &secrets, &database, &other_save, &data]);
    if report["enforced"] == "none" {
        eprintln!("no Landlock in this kernel: nothing to check ({report})");
        return;
    }
    assert!(readable(&report, &game), "{report}");
    for closed in [&secrets, &database, &other_save, &data] {
        assert!(!readable(&report, closed), "{} readable: {report}", closed.display());
    }
    std::fs::remove_dir_all(&dir).ok();
}

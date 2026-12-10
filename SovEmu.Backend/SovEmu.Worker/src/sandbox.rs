//! The session's sandbox: what the worker may open once its core can run.
//!
//! A core is C parsing a file a player picked (and cheat codes a player typed), so a bug in one
//! could run code in the worker. The worker runs as the server's own user, which can read the
//! server's secrets (`server.json`), its database and every player's saves. So before anything
//! of the core's runs, the worker shuts itself in with Landlock, the kernel's unprivileged
//! access control, and from then on may only:
//!
//! - **read** the system's libraries and configuration (`/usr`, `/lib*`, `/etc`, `/bin`,
//!   `/sbin`), `/proc` and `/sys`, the worker's own folder and the core's, the game and the
//!   folders a game is played from (the library, and the server's copies of it), the BIOS
//!   folder and anything else the server names (`--sandbox-read`);
//! - **write** the player's own save and state folders for this game, the session's system
//!   folder, the temp folder (patched copies, merged system folders), which for a game is the
//!   session's own (the server sets `TMPDIR`, and removes it when the worker exits), `/dev`
//!   (GPUs, `/dev/shm`) and Mesa's shader cache;
//! - open no TCP connection and listen on no TCP port (UDP, the stream's, is untouched);
//! - signal, or reach an abstract socket of, any process outside the sandbox, the server
//!   included. Landlock also keeps it from tracing one, so `/proc/<server>/environ`, `mem` and
//!   `fd` stay closed although `/proc` is readable.
//!
//! Landlock restricts the thread that asks and the threads it starts after, never one already
//! running, so [`enter`] refuses unless the worker is still one thread: it is the first thing a
//! session does. Where the kernel has no Landlock (before 5.13, or not enabled), or has an older
//! version of it, the worker runs with what it has, and the server says so at startup (the
//! `sandbox` subcommand). `SovEmu__Sessions__Sandbox=false` turns it off.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::Serialize;

/// The system folders every worker reads (and runs code from: the dynamic loader, libraries).
/// A missing one is skipped.
const SYSTEM: &[&str] = &["/usr", "/lib", "/lib32", "/lib64", "/libx32", "/bin", "/sbin", "/etc"];

/// What the kernel shows of itself and its devices: read only. The server's own entries stay
/// closed (see the module docs).
const KERNEL: &[&str] = &["/proc", "/sys"];

/// What a sandboxed worker may open.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Policy {
    /// Read (and run) these and everything under them.
    pub(crate) read: Vec<PathBuf>,
    /// Read, write, create and remove these and everything under them.
    pub(crate) write: Vec<PathBuf>,
}

impl Policy {
    /// What every sandboxed worker needs: the system, its own binary's folder, the temp folder,
    /// the devices and Mesa's shader cache.
    pub(crate) fn base() -> Self {
        let mut policy = Self::default();
        policy.read.extend(SYSTEM.iter().chain(KERNEL).map(PathBuf::from));
        if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_owned))
        {
            policy.read.push(dir);
        }
        policy.write.push(std::env::temp_dir());
        policy.write.push(PathBuf::from("/dev"));
        if let Some(cache) = shader_cache() {
            policy.write.push(cache);
        }
        // An instrumented build's coverage (cargo-llvm-cov), written as the worker exits.
        if let Some(dir) = std::env::var_os("LLVM_PROFILE_FILE")
            .and_then(|f| PathBuf::from(f).parent().map(Path::to_owned))
            .filter(|d| !d.as_os_str().is_empty())
        {
            policy.write.push(dir);
        }
        policy
    }

    /// A game session's: [`base`](Self::base), the core's folder, the game's folder and patch,
    /// the server's `extra_read` folders (the library and the BIOS folder), and the session's
    /// system, save and state folders to write.
    pub(crate) fn session(
        core: &Path,
        rom: Option<&Path>,
        patch: Option<&Path>,
        extra_read: &[PathBuf],
        write: &[&Path],
    ) -> Self {
        let mut policy = Self::base();
        policy.read.extend(core.parent().map(Path::to_owned));
        // The folder, not only the file: a cue sheet's tracks, a playlist's discs and an arcade
        // set's parent sets sit beside it.
        policy.read.extend(rom.and_then(Path::parent).map(Path::to_owned));
        policy.read.extend(patch.map(Path::to_owned));
        policy.read.extend(extra_read.iter().cloned());
        policy.write.extend(write.iter().map(|p| p.to_path_buf()));
        policy
    }
}

/// Mesa's shader cache, `$XDG_CACHE_HOME` or `$HOME/.cache`, made now so it can be allowed (a
/// path must exist to be). Not `$HOME` itself: in the image that is the data folder.
fn shader_cache() -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_CACHE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// How much of the sandbox the kernel enforces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
// Only Linux has Landlock: elsewhere nothing is ever enforced.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) enum Enforced {
    /// Everything this module asks for.
    Full,
    /// Files, but not all of the rest (an older Landlock: no TCP or signal rules before 6.7 and
    /// 6.12).
    Partial,
    /// Nothing: no Landlock in this kernel, or it is turned off.
    None,
}

/// What [`enter`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(crate) struct Status {
    pub(crate) enforced: Enforced,
    /// The kernel's Landlock version (0: none).
    pub(crate) abi: u32,
}

/// Shuts this process in to `policy`, for good. Paths that do not exist are skipped. Fails if
/// the worker has started a thread already (it would stay outside), or the kernel refuses the
/// rules it supports.
#[cfg(target_os = "linux")]
pub(crate) fn enter(policy: &Policy) -> Result<Status> {
    use anyhow::{Context, bail};
    use landlock::{
        ABI, Access, AccessFs, AccessNet, LandlockStatus, PathBeneath, PathFd, Ruleset,
        RulesetAttr, RulesetCreatedAttr, RulesetStatus, Scope,
    };

    let threads = std::fs::read_dir("/proc/self/task").map(|d| d.count()).unwrap_or(1);
    if threads != 1 {
        bail!("the sandbox must be entered before any thread starts ({threads} running)");
    }
    let abi = ABI::V6;
    let mut ruleset = Ruleset::default()
        .handle_access(AccessFs::from_all(abi))?
        .handle_access(AccessNet::BindTcp | AccessNet::ConnectTcp)?
        .scope(Scope::AbstractUnixSocket | Scope::Signal)?
        .create()?;
    let rules =
        [(&policy.read, AccessFs::from_read(abi)), (&policy.write, AccessFs::from_all(abi))];
    for (paths, access) in rules {
        for path in paths {
            let Ok(meta) = std::fs::metadata(path) else { continue };
            // A file takes only a file's rights (no listing or making entries in it).
            let access = if meta.is_dir() { access } else { access & AccessFs::from_file(abi) };
            let fd = PathFd::new(path).with_context(|| format!("opening {}", path.display()))?;
            ruleset = ruleset
                .add_rule(PathBeneath::new(fd, access))
                .with_context(|| format!("allowing {}", path.display()))?;
        }
    }
    let status = ruleset.restrict_self().context("entering the sandbox")?;
    let abi = match status.landlock {
        LandlockStatus::Available { effective_abi, .. } => effective_abi as u32,
        _ => 0,
    };
    let enforced = match status.ruleset {
        RulesetStatus::FullyEnforced => Enforced::Full,
        RulesetStatus::PartiallyEnforced => Enforced::Partial,
        RulesetStatus::NotEnforced => Enforced::None,
    };
    Ok(Status { enforced, abi })
}

/// Landlock is Linux's: elsewhere (a developer's Mac) the worker runs unsandboxed.
#[cfg(not(target_os = "linux"))]
pub(crate) fn enter(_policy: &Policy) -> Result<Status> {
    Ok(Status { enforced: Enforced::None, abi: 0 })
}

/// Logs what [`enter`] did, once per session.
pub(crate) fn log(status: &Status) {
    match status.enforced {
        Enforced::Full => tracing::debug!(abi = status.abi, "sandboxed"),
        Enforced::Partial => tracing::debug!(abi = status.abi, "sandboxed (not every rule)"),
        Enforced::None => tracing::debug!("not sandboxed: this kernel has no Landlock"),
    }
}

/// The `sandbox` subcommand's answer: what a session's sandbox is here, and whether each of the
/// paths it was asked to try could still be read inside it.
#[derive(Debug, Serialize)]
pub(crate) struct Report {
    #[serde(flatten)]
    pub(crate) status: Status,
    pub(crate) readable: Vec<(PathBuf, bool)>,
}

/// `sovemu-worker sandbox`: enters [`Policy::base`] plus `read`, then tries to read each of
/// `try_read` (a file is read, a folder listed). The server runs it at startup to say whether
/// sessions are sandboxed; the tests, to see what a sandboxed worker can reach.
pub(crate) fn report(read: &[PathBuf], try_read: &[PathBuf]) -> Result<Report> {
    let mut policy = Policy::base();
    policy.read.extend(read.iter().cloned());
    let status = enter(&policy)?;
    let readable = try_read
        .iter()
        .map(|p| {
            let ok =
                if p.is_dir() { std::fs::read_dir(p).is_ok() } else { std::fs::read(p).is_ok() };
            (p.clone(), ok)
        })
        .collect();
    Ok(Report { status, readable })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_reads_its_game_folder_and_writes_only_its_own_folders() {
        let p = Policy::session(
            Path::new("/opt/sovemu/cores/fceumm_libretro.so"),
            Some(Path::new("/sov-library/nes/Game (USA).nes")),
            Some(Path::new("/sov-library/nes/Game (USA).ips")),
            &[PathBuf::from("/sov-data/bios")],
            &[Path::new("/sov-data/saves/7/nes"), Path::new("/tmp/sovemu-bios-abc")],
        );
        for read in ["/usr", "/etc", "/proc", "/opt/sovemu/cores", "/sov-library/nes"] {
            assert!(p.read.contains(&PathBuf::from(read)), "{read} in {p:?}");
        }
        assert!(p.read.contains(&PathBuf::from("/sov-library/nes/Game (USA).ips")));
        assert!(p.read.contains(&PathBuf::from("/sov-data/bios")));
        assert!(p.write.contains(&PathBuf::from("/sov-data/saves/7/nes")));
        assert!(p.write.contains(&PathBuf::from("/dev")));
        // Nothing of the data folder but the player's own saves: not the folder, not its
        // database or secrets, not another player's saves.
        for path in p.read.iter().chain(&p.write) {
            assert_ne!(path, Path::new("/sov-data"), "{p:?}");
            assert_ne!(path, Path::new("/sov-data/saves"), "{p:?}");
            assert_ne!(path, Path::new("/sov-data/saves/7"), "{p:?}");
        }
    }

    #[test]
    fn the_shader_cache_is_never_home_itself() {
        let cache = shader_cache();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        if let (Some(cache), Some(home)) = (cache, home) {
            assert_ne!(cache, home);
        }
    }
}

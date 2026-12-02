//! The server's own choices, beyond the environment: each system's emulator settings (core
//! options and run-ahead, [`emulator`]), the installed cores ([`cores`]), and how every client
//! looks and sounds (backgrounds and system photos, [`appearance`]; menu music, [`music`]).
//! Owns `core_options`, `system_settings`, `system_run_ahead` and `server_settings`.
//!
//! What a setting in the environment says always wins over what is stored here: the admin page
//! shows it locked.

pub mod appearance;
pub mod cores;
pub mod emulator;
mod error;
pub mod music;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use sovemu_config::Config;
use sovemu_library::systems::System;
use sovemu_sessions::gpu::GpuStatus;
use sovemu_sessions::workers::Workers;
use sqlx::SqlitePool;

pub use error::{Error, Result};

/// The settings area: what its work needs. Cheap to clone: shared.
#[derive(Clone)]
pub struct Settings {
    pub db: SqlitePool,
    pub config: Arc<Config>,
    /// Probes cores for the options they declare.
    pub workers: Arc<Workers>,
    /// Where 3D systems render, decided at startup.
    pub gpu: Arc<GpuStatus>,
    /// What each core offers as settings, probed once.
    pub core_info: Arc<emulator::CoreInfoCache>,
    /// The backgrounds, system photos and music found, listed again after each library scan.
    appearance: Arc<RwLock<Arc<appearance::Appearance>>>,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings").finish_non_exhaustive()
    }
}

impl Settings {
    /// The area over the server's database, its configuration, its workers and its renderer.
    /// The cores' declared options come from the image's manifest when there is one; the
    /// backgrounds, photos and music are listed now.
    pub fn new(
        db: SqlitePool,
        config: Arc<Config>,
        workers: Arc<Workers>,
        gpu: Arc<GpuStatus>,
    ) -> Self {
        let core_info = Arc::new(emulator::CoreInfoCache::from_manifest(&config.cores_dir));
        let appearance = Arc::new(RwLock::new(Arc::new(load_appearance(&config))));
        Self { db, config, workers, gpu, core_info, appearance }
    }

    /// The backgrounds, system photos and music as last listed.
    pub fn appearance(&self) -> Arc<appearance::Appearance> {
        self.appearance.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Lists the background, photo and music folders again (an image may have been added).
    pub fn reload_appearance(&self) {
        let fresh = Arc::new(load_appearance(&self.config));
        *self.appearance.write().unwrap_or_else(|e| e.into_inner()) = fresh;
    }
}

fn load_appearance(config: &Config) -> appearance::Appearance {
    appearance::Appearance::load(
        &config.background_dirs(),
        &config.builtin_artwork(),
        &config.paths().artwork().systems(),
        &config.paths().artwork(),
    )
}

/// The installed core for a system, if any: the one `SovEmu__Systems__<id>__Core` names, or
/// else the first of SovEmu's choices that is installed.
pub fn find_core(config: &Config, system: &System) -> Option<PathBuf> {
    let chosen = config.systems.get(system.id).and_then(|s| s.core.as_deref());
    let names: Vec<&str> = chosen.map_or_else(|| system.cores.to_vec(), |c| vec![c]);
    names.iter().find_map(|name| {
        ["so", "dylib", "dll"]
            .iter()
            .map(|ext| config.cores_dir.join(format!("{name}_libretro.{ext}")))
            .find(|p| p.is_file())
    })
}

/// Whether a system is offered (`SovEmu__Systems__<id>__Enabled=false` hides it).
pub fn enabled(config: &Config, id: &str) -> bool {
    config.systems.get(id).and_then(|s| s.enabled).unwrap_or(true)
}

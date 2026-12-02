//! The library as players see it: its games and systems ([`games`]), scanning the ROM folder
//! into them ([`library`], [`releases`]), their information and artwork from metadata services
//! ([`metadata`]), search, soft patches, favourites and collections, Home's rows, and what an
//! admin sees wrong with the library ([`attention`]). The library's jobs (scans, mirror syncs,
//! lookups, downloads, reconciling) are [`admin`]'s work, run by `sovemu_jobs`.
//!
//! Owns `games`, `game_discs`, `game_metadata`, `game_media`, `game_lookups`, `game_patches`,
//! `patch_choices`, `scan_skipped`, `favourites`, `collections`, `collection_games` and
//! `play_history`: other areas ask through these modules.

pub mod admin;
pub mod attention;
pub mod collections;
mod error;
pub mod games;
pub mod home;
pub mod library;
pub mod metadata;
pub mod patches;
pub mod releases;
pub mod search;

use std::sync::{Arc, Mutex, RwLock};

use sovemu_config::Config;
use sovemu_jobs::Jobs;
use sovemu_library::decorations::Decorations;
use sovemu_library::mirror::SyncStatus;
use sovemu_sessions::gpu::GpuStatus;
use sovemu_settings::Settings;
use sqlx::SqlitePool;

pub use error::{Error, Result};

/// The catalog area: what its work needs. Cheap to clone: shared.
#[derive(Clone)]
pub struct Catalog {
    pub db: SqlitePool,
    pub config: Arc<Config>,
    /// The metadata services, and the state of their lookups.
    pub metadata: Arc<metadata::Metadata>,
    /// The current or last mirror sync, in `mirror` mode.
    pub mirror: Arc<Mutex<SyncStatus>>,
    /// Where 3D systems render: whether they can be played here.
    pub gpu: Arc<GpuStatus>,
    /// Runs the library's jobs.
    pub jobs: Jobs,
    /// Games per system, counted when the library changes.
    pub game_counts: Arc<library::GameCounts>,
    /// Each system's box shape, from the library's own boxes.
    pub box_shapes: Arc<library::BoxShapes>,
    /// Backgrounds and photos are listed again with each scan.
    pub settings: Settings,
    /// The decoration sets found, listed again after each scan.
    decorations: Arc<RwLock<Arc<Decorations>>>,
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog").finish_non_exhaustive()
    }
}

impl Catalog {
    /// The catalog over the server's database, with the library's counts and shapes read from
    /// it and the decoration folders listed.
    pub async fn new(
        db: SqlitePool,
        config: Arc<Config>,
        metadata: Arc<metadata::Metadata>,
        gpu: Arc<GpuStatus>,
        jobs: Jobs,
        settings: Settings,
    ) -> sqlx::Result<Self> {
        let game_counts = Arc::new(library::GameCounts::load(&db).await?);
        let box_shapes = Arc::new(library::BoxShapes::load(&db).await?);
        let decorations =
            Arc::new(RwLock::new(Arc::new(Decorations::load(&config.decoration_dirs()))));
        Ok(Self {
            db,
            config,
            metadata,
            mirror: Arc::default(),
            gpu,
            jobs,
            game_counts,
            box_shapes,
            settings,
            decorations,
        })
    }

    /// The decoration sets as last listed.
    pub fn decorations(&self) -> Arc<Decorations> {
        self.decorations.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Lists the decoration folders again (a set may have been added).
    pub fn reload_decorations(&self) {
        let fresh = Arc::new(Decorations::load(&self.config.decoration_dirs()));
        *self.decorations.write().unwrap_or_else(|e| e.into_inner()) = fresh;
    }
}

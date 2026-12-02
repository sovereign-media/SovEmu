//! Playing games: starting a session for a player and driving it ([`sessions`]), and what each
//! player keeps for playing (cheats, controller mappings, display filters), what their devices
//! decode and measured ([`capabilities`], [`codec`], [`decode_times`]), the games that failed
//! ([`failures`]) and every game played ([`play_stats`]). Players away from home reach a game
//! through the built-in relay ([`relay`]) and the ports the router is asked to forward
//! ([`port_mapping`]).
//!
//! Owns `play_sessions`, `cheats`, `controller_mappings`, `controller_defaults`,
//! `display_filters` and `device_decode_times`. A game's row and history are the catalog's,
//! its emulator settings the settings area's: asked through them.

pub mod capabilities;
pub mod cheats;
pub mod codec;
pub mod controllers;
pub mod decode_times;
pub mod display_filters;
mod error;
pub mod failures;
pub mod play_stats;
pub mod port_mapping;
pub mod relay;
pub mod sessions;

use std::collections::HashMap;
use std::sync::Arc;

use sovemu_catalog::Catalog;
use sovemu_config::Config;
use sovemu_identity::Identity;
use sovemu_library::cache::Cache;
use sovemu_sessions::encoders::EncoderTest;
use sovemu_sessions::gpu::GpuStatus;
use sovemu_sessions::workers::Workers;
use sovemu_settings::Settings;
use sqlx::SqlitePool;

pub use error::{Error, Result};

/// The play area: what its work needs. Cheap to clone: shared.
#[derive(Clone)]
pub struct Play {
    pub db: SqlitePool,
    pub config: Arc<Config>,
    /// The game sessions' workers.
    pub workers: Arc<Workers>,
    /// Local copies of games on a slow library share.
    pub cache: Arc<Cache>,
    /// Where 3D systems render.
    pub gpu: Arc<GpuStatus>,
    /// What the startup encoder test found: what each codec costs here.
    pub encoders: Arc<EncoderTest>,
    /// The most recent games that failed.
    pub failures: Arc<failures::Failures>,
    /// Accounts and sign-ins: players' names, and each sign-in's device.
    pub identity: Identity,
    /// Games, their rows and their players' history.
    pub catalog: Catalog,
    /// Each system's emulator settings.
    pub settings: Settings,
}

impl std::fmt::Debug for Play {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Play").finish_non_exhaustive()
    }
}

/// Every account's name by its id, for the admin's lists of sessions and failures.
pub async fn usernames(state: &Play) -> Result<HashMap<i64, String>> {
    Ok(state.identity.users().await?.into_iter().map(|u| (u.id, u.username)).collect())
}

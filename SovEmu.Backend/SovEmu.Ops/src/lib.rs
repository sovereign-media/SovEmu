//! Running the server: its background jobs' schedule ([`schedule`]: which jobs this server has,
//! when each runs and what each does), backups, the data folder's storage, the host's and the
//! container's resources, the activity log, what clients report going wrong, the server's
//! recent log and its telemetry, and the admin's About, Streaming and user pages.
//!
//! Owns `activity`, `client_events` and `resource_samples`.

pub mod about;
pub mod activity;
pub mod backup;
pub mod client_events;
mod error;
pub mod logs;
pub mod notices;
pub mod resources;
pub mod schedule;
pub mod storage;
pub mod streaming;
pub mod telemetry;
pub mod user_details;

use std::sync::Arc;

use sovemu_catalog::Catalog;
use sovemu_config::Config;
use sovemu_identity::Identity;
use sovemu_jobs::Jobs;
use sovemu_library::cache::Cache;
use sovemu_play::Play;
use sovemu_play::relay::RelayState;
use sovemu_sessions::workers::Workers;
use sqlx::SqlitePool;

pub use error::{Error, Result};

/// The operations area: what its work needs. Cheap to clone: shared.
#[derive(Clone)]
pub struct Ops {
    pub db: SqlitePool,
    pub config: Arc<Config>,
    pub workers: Arc<Workers>,
    /// The game cache, cleared from the Storage page.
    pub cache: Arc<Cache>,
    /// Accounts and sign-ins, for upkeep and the admin's user page.
    pub identity: Identity,
    /// Runs the jobs this area schedules.
    pub jobs: Jobs,
    /// The library, whose jobs this area schedules.
    pub catalog: Catalog,
    /// Games being played, and the games that failed.
    pub play: Play,
    /// The host's facts and the container's CPU and memory readings.
    pub resources: Arc<resources::Monitor>,
    /// The data folder's last measurement, for the Storage page.
    pub storage: Arc<storage::StorageCache>,
    /// Each user's allowance of client events.
    pub client_events: Arc<client_events::ClientEvents>,
    /// Who did what, and when.
    pub activity: activity::Activity,
    /// The built-in TURN relay, unless its port was taken.
    pub relay: Option<Arc<RelayState>>,
}

impl std::fmt::Debug for Ops {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ops").finish_non_exhaustive()
    }
}

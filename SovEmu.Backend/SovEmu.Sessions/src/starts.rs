//! How far each game start has got, for the player's loading bar.
//!
//! A game can take a minute to start on a slow library. A client starts it with
//! `beginSession(startId)`, which answers at once, and polls `startProgress(startId)` until it is
//! ready, when the status names the session (`docs/GAMEPLAY.md`). The phases come from the server
//! (saving the previous session, starting the worker) and from the worker's `progress` lines
//! (opening the core, reading the game). Entries are dropped a minute after they finish.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;
use sovemu_ipc::LoadPhase;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// Saving and stopping the player's previous session.
    Stopping,
    /// Starting the worker process.
    Launching,
    /// Applying the game's patch.
    Patch,
    /// Opening the emulator core.
    Core,
    /// Reading the game.
    Content,
    Ready,
    Failed,
}

impl Phase {
    /// Its stage of the loading bar (`sovemu_protocol::loading`); none for a failed start.
    pub fn stage(self) -> Option<sovemu_protocol::loading::Stage> {
        use sovemu_protocol::loading::Stage;
        Some(match self {
            Self::Stopping => Stage::Stopping,
            Self::Launching => Stage::Launching,
            Self::Patch => Stage::Patch,
            Self::Core => Stage::Core,
            Self::Content => Stage::Content,
            Self::Ready => Stage::Ready,
            Self::Failed => return None,
        })
    }
}

impl From<LoadPhase> for Phase {
    fn from(p: LoadPhase) -> Self {
        match p {
            LoadPhase::Patch => Self::Patch,
            LoadPhase::Core => Self::Core,
            LoadPhase::Content => Self::Content,
        }
    }
}

/// What a client sees.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StartStatus {
    pub phase: Phase,
    /// Bytes read so far in this phase, where known.
    pub read: Option<u64>,
    /// Bytes this phase will read, when known.
    pub total: Option<u64>,
    /// Since the start began, and since this phase began.
    pub elapsed_ms: u64,
    pub phase_ms: u64,
    pub error: Option<String>,
    /// The session's id, once ready.
    pub session: Option<String>,
}

#[derive(Debug)]
struct Start {
    user_id: i64,
    phase: Phase,
    read: Option<u64>,
    total: Option<u64>,
    began: Instant,
    phase_began: Instant,
    error: Option<String>,
    session: Option<String>,
    finished: Option<Instant>,
}

/// Starts in progress (and recently finished), by client-chosen id.
#[derive(Debug, Default)]
pub struct Starts(Mutex<HashMap<String, Start>>);

/// Finished starts are kept this long, for a poll that lands after the POST returned.
const KEEP: Duration = Duration::from_secs(60);
/// Unfinished ones this long (a worker that never answered is long gone by then).
const ABANDON: Duration = Duration::from_secs(600);
/// Games one player may start in a minute. Each start stops the player's last game and starts a
/// worker, so a client starting games in a loop would keep the server busy doing only that.
pub const PER_MINUTE: usize = 10;
/// Starts one player may have under way at once: a second replaces the first (a player who
/// changed their mind while it loaded), a third is refused.
pub const PENDING: usize = 2;

/// Why a start was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// The player has [`PENDING`] games starting already: wait for them.
    Starting,
    /// The player has started [`PER_MINUTE`] games in the last minute.
    TooMany,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Starting => "games are already starting; wait for them",
            Self::TooMany => "too many games started in the last minute; try again shortly",
        })
    }
}

/// A client's start id: short, and safe to put in a URL.
pub fn valid_id(id: &str) -> bool {
    (8..=64).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

impl Starts {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Start>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records a start, unless `user_id` has [`PENDING`] starting already or has started
    /// [`PER_MINUTE`] in the last minute.
    pub fn begin(&self, id: &str, user_id: i64, now: Instant) -> Result<(), Refused> {
        let mut map = self.map();
        map.retain(|_, s| match s.finished {
            Some(at) => now.duration_since(at) < KEEP,
            None => now.duration_since(s.began) < ABANDON,
        });
        let theirs = || map.values().filter(|s| s.user_id == user_id);
        if theirs().filter(|s| s.finished.is_none()).count() >= PENDING {
            return Err(Refused::Starting);
        }
        // Finished starts are kept a minute, so every start of the last minute is here.
        let recent = theirs().filter(|s| now.duration_since(s.began) < Duration::from_secs(60));
        if recent.count() >= PER_MINUTE {
            return Err(Refused::TooMany);
        }
        map.insert(
            id.to_owned(),
            Start {
                user_id,
                phase: Phase::Launching,
                read: None,
                total: None,
                began: now,
                phase_began: now,
                error: None,
                session: None,
                finished: None,
            },
        );
        Ok(())
    }

    pub fn update(
        &self,
        id: &str,
        phase: Phase,
        read: Option<u64>,
        total: Option<u64>,
        now: Instant,
    ) {
        if let Some(s) = self.map().get_mut(id) {
            if s.phase != phase {
                s.phase = phase;
                s.phase_began = now;
            }
            s.read = read;
            s.total = total;
        }
    }

    /// The start is ready, as session `session`.
    pub fn ready(&self, id: &str, session: &str, now: Instant) {
        if let Some(s) = self.map().get_mut(id) {
            s.session = Some(session.to_owned());
        }
        self.finish(id, None, now);
    }

    pub fn finish(&self, id: &str, error: Option<String>, now: Instant) {
        if let Some(s) = self.map().get_mut(id) {
            s.phase = if error.is_some() { Phase::Failed } else { Phase::Ready };
            s.phase_began = now;
            s.read = None;
            s.total = None;
            s.error = error;
            s.finished = Some(now);
        }
    }

    /// The start `id`, if it is `user_id`'s.
    pub fn get(&self, id: &str, user_id: i64, now: Instant) -> Option<StartStatus> {
        let map = self.map();
        let s = map.get(id).filter(|s| s.user_id == user_id)?;
        let ms = |since: Instant| now.duration_since(since).as_millis() as u64;
        Some(StartStatus {
            phase: s.phase,
            read: s.read,
            total: s.total,
            elapsed_ms: ms(s.began),
            phase_ms: ms(s.phase_began),
            error: s.error.clone(),
            session: s.session.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_a_start_through_its_phases() {
        let starts = Starts::default();
        let t0 = Instant::now();
        starts.begin("start-0001", 7, t0).unwrap();
        assert_eq!(starts.get("start-0001", 7, t0).unwrap().phase, Phase::Launching);
        assert!(starts.get("start-0001", 8, t0).is_none(), "another user's start is private");

        let t1 = t0 + Duration::from_secs(2);
        starts.update("start-0001", Phase::Content, Some(10), Some(100), t1);
        starts.update(
            "start-0001",
            Phase::Content,
            Some(50),
            Some(100),
            t1 + Duration::from_secs(1),
        );
        let s = starts.get("start-0001", 7, t1 + Duration::from_secs(1)).unwrap();
        assert_eq!((s.phase, s.read, s.total), (Phase::Content, Some(50), Some(100)));
        assert_eq!(
            (s.elapsed_ms, s.phase_ms),
            (3000, 1000),
            "the phase clock starts at the change"
        );

        starts.finish("start-0001", Some("no core".into()), t1);
        let s = starts.get("start-0001", 7, t1).unwrap();
        assert_eq!((s.phase, s.error.as_deref()), (Phase::Failed, Some("no core")));
    }

    #[test]
    fn a_ready_start_names_its_session() {
        let starts = Starts::default();
        let t0 = Instant::now();
        starts.begin("start-0002", 7, t0).unwrap();
        assert_eq!(starts.get("start-0002", 7, t0).unwrap().session, None);
        starts.ready("start-0002", "session-9", t0);
        let s = starts.get("start-0002", 7, t0).unwrap();
        assert_eq!((s.phase, s.session.as_deref()), (Phase::Ready, Some("session-9")));
    }

    #[test]
    fn forgets_finished_and_abandoned_starts() {
        let starts = Starts::default();
        let t0 = Instant::now();
        starts.begin("finished-1", 1, t0).unwrap();
        starts.finish("finished-1", None, t0);
        starts.begin("abandoned-1", 2, t0).unwrap();
        let later = t0 + ABANDON + Duration::from_secs(1);
        starts.begin("new-start-1", 1, later).unwrap();
        assert!(starts.get("finished-1", 1, later).is_none());
        assert!(starts.get("abandoned-1", 2, later).is_none());
        assert!(starts.get("new-start-1", 1, later).is_some());
    }

    #[test]
    fn ids_are_url_safe() {
        assert!(valid_id("0f8e2a4c-1b2d-4e5f-9a8b-7c6d5e4f3a2b"));
        assert!(!valid_id("short"));
        assert!(!valid_id("has/slash-in-it"));
        assert!(!valid_id(&"x".repeat(65)));
    }

    #[test]
    fn one_start_at_a_time_and_a_few_a_minute() {
        let starts = Starts::default();
        let t0 = Instant::now();
        starts.begin("first-start", 7, t0).unwrap();
        starts.begin("changed-my-mind", 7, t0).unwrap();
        assert_eq!(starts.begin("third-start", 7, t0), Err(Refused::Starting));
        starts.begin("someone-else", 8, t0).unwrap();
        starts.finish("first-start", None, t0);
        starts.finish("changed-my-mind", None, t0);
        for i in 2..PER_MINUTE {
            let id = format!("start-{i:04}");
            starts.begin(&id, 7, t0).unwrap();
            starts.finish(&id, None, t0);
        }
        assert_eq!(starts.begin("one-too-many", 7, t0), Err(Refused::TooMany));
        starts.begin("a-minute-on", 7, t0 + Duration::from_secs(60)).unwrap();
    }
}

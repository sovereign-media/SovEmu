//! The loading bar (`docs/GAMEPLAY.md`, "The loading bar"): one bar from the moment a player
//! starts a game to its first picture, worked out by the server and the worker so every client
//! shows the same thing. Before the game is ready the server gives it with each `StartStatus`;
//! after, the worker sends it on the control channel ([`crate::ControlOut::Loading`]). Each stage
//! has a stretch of the bar: where it can measure itself (bytes read, the connection check's
//! time against its budget) the bar is exact, and where it cannot it eases towards the stretch's
//! end, always moving and never arriving. A client keeps the bar from moving backwards.

use serde::{Deserialize, Serialize};

/// A stage of a start, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Saving and stopping the player's previous game.
    Stopping,
    /// Starting the emulator's process.
    Launching,
    /// Opening the emulator core.
    Core,
    /// Applying the game's patch to a copy of it.
    Patch,
    /// Reading the game.
    Content,
    /// Loaded: the client connects.
    Ready,
    /// The client reaching the game (its own: only it knows). The spec gives its stretch.
    Connecting,
    /// The worker checking the client's connection before the picture starts.
    Checking,
    /// The game booting, until its first picture.
    Booting,
    /// The game booting out of sight, then the save it continues from loading.
    Continuing,
    /// The first picture has gone out.
    Playing,
}

/// A stage's stretch of the bar, what it is called, and how fast the bar eases through it when
/// it cannot be measured (most of the way in a few `ease_ms`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    pub from: f64,
    pub to: f64,
    pub ease_ms: f64,
    pub label: &'static str,
}

impl Stage {
    pub fn band(self) -> Band {
        let band = |from, to, ease_ms, label| Band { from, to, ease_ms, label };
        match self {
            Self::Stopping => band(0.0, 0.08, 3000.0, "Saving your last game"),
            Self::Launching => band(0.08, 0.12, 1000.0, "Starting the emulator"),
            Self::Core => band(0.12, 0.18, 1500.0, "Loading the emulator"),
            Self::Patch => band(0.18, 0.22, 1500.0, "Applying the patch"),
            Self::Content => band(0.22, 0.85, 15000.0, "Loading the game"),
            Self::Ready => band(0.85, 0.85, 1.0, "Ready"),
            Self::Connecting => band(0.85, 0.88, 3000.0, "Connecting"),
            Self::Checking => band(0.85, 0.97, 1.0, "Checking your connection"),
            Self::Booting => band(0.97, 0.995, 8000.0, "Starting the game"),
            Self::Continuing => band(0.97, 0.995, 8000.0, "Loading your save"),
            Self::Playing => band(1.0, 1.0, 1.0, "Playing"),
        }
    }
}

/// Where the bar is: what to show for a stage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Progress {
    pub stage: Stage,
    /// 0 to 1 along the whole start.
    pub fraction: f64,
    pub label: String,
    /// Megabytes read and seconds waited, or empty.
    pub detail: String,
}

/// Where in its stretch a stage is: `within` (0 to 1) when it can be measured, else eased by
/// the time it has run.
fn along(stage: Stage, within: Option<f64>, stage_ms: u64) -> f64 {
    let band = stage.band();
    let within = within
        .map(|w| w.clamp(0.0, 1.0))
        .unwrap_or_else(|| 1.0 - (-(stage_ms as f64) / band.ease_ms).exp());
    band.from + (band.to - band.from) * within
}

const MB: f64 = 1024.0 * 1024.0;

/// `12.5`, or a whole number from 100 MB.
fn mb(bytes: u64) -> String {
    let mb = bytes as f64 / MB;
    if mb >= 100.0 { format!("{}", mb.round()) } else { format!("{}", (mb * 10.0).round() / 10.0) }
}

/// Seconds are shown once a wait has lasted this long.
const SECONDS_FROM_MS: u64 = 3000;

fn seconds(waited_ms: u64) -> Option<String> {
    (waited_ms >= SECONDS_FROM_MS).then(|| format!("{} s", waited_ms / 1000))
}

/// The bar before the game is ready, from the server's start: its stage, the bytes read in it
/// and the bytes it will read where known, how long the stage and the whole start have run.
pub fn start(
    stage: Stage,
    read: Option<u64>,
    total: Option<u64>,
    stage_ms: u64,
    elapsed_ms: u64,
) -> Progress {
    let within = match (read, total) {
        (Some(read), Some(total)) if total > 0 => Some(read as f64 / total as f64),
        _ => None,
    };
    let mut detail = Vec::new();
    if stage == Stage::Content
        && let Some(read) = read.filter(|r| *r > 0)
    {
        detail.push(match total {
            Some(total) if total > 0 => format!("{} of {} MB", mb(read.min(total)), mb(total)),
            _ => format!("{} MB read", mb(read)),
        });
    }
    detail.extend(seconds(elapsed_ms));
    Progress {
        stage,
        fraction: along(stage, within, stage_ms),
        label: stage.band().label.to_owned(),
        detail: detail.join(" · "),
    }
}

/// The bar once the client is connected, from the worker: the connection check against its
/// budget, then the boot (or a continued game's hidden boot and its save) until the first
/// picture. `stage_ms` is how long the stage has run.
pub fn stream(stage: Stage, check: Option<(u32, u32)>, stage_ms: u64) -> Progress {
    let within = match (stage, check) {
        (Stage::Checking, Some((elapsed, budget))) if budget > 0 => {
            Some(f64::from(elapsed) / f64::from(budget))
        }
        (Stage::Checking, _) | (Stage::Playing, _) => Some(1.0),
        _ => None,
    };
    let detail = match stage {
        Stage::Booting | Stage::Continuing => seconds(stage_ms).unwrap_or_default(),
        _ => String::new(),
    };
    Progress {
        stage,
        fraction: along(stage, within, stage_ms),
        label: stage.band().label.to_owned(),
        detail,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORDER: [Stage; 11] = [
        Stage::Stopping,
        Stage::Launching,
        Stage::Core,
        Stage::Patch,
        Stage::Content,
        Stage::Ready,
        Stage::Connecting,
        Stage::Checking,
        Stage::Booting,
        Stage::Continuing,
        Stage::Playing,
    ];

    #[test]
    fn the_stretches_run_forward_and_fill_the_bar() {
        for stage in ORDER {
            let b = stage.band();
            assert!((0.0..=1.0).contains(&b.from) && b.from <= b.to && b.to <= 1.0, "{stage:?}");
        }
        // Before the game is ready, each stretch starts where the one before ends.
        for pair in ORDER[..6].windows(2) {
            assert_eq!(pair[0].band().to, pair[1].band().from, "{pair:?}");
        }
        // The client's connecting and the worker's check both start at ready; the boot after.
        assert_eq!(Stage::Connecting.band().from, Stage::Ready.band().to);
        assert_eq!(Stage::Checking.band().from, Stage::Ready.band().to);
        assert_eq!(Stage::Booting.band().from, Stage::Checking.band().to);
        assert_eq!(Stage::Playing.band().from, 1.0);
    }

    #[test]
    fn reading_the_game_is_exact_when_its_size_is_known() {
        let p = start(Stage::Content, Some(5 * 1024 * 1024), Some(10 * 1024 * 1024), 900, 4200);
        let b = Stage::Content.band();
        assert!((p.fraction - (b.from + (b.to - b.from) / 2.0)).abs() < 1e-9, "{p:?}");
        assert_eq!(p.label, "Loading the game");
        assert_eq!(p.detail, "5 of 10 MB · 4 s");
        // A disc the core reads itself: no total, so it eases, and counts what it read.
        let p = start(Stage::Content, Some(300 * 1024 * 1024), None, 15_000, 1000);
        assert!(p.fraction > b.from && p.fraction < b.to, "{p:?}");
        assert_eq!(p.detail, "300 MB read");
    }

    #[test]
    fn an_unmeasured_stage_eases_on_without_arriving() {
        let b = Stage::Stopping.band();
        let early = start(Stage::Stopping, None, None, 100, 100).fraction;
        let late = start(Stage::Stopping, None, None, 60_000, 60_000).fraction;
        assert!(b.from < early && early < late && late < b.to + 1e-12, "{early} {late}");
        assert_eq!(start(Stage::Patch, None, None, 0, 0).label, "Applying the patch");
    }

    #[test]
    fn the_stream_follows_the_check_then_the_boot() {
        let half = stream(Stage::Checking, Some((1000, 2000)), 1000);
        let b = Stage::Checking.band();
        assert!((half.fraction - (b.from + b.to) / 2.0).abs() < 1e-9, "{half:?}");
        let boot = stream(Stage::Booting, None, 4000);
        assert!(boot.fraction > Stage::Booting.band().from && boot.fraction < 0.995);
        assert_eq!((boot.label.as_str(), boot.detail.as_str()), ("Starting the game", "4 s"));
        assert_eq!(stream(Stage::Continuing, None, 0).label, "Loading your save");
        assert_eq!(stream(Stage::Playing, None, 0).fraction, 1.0);
    }
}

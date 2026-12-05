//! The admin's Streaming page: the settings that shape every game's stream, and a connection
//! test from the admin's own browser to a game port (`sovemu_sessions::connection_test`), which
//! shows whether the UDP ports are reachable and by which path, before anyone tries to play.

use sovemu_identity::User;
use sovemu_protocol::{SdpKind, SessionDescription};
use sovemu_sessions::Error as SessionError;

use crate::Error;
use crate::Ops;
use sovemu_config::configuration::Setting;

/// The settings that shape a game's stream: its bitrates, keyframes,
/// fast-forward and rewind, and how long it waits for a player.
const STREAMING_SETTINGS: &[&str] = &[
    "SovEmu__Streaming__Video__Kbps",
    "SovEmu__Streaming__Video__MinKbps",
    "SovEmu__Streaming__Video__MaxKbps",
    "SovEmu__Streaming__Audio__Kbps",
    "SovEmu__Streaming__Video__KeyframeInterval",
    "SovEmu__Streaming__Video__DropoutKeyframeMilliseconds",
    "SovEmu__Streaming__Probe__Milliseconds",
    "SovEmu__Streaming__Probe__LanMilliseconds",
    "SovEmu__Streaming__Input__LapseMilliseconds",
    "SovEmu__Sessions__FastForward",
    "SovEmu__Sessions__Rewind__Seconds",
    "SovEmu__Sessions__Rewind__MaxMegabytes",
    "SovEmu__Sessions__IdleTimeoutSeconds",
    "SovEmu__Sessions__HealthSeconds",
];

/// The Streaming page's settings, as the Configuration page shows them.
pub fn settings(state: &Ops) -> Vec<Setting> {
    sovemu_config::configuration::settings_where(&state.config, |name| {
        STREAMING_SETTINGS.contains(&name)
    })
}

/// Answers a player's offer (SDP) with a connection-test worker on a free game port (#395);
/// returns its answer (SDP). Refused, with words to show, when too many tests run or the player
/// has run too many lately.
pub async fn test_connection(state: &Ops, user: &User, sdp: String) -> crate::Result<String> {
    let offer = SessionDescription { kind: SdpKind::Offer, sdp };
    match state.workers.test_connection(offer, user.id).await {
        Ok(answer) => {
            tracing::info!(user = %user.username, "connection test started");
            Ok(answer.sdp)
        }
        Err(e) => {
            tracing::warn!(user = %user.username, error = %e, "connection test could not start");
            Err(match e {
                SessionError::Refused(why) => Error::too_many_requests(why),
                SessionError::NoPort(_) => Error::unavailable(e.to_string()),
                SessionError::Worker(message) => Error::bad_request(message),
                e => Error::bad_gateway(e.to_string()),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_streaming_setting_exists() {
        let config = <sovemu_config::Config as clap::Parser>::parse_from(["sovemu-server"]);
        let names: Vec<String> =
            sovemu_config::configuration::settings(&config).into_iter().map(|s| s.name).collect();
        for name in super::STREAMING_SETTINGS {
            assert!(names.iter().any(|n| n == name), "{name} is not a setting");
        }
    }
}

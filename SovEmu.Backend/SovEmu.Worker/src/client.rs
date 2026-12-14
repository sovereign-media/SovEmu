//! A connected client, as the gameplay contract has it (`docs/GAMEPLAY.md`): its DataChannels,
//! both revisions of their messages, and the controller state they carry.
//!
//! The session sees none of that. It asks what the client holds now ([`Client::controls`], held
//! input already lapsed), takes the client's stats as they come ([`Heard::Stats`]), and hands
//! over what the client is to be told: the ack after a frame ([`Client::ack`]), the link check
//! ([`Client::send_link`]) and the pipeline ([`Client::send_pipeline`]). Which channel each goes
//! on, and in which format, is decided here.

use std::time::{Duration, Instant};

use sovemu_protocol::loading::Progress;
use sovemu_protocol::{
    Analog, CONTROL_CHANNEL, ClientFacts, ClientStats, ControlIn, ControlOut, ControllerState,
    INPUT_CHANNEL, Link, Notice, Pipeline, StateAck, seq_is_newer,
};
use sovemu_retro_host::AnalogSticks;
use str0m::Rtc;
use str0m::channel::{ChannelData, ChannelId};

/// Fast-forward and rewind lapse after half a second without a refresh, whatever
/// `--input-lapse-ms` says: a longer lapse would leave a game fast-forwarding or rewinding
/// longer after a client that went quiet let go.
const HOTKEY_LAPSE: Duration = Duration::from_millis(500);

/// What the client holds, as the game should take it now.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Controls {
    /// Each port's buttons, one bit per libretro `RETRO_DEVICE_ID_JOYPAD_*` id.
    pub(crate) buttons: Vec<u16>,
    /// Each port's sticks and triggers (none: all centred).
    pub(crate) analog: Vec<AnalogSticks>,
    pub(crate) fast_forward: bool,
    pub(crate) rewind: bool,
    /// The client's menu is open: the game holds still.
    pub(crate) paused: bool,
}

/// What a message from the client meant to the session.
#[derive(Debug)]
pub(crate) enum Heard {
    /// Nothing the session acts on (a late packet, a pause, facts, a message it cannot read).
    Nothing,
    /// New controller state: the client is playing.
    Input,
    /// The client's measurements, with the facts it sent once.
    Stats(Box<ClientStats>, ClientFacts),
}

/// One client's end of the session.
#[derive(Debug)]
pub(crate) struct Client {
    input: Option<ChannelId>,
    control: Option<ChannelId>,
    /// How long held buttons and sticks outlast the client's last refresh ([`input_lapsed`]).
    lapse: Duration,
    /// The newest controller state taken.
    input_seq: Newest,
    buttons: Vec<u16>,
    buttons_at: Instant,
    /// Each port's buttons pressed in any state taken since the last frame read them
    /// ([`Client::controls`]): a press whose release arrives before that frame still reaches it.
    pressed: Vec<u16>,
    analog: Vec<AnalogSticks>,
    /// When the sticks last arrived off-centre (none: centred, nothing to lapse).
    analog_at: Option<Instant>,
    fast_forward: bool,
    rewind: bool,
    hotkeys_at: Option<Instant>,
    /// Paused on the control channel, until it says otherwise or closes.
    paused: bool,
    facts: ClientFacts,
    /// The newest state a frame is to acknowledge: its seq and the client's time.
    pending_ack: Option<(u32, u32)>,
    /// The pipeline is due on the control channel (it changed, or the channel has just opened).
    pipeline_due: bool,
}

impl Client {
    pub(crate) fn new(lapse: Duration) -> Self {
        Self {
            input: None,
            control: None,
            lapse,
            input_seq: Newest::default(),
            buttons: Vec::new(),
            buttons_at: Instant::now(),
            pressed: Vec::new(),
            analog: Vec::new(),
            analog_at: None,
            fast_forward: false,
            rewind: false,
            hotkeys_at: None,
            paused: false,
            facts: ClientFacts::default(),
            pending_ack: None,
            pipeline_due: true,
        }
    }

    /// A DataChannel opened: whether it is one of the contract's, so the client is due the link
    /// check's result (if there is one) and the pipeline.
    pub(crate) fn opened(&mut self, id: ChannelId, label: &str) -> bool {
        match label {
            INPUT_CHANNEL => self.input = Some(id),
            CONTROL_CHANNEL => self.control = Some(id),
            _ => return false,
        }
        self.pipeline_due = true;
        true
    }

    /// A DataChannel closed. The input channel's closing lets go of everything held; the
    /// control channel's, of the pause.
    pub(crate) fn closed(&mut self, id: ChannelId) {
        if Some(id) == self.input {
            tracing::warn!("input channel closed: releasing held input");
            self.input = None;
            self.release();
            (self.fast_forward, self.rewind) = (false, false);
        } else if Some(id) == self.control {
            self.control = None;
            self.paused = false;
        }
    }

    /// Whether `id` is one of this client's channels.
    pub(crate) fn owns(&self, id: ChannelId) -> bool {
        Some(id) == self.input || Some(id) == self.control
    }

    /// Takes a message from one of the client's channels.
    pub(crate) fn received(&mut self, data: &ChannelData, now: Instant) -> Heard {
        if Some(data.id) == self.control {
            self.on_control(&data.data)
        } else if Some(data.id) == self.input {
            self.on_input(&data.data, now)
        } else {
            Heard::Nothing
        }
    }

    /// A text message from the control channel.
    fn on_control(&mut self, bytes: &[u8]) -> Heard {
        match std::str::from_utf8(bytes)
            .map_err(|e| e.to_string())
            .and_then(|text| ControlIn::decode(text).map_err(|e| e.to_string()))
        {
            Ok(message) => self.control_message(message),
            Err(e) => {
                tracing::debug!(error = %e, "bad control message");
                Heard::Nothing
            }
        }
    }

    /// A binary message from the input channel: the controller state, taken if it is newer
    /// than the last.
    fn on_input(&mut self, bytes: &[u8], now: Instant) -> Heard {
        let state = match ControllerState::decode(bytes) {
            Ok(state) => state,
            Err(e) => {
                tracing::debug!(error = %e, "bad input message");
                return Heard::Nothing;
            }
        };
        if !self.input_seq.take(state.seq) {
            return Heard::Nothing;
        }
        latch(&mut self.pressed, &state.buttons);
        self.buttons = state.buttons;
        self.buttons_at = now;
        (self.fast_forward, self.rewind) = (state.fast_forward, state.rewind);
        self.hotkeys_at = Some(now);
        self.sticks(state.analog.as_deref().unwrap_or_default(), now);
        self.pending_ack = Some((state.seq, state.client_time_ms));
        Heard::Input
    }

    fn sticks(&mut self, ports: &[Analog], now: Instant) {
        self.analog = ports
            .iter()
            .map(|p| AnalogSticks { left: p.left, right: p.right, l2: p.l2, r2: p.r2 })
            .collect();
        let off_centre = self.analog.iter().any(|s| *s != AnalogSticks::CENTRED);
        self.analog_at = off_centre.then_some(now);
    }

    fn control_message(&mut self, message: ControlIn) -> Heard {
        match message {
            ControlIn::Pause { paused } => self.paused = paused,
            ControlIn::Facts(facts) => self.facts = facts,
            ControlIn::Stats(stats) => return Heard::Stats(stats, self.facts.clone()),
            ControlIn::Unknown => {}
        }
        Heard::Nothing
    }

    /// What the client holds now, for the frame about to run: every button held now, and every
    /// one pressed since the last frame though let go already, so a short press (or a press and
    /// its release arriving together) acts for one frame instead of being missed. Held input it
    /// has stopped refreshing is let go first, and logged: a client that goes quiet while
    /// holding something is a fault worth seeing.
    pub(crate) fn controls(&mut self, now: Instant) -> Controls {
        let held = self.buttons.iter().any(|b| *b != 0);
        if input_lapsed(self.lapse, held, self.buttons_at, self.analog_at, now) {
            tracing::warn!(
                buttons = ?self.buttons,
                silent_ms = now.duration_since(self.buttons_at).as_millis() as u64,
                "client stopped sending input while holding it: released"
            );
            self.release();
        }
        let hotkeys = self.hotkeys_at.is_some_and(|at| now.duration_since(at) < HOTKEY_LAPSE);
        let mut buttons = std::mem::take(&mut self.pressed);
        latch(&mut buttons, &self.buttons);
        Controls {
            buttons,
            analog: self.analog.clone(),
            fast_forward: hotkeys && self.fast_forward,
            rewind: hotkeys && self.rewind,
            paused: self.paused,
        }
    }

    /// Lets go of every button and stick. Fast-forward and rewind lapse on their own, and a
    /// pause holds until the client clears it or its control channel closes.
    fn release(&mut self) {
        self.buttons.clear();
        self.pressed.clear();
        self.analog.clear();
        self.analog_at = None;
    }

    /// Acknowledges the newest packet a frame took, once that frame has run and before its
    /// video goes out, so the first frame the client shows after the ack is the one that
    /// shows the input.
    pub(crate) fn ack(&mut self, rtc: &mut Rtc, frame: u64) {
        let (Some((seq, client_time_ms)), Some(id)) = (self.pending_ack.take(), self.input) else {
            return;
        };
        if let Some(mut channel) = rtc.channel(id) {
            let ack = StateAck { seq, client_time_ms, frame: frame as u32 };
            let _ = channel.write(true, &ack.encode());
        }
    }

    /// Tells the client how the check of its link goes.
    pub(crate) fn send_link(&self, rtc: &mut Rtc, link: &Link) {
        self.send(rtc, &ControlOut::Link(link.clone()));
    }

    /// Sends the pipeline when it `changed`, or once the control channel has opened; whether
    /// it went.
    pub(crate) fn send_pipeline(
        &mut self,
        rtc: &mut Rtc,
        pipeline: &Pipeline,
        changed: bool,
    ) -> bool {
        self.pipeline_due |= changed;
        let sent =
            self.pipeline_due && self.send(rtc, &ControlOut::Pipeline(Box::new(pipeline.clone())));
        if sent {
            self.pipeline_due = false;
        }
        sent
    }

    /// Tells the client where its loading bar is; whether it went (the control channel is open).
    pub(crate) fn send_loading(&self, rtc: &mut Rtc, progress: &Progress) -> bool {
        self.send(rtc, &ControlOut::Loading(progress.clone()))
    }

    /// Tells the player the stream's quality changed.
    pub(crate) fn send_notice(&self, rtc: &mut Rtc, notice: &Notice) {
        self.send(rtc, &ControlOut::Notice(notice.clone()));
    }

    /// Writes `message` on the control channel; whether it is open.
    fn send(&self, rtc: &mut Rtc, message: &ControlOut) -> bool {
        let Some(mut channel) = self.control.and_then(|id| rtc.channel(id)) else { return false };
        let _ = channel.write(false, message.encode().as_bytes());
        true
    }
}

/// Whether held input has gone unrefreshed for `lapse`: buttons held (`held`) and last sent at
/// `buttons_at`, or sticks off-centre and last sent at `analog_at`. Held input lapses after
/// `--input-lapse-ms` (`SovEmu__Streaming__Input__LapseMilliseconds`, 500 by default): every
/// client resends what is held at least every 100 ms, so a release that never arrives (the input
/// channel stalled or closed while the video kept going, the app lost its window) lets go within
/// the lapse instead of holding the button for the rest of the session.
fn input_lapsed(
    lapse: Duration,
    held: bool,
    buttons_at: Instant,
    analog_at: Option<Instant>,
    now: Instant,
) -> bool {
    let stale = |at: Instant| now.duration_since(at) >= lapse;
    (held && stale(buttons_at)) || analog_at.is_some_and(stale)
}

/// Adds each port's `buttons` to `pressed`, growing it to as many ports.
fn latch(pressed: &mut Vec<u16>, buttons: &[u16]) {
    if pressed.len() < buttons.len() {
        pressed.resize(buttons.len(), 0);
    }
    for (p, b) in pressed.iter_mut().zip(buttons) {
        *p |= b;
    }
}

/// The newest sequence number taken from a client's packets: the input channel is unordered,
/// so a packet no newer than it arrived late and is dropped ([`seq_is_newer`]).
#[derive(Debug, Default)]
struct Newest(Option<u32>);

impl Newest {
    /// Whether `seq` is newer than any taken yet; if so it is now the newest.
    fn take(&mut self, seq: u32) -> bool {
        let newer = self.0.is_none_or(|last| seq_is_newer(seq, last));
        if newer {
            self.0 = Some(seq);
        }
        newer
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_input_lets_go_once_the_client_stops_refreshing_it() {
        let lapse = Duration::from_millis(500);
        let t = Instant::now();
        let soon = t + Duration::from_millis(100);
        let late = t + lapse;
        // Left held, refreshed every 100 ms: still held.
        assert!(!input_lapsed(lapse, true, t, None, soon));
        // The refreshes stop (the input channel stalled, the app lost its window): released.
        assert!(input_lapsed(lapse, true, t, None, late));
        // Nothing held: nothing to release, however long the client is quiet.
        assert!(!input_lapsed(lapse, false, t, None, late));
        // A stick pushed over, its heartbeat stopped: released too; a centred one sends none.
        assert!(input_lapsed(lapse, false, t, Some(t), late));
        assert!(!input_lapsed(lapse, false, t, Some(soon), soon + Duration::from_millis(100)));
    }

    #[test]
    fn a_packet_is_taken_only_if_newer_and_a_new_client_starts_afresh() {
        let mut seq = Newest::default();
        assert!(seq.take(1));
        assert!(seq.take(3));
        assert!(!seq.take(2), "late");
        assert!(!seq.take(3), "a duplicate");
        // Numbers wrap.
        let mut wrapping = Newest::default();
        assert!(wrapping.take(u32::MAX));
        assert!(wrapping.take(0));
        // A reconnected client numbers from 1 again: its new `Client` takes it.
        let mut reconnected = Newest::default();
        assert!(reconnected.take(1));
    }

    #[test]
    fn a_longer_lapse_holds_input_through_a_longer_silence() {
        // Raised for a lossy remote link: a second of silence no longer lets go.
        let lapse = Duration::from_millis(1500);
        let t = Instant::now();
        let second = t + Duration::from_millis(1000);
        assert!(!input_lapsed(lapse, true, t, None, second));
        assert!(!input_lapsed(lapse, false, t, Some(t), second));
        // It still lets go once the client has been quiet that long.
        assert!(input_lapsed(lapse, true, t, None, t + lapse));
        assert!(input_lapsed(lapse, false, t, Some(t), t + lapse));
    }

    fn state(seq: u32, buttons: Vec<u16>, analog: Option<Vec<Analog>>) -> Vec<u8> {
        ControllerState {
            seq,
            client_time_ms: seq * 10,
            fast_forward: false,
            rewind: false,
            buttons,
            analog,
        }
        .encode()
    }

    #[test]
    fn a_press_let_go_before_the_frame_still_acts_for_that_frame() {
        let mut client = Client::new(Duration::from_millis(500));
        let t = Instant::now();
        // B pressed and let go, both heard before the frame reads them.
        client.on_input(&state(1, vec![1], None), t);
        client.on_input(&state(2, vec![0], None), t);
        assert_eq!(client.controls(t).buttons, [1]);
        // The next frame sees it let go.
        assert_eq!(client.controls(t).buttons, [0]);
        // A press on a port that has since gone still reaches its frame; a held button stays.
        client.on_input(&state(3, vec![2, 1 << 3], None), t);
        client.on_input(&state(4, vec![2], None), t);
        assert_eq!(client.controls(t).buttons, [2, 1 << 3]);
        assert_eq!(client.controls(t).buttons, [2]);
    }

    #[test]
    fn a_press_held_past_the_lapse_is_let_go_latched_or_not() {
        let lapse = Duration::from_millis(500);
        let mut client = Client::new(lapse);
        let t = Instant::now();
        client.on_input(&state(1, vec![1], None), t);
        assert!(client.controls(t + lapse).buttons.is_empty());
    }

    #[test]
    fn a_state_is_taken_whole_and_only_if_newer() {
        let mut client = Client::new(Duration::from_millis(500));
        let t = Instant::now();
        let stick = Analog { left: (1000, -2000), ..Analog::default() };
        assert!(matches!(
            client.on_input(&state(2, vec![1 << 8], Some(vec![stick])), t),
            Heard::Input
        ));
        let c = client.controls(t);
        assert_eq!(c.buttons, [1 << 8]);
        assert_eq!(c.analog[0].left, (1000, -2000));
        // A late packet changes nothing; the next one without sticks centres them.
        assert!(matches!(client.on_input(&state(1, vec![0], None), t), Heard::Nothing));
        assert_eq!(client.controls(t).buttons, [1 << 8]);
        client.on_input(&state(3, vec![0], None), t);
        let c = client.controls(t);
        assert_eq!(c.buttons, [0]);
        assert!(c.analog.is_empty());
        // Fast-forward and rewind ride in the state, and lapse after half a second.
        let ff = ControllerState {
            seq: 4,
            client_time_ms: 0,
            fast_forward: true,
            rewind: false,
            buttons: vec![0],
            analog: None,
        };
        client.on_input(&ff.encode(), t);
        assert!(client.controls(t).fast_forward);
        assert!(!client.controls(t + HOTKEY_LAPSE).fast_forward);
    }

    #[test]
    fn pause_on_the_control_channel_holds_until_cleared() {
        let mut client = Client::new(Duration::from_millis(500));
        let t = Instant::now();
        let pause = |paused| ControlIn::Pause { paused }.encode();
        client.on_control(pause(true).as_bytes());
        // No refresh needed: the channel is reliable, so a pause never lapses.
        assert!(client.controls(t + Duration::from_secs(60)).paused);
        client.on_control(pause(false).as_bytes());
        assert!(!client.controls(t).paused);
        // Not JSON, or not a known kind: ignored.
        assert!(matches!(client.on_control(b"\xff"), Heard::Nothing));
        assert!(matches!(client.on_control(br#"{"type":"new"}"#), Heard::Nothing));
    }

    #[test]
    fn stats_carry_the_facts_sent_once() {
        let mut client = Client::new(Duration::from_millis(500));
        let facts = r#"{"type":"facts","decoder":"c2.vp9","game_mode":true}"#;
        client.on_control(facts.as_bytes());
        let Heard::Stats(stats, facts) = client.on_control(br#"{"type":"stats","fps":60}"#) else {
            panic!("stats")
        };
        assert_eq!((stats.fps, facts.decoder.as_deref()), (Some(60.0), Some("c2.vp9")));
        assert_eq!((facts.game_mode, facts.wifi_lock), (Some(true), None));
    }
}

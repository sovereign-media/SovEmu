//! A connected client, as the gameplay contract has it (`docs/GAMEPLAY.md`): its DataChannels,
//! both revisions of their messages, and the controller state they carry.
//!
//! The session sees none of that. It asks what the client holds now ([`Client::controls`], held
//! input already lapsed), takes the client's stats as they come ([`Heard::Stats`]), and hands
//! over what the client is to be told: the ack after a frame ([`Client::ack`]), the link check
//! ([`Client::send_link`]) and the pipeline ([`Client::send_pipeline`]). Which channel each goes
//! on, in which format and how often is decided here, by what the client opened: a client with a
//! `control` channel speaks revision 2, one without speaks the messages that came before it.

use std::time::{Duration, Instant};

use sovemu_protocol::input::Analog;
use sovemu_protocol::{
    CONTROL_CHANNEL, ClientFacts, ClientMessage, ClientStats, ControlIn, ControlOut,
    ControllerState, INPUT_CHANNEL, InputAck, Link, Pipeline, StateAck, seq_is_newer,
};
use sovemu_retro_host::AnalogSticks;
use str0m::Rtc;
use str0m::channel::{ChannelData, ChannelId};

/// Fast-forward, rewind and (before revision 2) pause lapse after half a second without a
/// refresh, whatever `--input-lapse-ms` says. A lost button release is put right by the next
/// 100 ms refresh, which carries every button; the lapse only matters once the client goes
/// quiet. Before revision 2, clients stopped sending hotkeys once none was held, so a lost
/// release was put right only by the lapse: a longer one would leave a game fast-forwarding or
/// rewinding longer after the player let go.
const HOTKEY_LAPSE: Duration = Duration::from_millis(500);

/// Without a change, the pipeline goes to a client with no control channel this often: its
/// input channel drops what it loses, so a lost one is replaced soon.
const PIPELINE_RESEND: Duration = Duration::from_secs(2);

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
    /// The client's view of the stream, its facts filled in.
    Stats(Box<ClientStats>),
}

/// One client's end of the session.
#[derive(Debug)]
pub(crate) struct Client {
    input: Option<ChannelId>,
    control: Option<ChannelId>,
    /// How long held buttons and sticks outlast the client's last refresh ([`input_lapsed`]).
    lapse: Duration,
    /// The newest packets taken: buttons (`0x01` or `0x10`) and, before revision 2, sticks
    /// (`0x03`), each numbered on its own.
    input_seq: Newest,
    analog_seq: Newest,
    buttons: Vec<u16>,
    buttons_at: Instant,
    analog: Vec<AnalogSticks>,
    /// When the sticks last arrived off-centre (none: centred, nothing to lapse).
    analog_at: Option<Instant>,
    fast_forward: bool,
    rewind: bool,
    /// Before revision 2, pause was a hotkey, refreshed like the others.
    hotkey_pause: bool,
    hotkeys_at: Option<Instant>,
    /// Paused on the control channel, until it says otherwise or closes.
    control_paused: bool,
    facts: ClientFacts,
    pending_ack: Option<PendingAck>,
    /// When the pipeline last went to the client (none: it is due).
    pipeline_sent_at: Option<Instant>,
}

/// The packet a frame took, acked once that frame has run, in the packet's own format.
#[derive(Debug, Clone, Copy)]
enum PendingAck {
    /// `0x01`, acked with `0x81`: seq and client time.
    Input(u32, u32),
    /// `0x10`, acked with `0x90`.
    State(u32, u32),
}

impl Client {
    pub(crate) fn new(lapse: Duration) -> Self {
        Self {
            input: None,
            control: None,
            lapse,
            input_seq: Newest::default(),
            analog_seq: Newest::default(),
            buttons: Vec::new(),
            buttons_at: Instant::now(),
            analog: Vec::new(),
            analog_at: None,
            fast_forward: false,
            rewind: false,
            hotkey_pause: false,
            hotkeys_at: None,
            control_paused: false,
            facts: ClientFacts::default(),
            pending_ack: None,
            pipeline_sent_at: None,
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
        self.pipeline_sent_at = None;
        true
    }

    /// A DataChannel closed. The input channel's closing lets go of everything held; the
    /// control channel's, of the pause.
    pub(crate) fn closed(&mut self, id: ChannelId) {
        if Some(id) == self.input {
            tracing::warn!("input channel closed: releasing held input");
            self.input = None;
            self.release();
            (self.fast_forward, self.rewind, self.hotkey_pause) = (false, false, false);
        } else if Some(id) == self.control {
            self.control = None;
            self.control_paused = false;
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

    /// A binary message from the input channel, of either revision.
    fn on_input(&mut self, bytes: &[u8], now: Instant) -> Heard {
        match ClientMessage::decode(bytes) {
            Ok(ClientMessage::State(state)) => self.state(state, now),
            Ok(ClientMessage::Input(packet)) => {
                if !self.input_seq.take(packet.seq) {
                    return Heard::Nothing;
                }
                self.buttons = packet.ports;
                self.buttons_at = now;
                self.pending_ack = Some(PendingAck::Input(packet.seq, packet.client_time_ms));
                Heard::Input
            }
            Ok(ClientMessage::Hotkeys(h)) => {
                (self.fast_forward, self.rewind, self.hotkey_pause) =
                    (h.fast_forward, h.rewind, h.pause);
                self.hotkeys_at = Some(now);
                Heard::Nothing
            }
            Ok(ClientMessage::Analog(a)) => {
                if self.analog_seq.take(a.seq) {
                    self.sticks(&a.ports, now);
                }
                Heard::Nothing
            }
            Ok(ClientMessage::Stats(stats)) => self.stats(*stats),
            Err(e) => {
                tracing::debug!(error = %e, "bad input message");
                Heard::Nothing
            }
        }
    }

    /// Revision 2's whole controller state (`0x10`), if it is newer than the last.
    fn state(&mut self, state: ControllerState, now: Instant) -> Heard {
        if !self.input_seq.take(state.seq) {
            return Heard::Nothing;
        }
        self.buttons = state.buttons;
        self.buttons_at = now;
        (self.fast_forward, self.rewind) = (state.fast_forward, state.rewind);
        self.hotkeys_at = Some(now);
        self.sticks(state.analog.as_deref().unwrap_or_default(), now);
        self.pending_ack = Some(PendingAck::State(state.seq, state.client_time_ms));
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
            ControlIn::Pause { paused } => self.control_paused = paused,
            ControlIn::Facts(facts) => self.facts = facts,
            ControlIn::Stats(stats) => return self.stats(*stats),
            ControlIn::Unknown => {}
        }
        Heard::Nothing
    }

    /// Stats with the facts the client sent once filled in: the server and the log see one
    /// record, whichever revision the client speaks.
    fn stats(&self, mut stats: ClientStats) -> Heard {
        if stats.decoder.is_none() {
            stats.decoder.clone_from(&self.facts.decoder);
        }
        stats.low_latency_decode = stats.low_latency_decode.or(self.facts.low_latency_decode);
        stats.game_mode = stats.game_mode.or(self.facts.game_mode);
        stats.wifi_lock = stats.wifi_lock.or(self.facts.wifi_lock);
        Heard::Stats(Box::new(stats))
    }

    /// What the client holds now. Held input it has stopped refreshing is let go first, and
    /// logged: a client that goes quiet while holding something is a fault worth seeing.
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
        Controls {
            buttons: self.buttons.clone(),
            analog: self.analog.clone(),
            fast_forward: hotkeys && self.fast_forward,
            rewind: hotkeys && self.rewind,
            paused: (hotkeys && self.hotkey_pause) || self.control_paused,
        }
    }

    /// Lets go of every button and stick. Hotkeys (pause among them) lapse on their own: a
    /// lapse of buttons must not unpause a game whose menu is still open.
    fn release(&mut self) {
        self.buttons.clear();
        self.analog.clear();
        self.analog_at = None;
    }

    /// Acknowledges the newest packet a frame took, once that frame has run and before its
    /// video goes out, so the first frame the client shows after the ack is the one that
    /// shows the input.
    pub(crate) fn ack(&mut self, rtc: &mut Rtc, frame: u64) {
        let (Some(pending), Some(id)) = (self.pending_ack.take(), self.input) else { return };
        let Some(mut channel) = rtc.channel(id) else { return };
        let _ = match pending {
            PendingAck::Input(seq, client_time_ms) => {
                channel.write(true, &InputAck { seq, client_time_ms, frame: frame as u32 }.encode())
            }
            PendingAck::State(seq, client_time_ms) => {
                channel.write(true, &StateAck { seq, client_time_ms }.encode())
            }
        };
    }

    /// Tells the client how the check of its link goes: on its control channel, or as a `0x83`
    /// (which a client with a control channel ignores).
    pub(crate) fn send_link(&self, rtc: &mut Rtc, link: &Link) {
        if let Some(id) = self.control
            && let Some(mut channel) = rtc.channel(id)
        {
            let _ = channel.write(false, ControlOut::Link(link.clone()).encode().as_bytes());
        } else if let Some(id) = self.input
            && let Some(mut channel) = rtc.channel(id)
        {
            let _ = channel.write(true, &link.encode());
        }
    }

    /// The finished check's result changed (its path): a client with a control channel is
    /// told again; the pipeline carries it to one without.
    pub(crate) fn link_changed(&self, rtc: &mut Rtc, link: &Link) {
        if self.control.is_some() {
            self.send_link(rtc, link);
        }
    }

    /// Sends the pipeline if it is due: on the control channel when it `changed` (without the
    /// link, which goes on its own); else on the input channel then and every
    /// [`PIPELINE_RESEND`], the link inside.
    pub(crate) fn send_pipeline(
        &mut self,
        rtc: &mut Rtc,
        pipeline: &Pipeline,
        changed: bool,
        now: Instant,
    ) {
        if changed {
            self.pipeline_sent_at = None;
        }
        if let Some(id) = self.control {
            if self.pipeline_sent_at.is_none()
                && let Some(mut channel) = rtc.channel(id)
            {
                let message = Pipeline { link: None, ..pipeline.clone() };
                let text = ControlOut::Pipeline(Box::new(message)).encode();
                let _ = channel.write(false, text.as_bytes());
                self.pipeline_sent_at = Some(now);
            }
            return;
        }
        let due = self.pipeline_sent_at.is_none_or(|at| now.duration_since(at) >= PIPELINE_RESEND);
        if due
            && let Some(id) = self.input
            && let Some(mut channel) = rtc.channel(id)
        {
            let _ = channel.write(true, &pipeline.encode());
            self.pipeline_sent_at = Some(now);
        }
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
    fn a_revision_2_state_is_taken_whole_and_only_if_newer() {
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
        // Fast-forward and rewind ride in the state, and lapse like the hotkeys did.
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
        let Heard::Stats(stats) = client.on_control(br#"{"type":"stats","fps":60}"#) else {
            panic!("stats")
        };
        assert_eq!((stats.fps, stats.decoder.as_deref()), (Some(60.0), Some("c2.vp9")));
        assert_eq!((stats.game_mode, stats.wifi_lock), (Some(true), None));
    }

    #[test]
    fn an_older_client_is_still_understood() {
        use sovemu_protocol::{AnalogPacket, Hotkeys, InputPacket};
        let mut client = Client::new(Duration::from_millis(500));
        let t = Instant::now();
        let input = InputPacket { seq: 1, client_time_ms: 5, ports: vec![1 << 8] };
        assert!(matches!(client.on_input(&input.encode(), t), Heard::Input));
        let pause = Hotkeys { pause: true, ..Hotkeys::default() };
        client.on_input(&pause.encode(), t);
        let stick = Analog { right: (5, 5), ..Analog::default() };
        client.on_input(&AnalogPacket { seq: 1, ports: vec![stick] }.encode(), t);
        let c = client.controls(t);
        assert_eq!((c.buttons.as_slice(), c.paused), (&[1u16 << 8][..], true));
        assert_eq!(c.analog[0].right, (5, 5));
        // Its pause was a hotkey: it lapses unless refreshed.
        assert!(!client.controls(t + HOTKEY_LAPSE).paused);
    }
}

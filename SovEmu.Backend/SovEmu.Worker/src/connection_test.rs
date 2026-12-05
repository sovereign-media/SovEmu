//! `sovemu-worker connection-test`: a player's connection test (#395). A WebRTC peer on one of
//! the game ports, with no game, that checks the client's link as a game's start does and says
//! what it found and what it means for a game.
//!
//! It is answered exactly as a game is: full ICE, a host candidate at the advertised address (and
//! the IPv6 one, where the host has it), the public address STUN finds or the router forwards,
//! the server's offer and answer in JSON lines ([`sovemu_ipc`]): one [`Request::Offer`] on stdin,
//! one [`Reply::Answer`] (or [`Reply::Error`]) on stdout. After it, stdin carries
//! [`Request::Relayed`] as it does to a session, so a relayed client's path reads as the relay.
//!
//! The client offers a receive-only video track and the `control` channel, as for a game. No
//! frame is sent: str0m pads the video toward the stream's ceiling and its estimate climbs to
//! what the link carries ([`Probe`], as `stream.rs` checks a game's link). The `control` channel
//! gets the check's `link` reports, then the server's verdict in a `test_result`. Whatever the
//! client sends on any other channel comes straight back, so it can time the round trip through
//! the path a game's input takes. An offer with no video (an older web client's) is still
//! answered and echoed: its check is `unavailable`.
//!
//! It exits when the client disconnects, when stdin closes (the server went away), or after
//! `--timeout` seconds, whichever is first.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use sovemu_ipc::{RelayTransport, Reply, Request};
use sovemu_protocol::{CONTROL_CHANNEL, ControlOut, Link, SdpKind, SessionDescription, TestResult};
use str0m::bwe::{Bitrate, BweKind};
use str0m::change::SdpOffer;
use str0m::channel::ChannelId;
use str0m::net::{Protocol, Receive};
use str0m::stats::PeerStats;
use str0m::{Event, IceConnectionState, Input, Output, Rtc, RtcConfig};

use crate::ConnectionTestArgs;
use crate::adapt::Limits;
use crate::link::{BestRtt, PathClass, Probe, Route, Stop};
use crate::stream::{Hosts, describe};
use crate::udp::Udp;

/// How often str0m reports the link's loss and round trip, and the client is told how the
/// check goes.
const REPORT: Duration = Duration::from_millis(200);

pub(crate) fn run(args: ConnectionTestArgs) -> Result<()> {
    str0m::crypto::from_feature_flags().install_process_default();
    let socket = UdpSocket::bind(args.udp).with_context(|| format!("binding {}", args.udp))?;
    let advertised = crate::stream::advertised_addr(args.advertise, socket.local_addr()?);
    let udp = Udp::new(socket, advertised).with_ipv6(args.advertise_ipv6, 0)?;
    // Asked before the offer is read, so the answer is usually back by then.
    let mut reflexive =
        crate::stun::Reflexive::new(&args.stun, udp.primary()).with_forwarded(args.public);
    reflexive.ask(udp.primary());

    let mut stdin = std::io::stdin().lock();
    let mut line = String::new();
    stdin.read_line(&mut line).context("reading the offer")?;
    let Ok(Request::Offer { id, offer, .. }) = serde_json::from_str::<Request>(&line) else {
        bail!("expected an offer on stdin, got {:?}", line.trim());
    };
    let limits = Limits::new(args.video_min_kbps, args.video_min_kbps, args.video_max_kbps);
    let public = reflexive.addresses(&udp);
    let (rtc, video) = match answer(&offer, Hosts::of(&udp), &public, limits) {
        Ok((rtc, answer)) => {
            // Known before str0m's events say so: the client may connect first.
            let video = answer
                .sdp
                .lines()
                .any(|l| l.starts_with("m=video ") && !l.starts_with("m=video 0 "));
            reply(&Reply::Answer { id, answer });
            (rtc, video)
        }
        Err(e) => {
            reply(&Reply::Error { id, message: format!("{e:#}") });
            return Err(e);
        }
    };
    drop(stdin);

    // The server's later requests: the relay naming a client's address. Stdin closing (the
    // server stopped, or gave up on the test) ends the test at once.
    let (requests, from_server) = mpsc::channel();
    std::thread::Builder::new().name("stdin".into()).spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if let Ok(request) = serde_json::from_str::<Request>(&line) {
                let _ = requests.send(Some(request));
            }
        }
        let _ = requests.send(None);
    })?;

    let budget = Duration::from_millis(args.budget_ms);
    let mut test = Test::new(rtc, video, limits, args.audio_kbps, budget);
    let until = Instant::now() + Duration::from_secs(args.timeout);
    let ended = test.run(&udp, until, &from_server)?;
    let link = test.result.as_ref();
    tracing::info!(
        advertised = %advertised,
        ipv6 = ?udp.advertised_v6(),
        path = link.map(|l| l.path.as_str()),
        estimate_kbps = link.map(|l| l.estimate_kbps),
        stopped_by = link.map(|l| l.stopped_by.as_str()),
        ended,
        "connection test ended"
    );
    Ok(())
}

/// A peer for `offer`, set up as a game session's (full ICE, its public address beside its
/// own, VP9 and the bandwidth estimator), and its SDP answer.
fn answer(
    offer: &SessionDescription,
    hosts: Hosts,
    public: &[SocketAddr],
    limits: Limits,
) -> Result<(Rtc, SessionDescription)> {
    let offer = SdpOffer::from_sdp_string(&offer.sdp).map_err(|e| anyhow!("bad offer: {e}"))?;
    let mut rtc = RtcConfig::new()
        .clear_codecs()
        // A video track to pad: VP9 with its retransmissions, as a game's.
        .enable_vp9(true)
        .enable_bwe(Some(Bitrate::kbps(u64::from(limits.min_kbps))))
        .set_stats_interval(Some(REPORT))
        .build(Instant::now());
    crate::stream::add_candidates(&mut rtc, hosts, public)?;
    let answer = rtc.sdp_api().accept_offer(offer)?;
    Ok((rtc, SessionDescription { kind: SdpKind::Answer, sdp: answer.to_sdp_string() }))
}

/// One test: the peer, how the client is connected, and the check of its link.
#[derive(Debug)]
struct Test {
    rtc: Rtc,
    limits: Limits,
    audio_kbps: u32,
    budget: Duration,
    control: Option<ChannelId>,
    /// The answer has a video track, so the link can be padded and measured.
    video: bool,
    connected: bool,
    /// Where the client's packets last came from, and the address they arrived at: its pair
    /// until str0m's statistics name the selected one.
    heard: Option<(SocketAddr, Option<IpAddr>)>,
    /// The addresses the relay forwards from, and how the client reaches it.
    relayed: HashMap<SocketAddr, RelayTransport>,
    pair: Option<(SocketAddr, Option<IpAddr>)>,
    route: Option<Route>,
    probe: Option<Probe>,
    rtt: BestRtt,
    reported_at: Option<Instant>,
    /// The finished check, and whether the client has been told of it.
    result: Option<Link>,
    told: bool,
}

impl Test {
    fn new(rtc: Rtc, video: bool, limits: Limits, audio_kbps: u32, budget: Duration) -> Self {
        Self {
            rtc,
            limits,
            audio_kbps,
            budget,
            control: None,
            video,
            connected: false,
            heard: None,
            relayed: HashMap::new(),
            pair: None,
            route: None,
            probe: None,
            rtt: BestRtt::default(),
            reported_at: None,
            result: None,
            told: false,
        }
    }

    /// Runs the test until the client leaves, the server goes, or `until`; says which.
    fn run(
        &mut self,
        socket: &Udp,
        until: Instant,
        from_server: &Receiver<Option<Request>>,
    ) -> Result<&'static str> {
        let mut buf = vec![0u8; 2048];
        loop {
            // Everything the peer wants to send or say, up to its next deadline.
            let deadline = loop {
                if !self.rtc.is_alive() {
                    return Ok("closed");
                }
                match self.rtc.poll_output()? {
                    Output::Timeout(t) => break t,
                    Output::Transmit(t) => {
                        if let Err(e) = socket.send_to(&t.contents, t.destination) {
                            tracing::debug!(destination = %t.destination, error = %e, "UDP send failed");
                        }
                    }
                    Output::Event(Event::IceConnectionStateChange(
                        IceConnectionState::Disconnected,
                    )) => return Ok("disconnected"),
                    Output::Event(event) => self.event(event, Instant::now()),
                }
            };
            loop {
                match from_server.try_recv() {
                    Ok(Some(Request::Relayed { from, transport, .. })) => {
                        self.relayed.insert(from, transport);
                        if let Some(pair) = self.pair {
                            self.locate(pair);
                        }
                    }
                    Ok(Some(_)) => {}
                    Ok(None) | Err(mpsc::TryRecvError::Disconnected) => return Ok("server gone"),
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            self.poll(Instant::now());
            if Instant::now() >= until {
                return Ok("timeout");
            }
            // Wake at least every 50 ms to notice the server, and to report.
            let wait = deadline
                .min(until)
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(50));
            if !wait.is_zero() {
                match socket.recv(&mut buf, wait) {
                    Ok(None) => {}
                    Ok(Some((n, source, local))) => {
                        if let Ok(contents) = buf[..n].try_into() {
                            let input = Input::Receive(
                                Instant::now(),
                                Receive {
                                    proto: Protocol::Udp,
                                    source,
                                    destination: local,
                                    contents,
                                },
                            );
                            if self.rtc.accepts(&input) {
                                self.heard = Some((source, Some(local.ip())));
                                self.rtc.handle_input(input)?;
                            }
                        }
                    }
                    Err(e) => tracing::debug!(error = %e, "UDP receive failed"),
                }
            }
            self.rtc.handle_input(Input::Timeout(Instant::now()))?;
        }
    }

    fn event(&mut self, event: Event, now: Instant) {
        match event {
            Event::Connected => {
                tracing::info!("client connected");
                self.connected = true;
                self.start(now);
            }
            Event::ChannelOpen(id, label) if label == CONTROL_CHANNEL => {
                self.control = Some(id);
                self.reported_at = None;
            }
            Event::ChannelData(data) if Some(data.id) == self.control => {}
            Event::ChannelData(data) => {
                if let Some(mut channel) = self.rtc.channel(data.id) {
                    let _ = channel.write(data.binary, &data.data);
                }
            }
            Event::PeerStats(stats) => self.peer_stats(&stats, now),
            Event::EgressBitrateEstimate(kind) => {
                let Some(probe) = &mut self.probe else { return };
                match kind {
                    BweKind::Twcc { estimate, can_probe: true } => {
                        tracing::debug!(kbps = estimate.as_u64() / 1000, "estimate");
                        probe.estimate(estimate.as_u64(), now)
                    }
                    // No transport-wide feedback: nothing to measure with.
                    _ => probe.unavailable(now),
                }
            }
            _ => {}
        }
    }

    /// The client has connected: check its link, as a game's start does, padding toward the
    /// stream's ceiling. With no video to pad, there is nothing to measure.
    fn start(&mut self, now: Instant) {
        self.pair = self.heard;
        self.route = self.pair.map(|pair| self.route_of(pair));
        // The estimate a game needs to start at the stream's ceiling: it starts at a share of
        // the estimate (`link::start_kbps`), so a link that reaches only the ceiling itself
        // would start a game below it.
        let ceiling = (f64::from(self.limits.max_kbps + self.audio_kbps)
            / crate::link::ESTIMATE_SHARE)
            .ceil() as u64;
        let mut probe = Probe::new(self.budget, ceiling, now);
        if !self.video {
            probe.unavailable(now);
        } else if self.route.is_some_and(|r| r.path == PathClass::Lan) {
            // As a game's start on the same network: the estimate starts near the target, which
            // the link still has to be seen to carry. From elsewhere it climbs from the floor,
            // about 5% every 150 ms, which is why the check may take 10 s.
            self.rtc.bwe().reset(Bitrate::kbps(ceiling * 9 / 10));
        }
        // Padding is sustained a quarter over the ceiling, not only probed toward it as a game's
        // start does: nobody is waiting to play, a link only shows what it carries when it is
        // loaded, and str0m's estimate settles just under what is sent, so a link that carries
        // the ceiling reaches it. Loss or a rising round trip still ends the check.
        let pad = Bitrate::kbps(ceiling * 5 / 4);
        self.rtc.bwe().set_bitrate(pad, pad);
        tracing::info!(
            path = self.route.map(|r| r.path.name()),
            client_end = self.route.map(|r| r.client_end.name()),
            server_end = self.route.map(|r| r.server_end.name()),
            video = self.video,
            budget_ms = self.budget.as_millis() as u64,
            ceiling_kbps = ceiling,
            "checking the client's connection"
        );
        self.probe = Some(probe);
    }

    fn route_of(&self, (remote, local): (SocketAddr, Option<IpAddr>)) -> Route {
        Route::of(remote, local, self.relayed.get(&remote).copied())
    }

    /// The selected pair is `pair`: the route follows it, and the client hears of a move with
    /// its next report.
    fn locate(&mut self, pair: (SocketAddr, Option<IpAddr>)) {
        self.pair = Some(pair);
        let route = self.route_of(pair);
        let Some(was) = self.route.replace(route) else { return };
        if was != route {
            tracing::info!(
                from = was.path.name(),
                to = route.path.name(),
                client_end = route.client_end.name(),
                server_end = route.server_end.name(),
                "the connection moved"
            );
            if let Some(result) = &mut self.result {
                describe(result, Some(route));
                self.told = false;
            }
            self.reported_at = None;
        }
    }

    /// The worker's view of the link: the selected pair, and while the link is checked, what
    /// the client's receiver reports say was lost and the round trip they give.
    fn peer_stats(&mut self, stats: &PeerStats, now: Instant) {
        if let Some(pair) = &stats.selected_candidate_pair
            && self.connected
        {
            self.locate((pair.remote.addr, Some(pair.local.addr.ip())));
        }
        let Some(probe) = &mut self.probe else { return };
        let rose = self.rtt.see(stats.rtt.map(|d| d.as_secs_f64() * 1000.0));
        if rose || crate::link::lossy(stats.egress_loss_fraction) {
            probe.trouble(now);
        }
    }

    /// Reports the check to the client a few times a second, and once it is done, its result
    /// and the verdict (again whenever the path moves).
    fn poll(&mut self, now: Instant) {
        if let Some(probe) = &mut self.probe {
            let done = probe.done(now);
            let mut link = Link {
                state: Link::PROBING.into(),
                elapsed_ms: probe.elapsed(now).as_millis() as u32,
                budget_ms: probe.budget().as_millis() as u32,
                estimate_kbps: probe.estimate_kbps().unwrap_or(0) as u32,
                ..Link::default()
            };
            describe(&mut link, self.route);
            match done {
                None => {
                    if self.reported_at.is_none_or(|at| now.duration_since(at) >= REPORT)
                        && self.send(&ControlOut::Link(link))
                    {
                        self.reported_at = Some(now);
                    }
                    return;
                }
                Some(why) => self.finish(why, link),
            }
        }
        if !self.told
            && let Some(link) = self.result.clone()
        {
            let verdict = verdict(&link, self.limits, self.audio_kbps);
            self.told =
                self.send(&ControlOut::Link(link)) && self.send(&ControlOut::TestResult(verdict));
        }
    }

    /// The check is done: padding stops, and what it found is the test's result.
    fn finish(&mut self, why: Stop, mut link: Link) {
        let Some(probe) = self.probe.take() else { return };
        self.rtc.bwe().set_bitrate(Bitrate::kbps(0), Bitrate::kbps(0));
        let measured = probe.estimate_kbps().filter(|_| why != Stop::Unavailable);
        link.state = Link::DONE.into();
        link.estimate_kbps = measured.unwrap_or(0) as u32;
        link.start_kbps = measured.map_or(0, |kbps| {
            let path = self.route.map_or(PathClass::Direct, |r| r.path);
            crate::link::start_kbps(kbps, self.audio_kbps, self.limits, path)
        });
        link.rtt_ms = self.rtt.best();
        link.stopped_by = why.name().into();
        tracing::info!(
            path = %link.path,
            stopped_by = %link.stopped_by,
            elapsed_ms = link.elapsed_ms,
            estimate_kbps = link.estimate_kbps,
            start_kbps = link.start_kbps,
            "connection checked"
        );
        self.result = Some(link);
        self.told = false;
    }

    /// Writes `message` on the control channel; whether it is open.
    fn send(&mut self, message: &ControlOut) -> bool {
        let Some(mut channel) = self.control.and_then(|id| self.rtc.channel(id)) else {
            return false;
        };
        let _ = channel.write(false, message.encode().as_bytes());
        true
    }
}

/// What the check found means for a game, in the words a player is shown: how fast it is
/// against the stream's floor and ceiling, and what the path adds.
fn verdict(link: &Link, limits: Limits, audio_kbps: u32) -> TestResult {
    let result = |level: &str, line: String| TestResult { level: level.into(), line };
    if link.estimate_kbps == 0 {
        return result(
            TestResult::LIMITED,
            "This client reaches the game streams, but the server couldn't measure the \
             connection's speed."
                .into(),
        );
    }
    let need = limits.min_kbps + audio_kbps;
    let (mut level, mut line) = if link.start_kbps <= limits.min_kbps
        && u64::from(link.estimate_kbps) * 85 / 100 < u64::from(need)
    {
        (
            TestResult::SLOW,
            format!(
                "Too slow for a smooth game: the connection carried {}, and a game needs at \
                 least {}.",
                rate(link.estimate_kbps),
                rate(need)
            ),
        )
    } else if link.start_kbps >= limits.max_kbps {
        (
            TestResult::GOOD,
            format!(
                "Fast enough for the best picture this server sends, {}.",
                rate(limits.max_kbps)
            ),
        )
    } else {
        (
            TestResult::LIMITED,
            format!(
                "Games play here at a lower picture quality: they would start at {}, of the {} \
                 this server sends at most.",
                rate(link.start_kbps),
                rate(limits.max_kbps)
            ),
        )
    };
    match link.path.as_str() {
        "relay-tcp" => {
            line.push_str(
                " The stream goes through the server's relay over TCP, which adds lag when the \
                 network is busy.",
            );
            if level == TestResult::GOOD {
                level = TestResult::LIMITED;
            }
        }
        "relay-udp" => line.push_str(" The stream goes through the server's relay."),
        _ => {}
    }
    result(level, line)
}

/// `12.5 Mbit/s`, or `850 kbit/s` under a megabit, as the clients write a rate.
fn rate(kbps: u32) -> String {
    if kbps >= 1000 {
        format!("{:.1} Mbit/s", f64::from(kbps) / 1000.0)
    } else {
        format!("{kbps} kbit/s")
    }
}

/// Writes one reply as a JSON line on stdout.
fn reply(reply: &Reply) {
    let line = serde_json::to_string(reply).expect("replies serialise");
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits { min_kbps: 300, start_kbps: 300, max_kbps: 12_500 };

    fn done(path: &str, estimate_kbps: u32) -> Link {
        let path_class = match path {
            "relay-tcp" => PathClass::RelayTcp,
            "relay-udp" => PathClass::RelayUdp,
            "lan" => PathClass::Lan,
            _ => PathClass::Direct,
        };
        Link {
            state: Link::DONE.into(),
            path: path.into(),
            estimate_kbps,
            start_kbps: if estimate_kbps == 0 {
                0
            } else {
                crate::link::start_kbps(u64::from(estimate_kbps), 128, LIMITS, path_class)
            },
            ..Link::default()
        }
    }

    #[test]
    fn a_link_that_reaches_the_ceiling_plays_at_the_best_picture() {
        let v = verdict(&done("direct", 20_000), LIMITS, 128);
        assert_eq!(v.level, TestResult::GOOD);
        assert_eq!(v.line, "Fast enough for the best picture this server sends, 12.5 Mbit/s.");
    }

    #[test]
    fn a_slower_link_says_what_a_game_would_start_at() {
        let v = verdict(&done("direct", 8000), LIMITS, 128);
        assert_eq!(v.level, TestResult::LIMITED);
        assert!(v.line.contains("start at 6.7 Mbit/s, of the 12.5 Mbit/s"), "{}", v.line);
    }

    #[test]
    fn a_link_under_the_floor_is_too_slow() {
        let v = verdict(&done("direct", 400), LIMITS, 128);
        assert_eq!(v.level, TestResult::SLOW);
        assert!(v.line.contains("carried 400 kbit/s, and a game needs at least 428 kbit/s"));
    }

    #[test]
    fn tcp_to_the_relay_is_never_good_and_says_why() {
        let v = verdict(&done("relay-tcp", 40_000), LIMITS, 128);
        assert_eq!(v.level, TestResult::LIMITED, "TCP's retransmissions add lag");
        assert!(v.line.ends_with("over TCP, which adds lag when the network is busy."));
        let udp = verdict(&done("relay-udp", 40_000), LIMITS, 128);
        assert_eq!(udp.level, TestResult::GOOD);
        assert!(udp.line.ends_with("goes through the server's relay."));
    }

    #[test]
    fn an_unmeasured_link_still_reaches_the_streams() {
        let v = verdict(&done("lan", 0), LIMITS, 128);
        assert_eq!(v.level, TestResult::LIMITED);
        assert!(v.line.starts_with("This client reaches the game streams"));
    }

    #[test]
    fn rates_read_as_the_clients_write_them() {
        assert_eq!(rate(12_500), "12.5 Mbit/s");
        assert_eq!(rate(850), "850 kbit/s");
    }
}

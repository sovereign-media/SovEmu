//! The check of a player's connection before the stream starts (#243): where the link goes
//! ([`Route`]), how long to measure it, when the measurement is done ([`Probe`]), and the
//! rate the stream then starts at ([`start_kbps`]).
//!
//! While a new client is checked the game does not run and no video is sent: str0m pads the
//! link toward the stream's ceiling (`bwe().set_bitrate`) and its estimate climbs to what the
//! link carries. The stream then starts at a rate the link was seen to carry, instead of at the
//! configured one and adapting from there: on a slow link that is several cuts (each a stall)
//! saved, and on a fast one ten seconds of a softer picture.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use sovemu_ipc::RelayTransport;

use crate::adapt::Limits;

/// The share of the estimate the stream may use, as `adapt.rs` takes it.
pub(crate) const ESTIMATE_SHARE: f64 = 0.85;

/// Over TCP to the relay, retransmissions hide loss until the queue is long: the start keeps
/// well under the estimate.
const RELAY_TCP_SHARE: f64 = 0.6;

/// The estimate has not moved by more than [`MOVE`] either way for this long: it has found the
/// link.
const STEADY: Duration = Duration::from_millis(500);
const MOVE: f64 = 0.05;

/// Where a client's link goes, from its selected candidate pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathClass {
    /// The same network, or the server's own machine.
    Lan,
    /// From elsewhere, straight to the server (its public address, or a global IPv6 one).
    Direct,
    /// Through the built-in relay, which the client reaches over UDP or TCP.
    RelayUdp,
    RelayTcp,
}

impl PathClass {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Lan => "lan",
            Self::Direct => "direct",
            Self::RelayUdp => "relay-udp",
            Self::RelayTcp => "relay-tcp",
        }
    }

    /// Over TCP to the relay.
    fn over_tcp(self) -> bool {
        self == Self::RelayTcp
    }
}

/// One end of the selected pair: whose address it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    /// The machine's own address.
    Host,
    /// The client's router's address, as a STUN server finds it.
    Nat,
    /// The server's router's public address, forwarded to the server.
    Public,
    /// The built-in relay.
    Relay,
}

impl End {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Nat => "nat",
            Self::Public => "public",
            Self::Relay => "relay",
        }
    }
}

/// How a client is connected, as the worker sees its selected pair: the path, and whose
/// address each end is. The worker alone says it (the client's view of the server's end is
/// only WebRTC's guess at a candidate type), and says it again when the pair moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Route {
    pub(crate) path: PathClass,
    pub(crate) client_end: End,
    pub(crate) server_end: End,
}

impl Route {
    /// The route to a client at `remote`, its packets sent to the session's `local` address.
    ///
    /// The relay says which addresses it forwards from, and how the client reaches it
    /// (`relayed`): from wherever it reaches the sessions, loopback or the one address workers
    /// listen on. Any other loopback address is the server's own machine; a private address
    /// is the server's own network, and so is a global IPv6 address in the same /64 as the
    /// session's own (one home network's prefix). Anything else is direct: over IPv4 from the
    /// client's router to the server's (its public address, forwarded to it, unless the session
    /// has a public address of its own), over IPv6 from one machine to the other.
    pub(crate) fn of(
        remote: SocketAddr,
        local: Option<IpAddr>,
        relayed: Option<RelayTransport>,
    ) -> Self {
        let route = |path, client_end, server_end| Self { path, client_end, server_end };
        if let Some(transport) = relayed {
            let path = match transport {
                RelayTransport::Udp => PathClass::RelayUdp,
                RelayTransport::Tcp => PathClass::RelayTcp,
            };
            return route(path, End::Relay, End::Relay);
        }
        let lan = match remote.ip() {
            ip if ip.is_loopback() => true,
            // Not 100.64.0.0/10: that is a carrier's NAT or a VPN, not the server's network.
            IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
            IpAddr::V6(v6) => {
                v6.is_unique_local()
                    || v6.is_unicast_link_local()
                    || matches!(local, Some(IpAddr::V6(ours)) if same_64(v6, ours))
            }
        };
        if lan {
            return route(PathClass::Lan, End::Host, End::Host);
        }
        match remote.ip() {
            IpAddr::V4(_) => {
                let forwarded = match local {
                    Some(IpAddr::V4(ours)) => {
                        ours.is_private() || ours.is_link_local() || ours.is_loopback()
                    }
                    _ => true,
                };
                let server_end = if forwarded { End::Public } else { End::Host };
                route(PathClass::Direct, End::Nat, server_end)
            }
            IpAddr::V6(_) => route(PathClass::Direct, End::Host, End::Host),
        }
    }
}

/// Two IPv6 addresses on the same network: the first 64 bits, the prefix a router hands out.
fn same_64(a: std::net::Ipv6Addr, b: std::net::Ipv6Addr) -> bool {
    a.segments()[..4] == b.segments()[..4]
}

/// Why a check ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stop {
    /// The estimate reached the most the stream may use.
    Ceiling,
    /// It stopped rising.
    Steady,
    /// The client lost packets, or its round trip rose: the link is full.
    Trouble,
    /// Out of time.
    Budget,
    /// The link cannot be probed (no transport-wide feedback).
    Unavailable,
}

impl Stop {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Ceiling => "ceiling",
            Self::Steady => "steady",
            Self::Trouble => "trouble",
            Self::Budget => "budget",
            Self::Unavailable => "unavailable",
        }
    }
}

/// More of what was sent lost than this, while a link is checked, means it is full.
const FULL_LOSS: f32 = 0.02;

/// Whether a loss fraction seen while a link is checked (str0m's, from the client's receiver
/// reports) says the link is full.
pub(crate) fn lossy(fraction: Option<f32>) -> bool {
    fraction.is_some_and(|f| f > FULL_LOSS)
}

/// The round trips seen while a link is checked, the client's and the worker's alike: the best
/// is kept, and one well up on it is what a full link's queue makes.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct BestRtt(Option<f64>);

impl BestRtt {
    /// Takes a round trip in milliseconds; true when it is well up on the best before it.
    pub(crate) fn see(&mut self, rtt: Option<f64>) -> bool {
        let Some(rtt) = rtt.filter(|r| r.is_finite() && *r > 0.0) else { return false };
        let best = self.0.map_or(rtt, |best| best.min(rtt));
        self.0 = Some(best);
        rtt > best * 1.5 + 20.0
    }

    pub(crate) fn best(self) -> Option<f64> {
        self.0
    }
}

/// One check of a client's link: estimates go in, and it says when it is done.
#[derive(Debug, Clone)]
pub(crate) struct Probe {
    started: Instant,
    budget: Duration,
    /// The most the stream may use, video and audio, kbit/s.
    ceiling_kbps: u64,
    /// The latest estimate, kbit/s, and when it last moved by more than [`MOVE`]: a probe
    /// that overshoots, or one started high on the same network, falls back to the link.
    estimate_kbps: Option<u64>,
    moved_at: Option<Instant>,
    stopped: Option<(Stop, Instant)>,
}

impl Probe {
    pub(crate) fn new(budget: Duration, ceiling_kbps: u64, now: Instant) -> Self {
        Self {
            started: now,
            budget,
            ceiling_kbps,
            estimate_kbps: None,
            moved_at: None,
            stopped: None,
        }
    }

    /// A check is wanted at all: a budget of 0 turns it off.
    pub(crate) fn wanted(budget: Duration) -> bool {
        !budget.is_zero()
    }

    /// A shorter budget, once the path is known to be the same network.
    pub(crate) fn shorten(&mut self, budget: Duration) {
        self.budget = self.budget.min(budget);
    }

    /// A send-bandwidth estimate, bit/s.
    pub(crate) fn estimate(&mut self, bps: u64, now: Instant) {
        let kbps = bps / 1000;
        let moved = self
            .estimate_kbps
            .is_none_or(|last| (kbps as f64 - last as f64).abs() > last as f64 * MOVE);
        if moved {
            self.moved_at = Some(now);
        }
        self.estimate_kbps = Some(kbps);
        if kbps >= self.ceiling_kbps {
            self.stop(Stop::Ceiling, now);
        }
    }

    /// The client is losing packets or its round trip rose: the link is full.
    pub(crate) fn trouble(&mut self, now: Instant) {
        self.stop(Stop::Trouble, now);
    }

    /// str0m cannot probe this link.
    pub(crate) fn unavailable(&mut self, now: Instant) {
        self.stop(Stop::Unavailable, now);
    }

    fn stop(&mut self, why: Stop, now: Instant) {
        self.stopped.get_or_insert((why, now));
    }

    /// Whether the check is over, and why: on a stop already seen, out of time, or once the
    /// estimate has held for [`STEADY`]. A steady estimate counts only from half the budget
    /// on: the first estimate is the estimator's own starting guess, which the probe takes a
    /// moment to move.
    pub(crate) fn done(&mut self, now: Instant) -> Option<Stop> {
        if let Some((why, _)) = self.stopped {
            return Some(why);
        }
        let elapsed = now.duration_since(self.started);
        if elapsed >= self.budget {
            self.stop(Stop::Budget, now);
        } else if elapsed >= self.budget / 2
            && self.moved_at.is_some_and(|at| now.duration_since(at) >= STEADY)
        {
            self.stop(Stop::Steady, now);
        }
        self.stopped.map(|(why, _)| why)
    }

    pub(crate) fn elapsed(&self, now: Instant) -> Duration {
        let end = self.stopped.map_or(now, |(_, at)| at);
        end.duration_since(self.started)
    }

    pub(crate) fn budget(&self) -> Duration {
        self.budget
    }

    /// The latest estimate, kbit/s.
    pub(crate) fn estimate_kbps(&self) -> Option<u64> {
        self.estimate_kbps
    }
}

/// The video rate a stream starts at from a measured estimate, kbit/s: what `adapt.rs` would
/// leave for video from it (85%, less the audio), within the stream's floor and ceiling. Over
/// TCP to the relay it starts lower still: retransmissions there hide loss until the delay is
/// already long.
pub(crate) fn start_kbps(
    estimate_kbps: u64,
    audio_kbps: u32,
    limits: Limits,
    path: PathClass,
) -> u32 {
    let share = if path.over_tcp() { ESTIMATE_SHARE * RELAY_TCP_SHARE } else { ESTIMATE_SHARE };
    let usable = (estimate_kbps as f64 * share) as i64 - i64::from(audio_kbps);
    (usable.max(0) as u32).clamp(limits.min_kbps, limits.max_kbps)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits { min_kbps: 300, start_kbps: 5000, max_kbps: 12_000 };

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn a_round_trip_well_up_on_the_best_or_loss_means_a_full_link() {
        let mut rtt = BestRtt::default();
        assert!(!rtt.see(None) && !rtt.see(Some(f64::NAN)) && !rtt.see(Some(0.0)));
        assert!(!rtt.see(Some(30.0)), "the first is the best so far");
        assert!(!rtt.see(Some(10.0)));
        assert_eq!(rtt.best(), Some(10.0));
        assert!(!rtt.see(Some(35.0)), "within half again and 20 ms");
        assert!(rtt.see(Some(36.0)));
        assert_eq!(rtt.best(), Some(10.0), "a rise is not the best");
        assert!(!lossy(None) && !lossy(Some(0.0)) && !lossy(Some(0.02)));
        assert!(lossy(Some(0.05)));
    }

    fn route(remote: &str, local: Option<&str>, relayed: Option<RelayTransport>) -> Route {
        let remote = SocketAddr::new(remote.parse().unwrap(), 41000);
        Route::of(remote, local.map(|l| l.parse().unwrap()), relayed)
    }

    fn ends(path: PathClass, client_end: End, server_end: End) -> Route {
        Route { path, client_end, server_end }
    }

    #[test]
    fn routes_a_client_by_where_its_packets_come_from() {
        let lan = ends(PathClass::Lan, End::Host, End::Host);
        let home = Some("192.168.2.10");
        // The same network, and the server's own machine.
        assert_eq!(route("192.168.2.79", home, None), lan);
        assert_eq!(route("10.0.2.16", home, None), lan);
        assert_eq!(route("fd12::5", None, None), lan);
        assert_eq!(route("fe80::1c2b:3aff:fe4d:5e6f", None, None), lan);
        assert_eq!(route("127.0.0.1", Some("127.0.0.1"), None), lan);
        assert_eq!(route("::1", None, None), lan);
        // From a router elsewhere to the session's private address: the server's router
        // forwarded its public address (#391's phone on mobile data, and SovEmu.Android#194).
        let through_routers = ends(PathClass::Direct, End::Nat, End::Public);
        assert_eq!(route("99.69.84.25", home, None), through_routers);
        assert_eq!(route("100.72.1.9", home, None), through_routers, "a carrier's NAT");
        // A session with a public address of its own is reached at it.
        assert_eq!(
            route("99.69.84.25", Some("203.0.113.9"), None),
            ends(PathClass::Direct, End::Nat, End::Host)
        );
        // Over IPv6 one machine reaches the other's own address; at home, from the same /64.
        let ours = Some("2a02:8071:5e1:1:2c3:4dff:fe5e:6f70");
        assert_eq!(route("2a02:8071:5e1:1::7", ours, None), lan);
        let v6 = ends(PathClass::Direct, End::Host, End::Host);
        assert_eq!(route("2a02:8071:5e1:2::7", ours, None), v6, "another /64");
        assert_eq!(route("2600::7", ours, None), v6);
    }

    #[test]
    fn only_the_relay_says_a_client_is_relayed() {
        let udp = ends(PathClass::RelayUdp, End::Relay, End::Relay);
        let tcp = ends(PathClass::RelayTcp, End::Relay, End::Relay);
        // Over loopback, when workers listen on every address...
        assert_eq!(route("127.0.0.1", Some("127.0.0.1"), Some(RelayTransport::Udp)), udp);
        assert_eq!(route("127.0.0.1", Some("127.0.0.1"), Some(RelayTransport::Tcp)), tcp);
        // ...and from the one address they listen on, private as it is.
        let home = Some("192.168.2.10");
        assert_eq!(route("192.168.2.10", home, Some(RelayTransport::Tcp)), tcp);
    }

    #[test]
    fn stops_at_the_ceiling_at_once() {
        let t = Instant::now();
        let mut probe = Probe::new(ms(2000), 12_128, t);
        probe.estimate(5_000_000, t + ms(50));
        assert_eq!(probe.done(t + ms(60)), None);
        probe.estimate(12_500_000, t + ms(300));
        assert_eq!(probe.done(t + ms(310)), Some(Stop::Ceiling));
        assert_eq!(probe.elapsed(t + ms(900)), ms(300), "timed to the stop, not to now");
    }

    #[test]
    fn stops_when_the_estimate_settles_but_not_on_the_estimators_first_guess() {
        let t = Instant::now();
        let mut probe = Probe::new(ms(2000), 12_128, t);
        // The starting guess, unmoved for 600 ms: too early to call it the link.
        probe.estimate(6_000_000, t);
        assert_eq!(probe.done(t + ms(600)), None, "steady only from half the budget");
        // It climbs, then holds.
        probe.estimate(8_000_000, t + ms(700));
        probe.estimate(8_100_000, t + ms(900));
        assert_eq!(probe.done(t + ms(1100)), None);
        assert_eq!(probe.done(t + ms(1250)), Some(Stop::Steady));
        assert_eq!(probe.estimate_kbps(), Some(8100));
    }

    #[test]
    fn keeps_the_latest_estimate_and_stops_on_trouble_or_time() {
        // Started high (the same network), the estimate falls to what the link carries: the
        // fall is the answer, not the guess it fell from.
        let t = Instant::now();
        let mut probe = Probe::new(ms(2000), 12_128, t);
        probe.estimate(10_900_000, t);
        probe.estimate(1_600_000, t + ms(400));
        assert_eq!(probe.estimate_kbps(), Some(1600));
        assert_eq!(probe.done(t + ms(1000)), Some(Stop::Steady), "held since 400 ms");
        let mut probe = Probe::new(ms(2000), 12_128, t);
        probe.estimate(9_000_000, t + ms(100));
        probe.trouble(t + ms(250));
        assert_eq!(probe.done(t + ms(260)), Some(Stop::Trouble));

        let mut idle = Probe::new(ms(2000), 12_128, t);
        assert_eq!(idle.done(t + ms(2000)), Some(Stop::Budget));
    }

    #[test]
    fn a_shorter_budget_for_the_same_network() {
        let t = Instant::now();
        let mut probe = Probe::new(ms(2000), 12_128, t);
        probe.shorten(ms(750));
        assert_eq!(probe.done(t + ms(750)), Some(Stop::Budget));
        assert!(!Probe::wanted(Duration::ZERO), "0 turns the check off");
    }

    #[test]
    fn starts_at_what_the_adaptation_would_leave_for_video() {
        // 1500 kbit/s measured with 128 for audio: 1147 for video, under the 1275 a limited
        // link of 1500 can take (#243's test).
        assert_eq!(start_kbps(1500, 128, LIMITS, PathClass::Direct), 1147);
        assert_eq!(start_kbps(40_000, 128, LIMITS, PathClass::Lan), 12_000, "the ceiling");
        assert_eq!(start_kbps(200, 128, LIMITS, PathClass::Direct), 300, "the floor");
        // Over TCP to the relay, well under the estimate.
        assert_eq!(start_kbps(10_000, 128, LIMITS, PathClass::RelayTcp), 4972);
    }
}

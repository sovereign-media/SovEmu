//! The relay's sockets, driving `turn-server-proto`'s two servers (one for clients over UDP, one
//! over TCP) from a single task.
//!
//! Every socket has a reader task that only forwards what it reads to that task, as an [`Event`],
//! so the servers' state has one owner and needs no lock. Writes happen on the task itself,
//! except to TCP clients, which each have a writer task with a short queue (a slow client loses
//! packets rather than holding up everyone else's).

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use turn_server_proto::api::{
    SocketAllocateError, TcpConnectError, TurnServerApi, TurnServerPollRet,
};
use turn_server_proto::server::TurnServer;
use turn_server_proto::stun::Instant;
use turn_server_proto::stun::agent::Transmit;
use turn_server_proto::types::stun::attribute::Username;
use turn_server_proto::types::stun::message::{LongTermKeyCredentials, Message};
use turn_server_proto::types::tcp::{IncomingTcp, StoredTcp, TurnTcpBuffer};
use turn_server_proto::types::{AddressFamily, TransportType};

use crate::{Config, Error, Peers, REALM, credentials};

/// The most a datagram can be. TURN messages carrying WebRTC media are well under 1500 bytes.
const DATAGRAM: usize = 65_536;
/// Packets waiting for a TCP client's writer before newer ones are dropped.
const TCP_QUEUE: usize = 256;
/// Packets waiting for the relay's task before readers wait (and the OS drops UDP).
const EVENTS: usize = 1024;
/// [`Forward`]s kept for a listener that has fallen behind: one or two per relayed player.
const FORWARDS: usize = 64;
/// Allocations one player may hold at once: one or two per client they play on, and room for a
/// client reconnecting before its old ones expire. Without it, one player's credentials could
/// take every allocation the relay allows.
const PER_PLAYER: usize = 6;
/// Tries at a relay socket outside the session ports before giving up on the allocation.
const BIND_TRIES: usize = 16;
/// How long a new TCP client has to send something. A TURN client asks for its allocation as soon
/// as it connects.
const TCP_FIRST_MESSAGE: Duration = Duration::from_secs(10);
/// How long a TCP client may then go without sending anything. A client that is playing never
/// does: besides the game's input, WebRTC checks the path every few seconds (RFC 7675) and
/// gives it up after 30 s without an answer.
const TCP_IDLE: Duration = Duration::from_secs(60);
/// TCP clients from one address at once: a few players behind one router, each with a
/// connection or two. Without it, one address could take every connection the relay allows.
const TCP_PER_ADDRESS: usize = 8;

/// How a client reaches the relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transport {
    Udp,
    Tcp,
}

impl From<TransportType> for Transport {
    fn from(t: TransportType) -> Self {
        match t {
            TransportType::Udp => Self::Udp,
            TransportType::Tcp => Self::Tcp,
        }
    }
}

/// The relay has begun forwarding a client's packets to a game session: sent once for each
/// allocation and session ([`Relay::forwards`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Forward {
    /// The session's port.
    pub session_port: u16,
    /// Where the session sees the packets come from: the allocation's socket.
    pub from: SocketAddr,
    /// How the client reaches the relay.
    pub transport: Transport,
}

/// What the relay is doing, for the server's metrics.
#[derive(Debug, Default)]
pub struct Stats {
    allocations: AtomicUsize,
    bytes: AtomicU64,
}

impl Stats {
    /// Relayed allocations open now (a relayed player holds one or two).
    pub fn allocations(&self) -> usize {
        self.allocations.load(Ordering::Relaxed)
    }

    /// Bytes relayed between clients and game sessions, both ways, since the relay started.
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
}

/// The running relay. Dropping it stops it, and closes every allocation.
#[derive(Debug)]
pub struct Relay {
    udp: SocketAddr,
    tcp: SocketAddr,
    stats: Arc<Stats>,
    forwards: broadcast::Sender<Forward>,
    cancel: CancellationToken,
    _task: AbortOnDropHandle<()>,
}

impl Relay {
    /// Opens the relay's port over UDP and TCP and starts relaying.
    pub async fn start(config: Config) -> Result<Self, Error> {
        let udp = UdpSocket::bind(config.listen).await.map_err(|source| Error::Bind {
            addr: config.listen,
            transport: "udp",
            source,
        })?;
        let udp_addr = udp.local_addr().map_err(|source| Error::Bind {
            addr: config.listen,
            transport: "udp",
            source,
        })?;
        // The same port over TCP (when the configured one was 0, the one UDP was given).
        let tcp_at = SocketAddr::new(config.listen.ip(), udp_addr.port());
        let tcp = TcpListener::bind(tcp_at).await.map_err(|source| Error::Bind {
            addr: tcp_at,
            transport: "tcp",
            source,
        })?;
        let tcp_addr = tcp.local_addr().map_err(|source| Error::Bind {
            addr: tcp_at,
            transport: "tcp",
            source,
        })?;

        let stats = Arc::new(Stats::default());
        let cancel = CancellationToken::new();
        let (events, rx) = mpsc::channel(EVENTS);
        let (forwards, _) = broadcast::channel(FORWARDS);
        let udp = Arc::new(udp);
        tokio::spawn(read_udp(udp.clone(), None, events.clone(), cancel.clone()));
        tokio::spawn(accept_tcp(tcp, config.max_allocations * 2, events.clone(), cancel.clone()));
        let state = State {
            udp_server: TurnServer::new(TransportType::Udp, udp_addr, REALM.to_owned()),
            tcp_server: TurnServer::new(TransportType::Tcp, tcp_addr, REALM.to_owned()),
            udp_addr,
            tcp_addr,
            udp,
            peers: config.peers,
            secret: config.secret,
            max_allocations: config.max_allocations,
            known: HashSet::new(),
            players: HashMap::new(),
            tcp_clients: HashMap::new(),
            allocations: HashMap::new(),
            forwarding: HashSet::new(),
            forwards: forwards.clone(),
            events,
            stats: stats.clone(),
            cancel: cancel.clone(),
            base: std::time::Instant::now(),
        };
        let task = AbortOnDropHandle::new(tokio::spawn(state.run(rx)));
        tracing::info!(udp = %udp_addr, tcp = %tcp_addr, "relay listening");
        Ok(Self { udp: udp_addr, tcp: tcp_addr, stats, forwards, cancel, _task: task })
    }

    /// The address it listens on over UDP.
    pub fn udp_addr(&self) -> SocketAddr {
        self.udp
    }

    /// The address it listens on over TCP.
    pub fn tcp_addr(&self) -> SocketAddr {
        self.tcp
    }

    pub fn stats(&self) -> Arc<Stats> {
        self.stats.clone()
    }

    /// What the relay begins forwarding from here on, each allocation's first send to each
    /// session: for the sessions, which cannot tell a relayed client for themselves.
    pub fn forwards(&self) -> broadcast::Receiver<Forward> {
        self.forwards.subscribe()
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Debug)]
enum Event {
    /// A datagram on the relay's own port, from a client.
    Udp { from: SocketAddr, data: Vec<u8> },
    /// A client connected over TCP.
    TcpOpen { from: SocketAddr, writer: mpsc::Sender<Vec<u8>>, cancel: CancellationToken },
    /// Bytes from a TCP client.
    Tcp { from: SocketAddr, data: Vec<u8> },
    /// A TCP client went away.
    TcpClosed { from: SocketAddr },
    /// A datagram from a game session to an allocation, `from` named as the client knows it.
    Peer { relayed: SocketAddr, from: SocketAddr, data: Vec<u8> },
}

#[derive(Debug)]
struct TcpClient {
    writer: mpsc::Sender<Vec<u8>>,
    cancel: CancellationToken,
    /// A copy of the server's framing, only to read the usernames in what the client sends.
    framing: TurnTcpBuffer,
}

#[derive(Debug)]
struct Allocation {
    /// The client it belongs to (whether over TCP, and its address), and the player (the user part of
    /// its credentials).
    client: (bool, SocketAddr),
    player: String,
    socket: Arc<UdpSocket>,
    /// The socket's own address: where the sessions see its packets come from.
    local: SocketAddr,
    /// The server (client transport) the allocation belongs to.
    transport: TransportType,
    cancel: CancellationToken,
}

#[derive(Debug)]
struct State {
    udp_server: TurnServer,
    tcp_server: TurnServer,
    udp_addr: SocketAddr,
    tcp_addr: SocketAddr,
    udp: Arc<UdpSocket>,
    peers: Peers,
    secret: Vec<u8>,
    max_allocations: usize,
    /// Usernames already given to the servers (by whether it is the TCP one): their passwords
    /// are added the first time a client uses them.
    known: HashSet<(bool, String)>,
    /// The player each client (whether over TCP, and its address) last signed a message as.
    players: HashMap<(bool, SocketAddr), String>,
    tcp_clients: HashMap<SocketAddr, TcpClient>,
    /// By relayed address, as clients are told it (the advertised address and the socket's port).
    allocations: HashMap<SocketAddr, Allocation>,
    /// Each allocation (by relayed address) and session port it has sent to, and who is told.
    forwarding: HashSet<(SocketAddr, u16)>,
    forwards: broadcast::Sender<Forward>,
    events: mpsc::Sender<Event>,
    stats: Arc<Stats>,
    cancel: CancellationToken,
    base: std::time::Instant,
}

impl State {
    fn now(&self) -> Instant {
        Instant::from_std(self.base)
    }

    async fn run(mut self, mut rx: mpsc::Receiver<Event>) {
        loop {
            let wake = self.drive().await;
            let wake = tokio::time::Instant::from_std(wake.to_std(self.base));
            tokio::select! {
                () = self.cancel.cancelled() => break,
                event = rx.recv() => match event {
                    Some(event) => self.handle(event).await,
                    None => break,
                },
                () = tokio::time::sleep_until(wake) => {}
            }
        }
        for (_, a) in self.allocations.drain() {
            a.cancel.cancel();
        }
        for (_, c) in self.tcp_clients.drain() {
            c.cancel.cancel();
        }
        tracing::info!("relay stopped");
    }

    fn server(&mut self, transport: TransportType) -> &mut TurnServer {
        match transport {
            TransportType::Udp => &mut self.udp_server,
            TransportType::Tcp => &mut self.tcp_server,
        }
    }

    fn listen_addr(&self, transport: TransportType) -> SocketAddr {
        match transport {
            TransportType::Udp => self.udp_addr,
            TransportType::Tcp => self.tcp_addr,
        }
    }

    async fn handle(&mut self, event: Event) {
        let now = self.now();
        match event {
            Event::Udp { from, data } => {
                // STUN messages start with two zero bits; channel data (0x40-0x7f) carries none.
                if data.first().is_some_and(|b| *b < 0x40)
                    && !self.authorize(TransportType::Udp, from, &data)
                {
                    tracing::debug!(client = %from, "relay: expired or malformed credentials");
                    return;
                }
                let to = self.udp_addr;
                let out = self
                    .udp_server
                    .recv(Transmit::new(&data[..], TransportType::Udp, from, to), now);
                if let Some(out) = out.map(|t| t.build()) {
                    self.send(out).await;
                }
            }
            Event::TcpOpen { from, writer, cancel } => {
                self.tcp_clients
                    .insert(from, TcpClient { writer, cancel, framing: TurnTcpBuffer::new() });
            }
            Event::Tcp { from, data } => {
                if !self.authorize_tcp(from, &data) {
                    tracing::debug!(client = %from, "relay: expired or malformed credentials, closing");
                    self.close_tcp(from, now).await;
                    return;
                }
                let to = self.tcp_addr;
                let out = self
                    .tcp_server
                    .recv(Transmit::new(&data[..], TransportType::Tcp, from, to), now);
                if let Some(out) = out.map(|t| t.build()) {
                    self.send(out).await;
                }
            }
            Event::TcpClosed { from } => self.close_tcp(from, now).await,
            Event::Peer { relayed, from, data } => {
                let Some(transport) = self.allocations.get(&relayed).map(|a| a.transport) else {
                    return;
                };
                self.stats.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                let out = self
                    .server(transport)
                    .recv(Transmit::new(&data[..], TransportType::Udp, from, relayed), now);
                if let Some(out) = out.map(|t| t.build()) {
                    self.send(out).await;
                }
            }
        }
    }

    /// Ends a TCP client's connection, and tells the TCP server it has gone.
    async fn close_tcp(&mut self, client: SocketAddr, now: Instant) {
        if let Some(c) = self.tcp_clients.remove(&client) {
            c.cancel.cancel();
            let to = self.tcp_addr;
            let out =
                self.tcp_server.recv(Transmit::new(&[][..], TransportType::Tcp, client, to), now);
            if let Some(out) = out.map(|t| t.build()) {
                self.send(out).await;
            }
        }
    }

    /// Whether a client's STUN message may go on to the server: one with no username (the first
    /// allocate, a binding request) does, and so does one naming credentials this server minted
    /// that have not expired, whose password the server is given here the first time one arrives
    /// signed with it. Expired ones still do from a client holding an allocation, whose username
    /// the relay learned while it was current: a game that is playing keeps its relay (its
    /// refreshes and permissions), and only a new allocation needs current credentials.
    ///
    /// A client signing in with RFC 8489's anonymous USERHASH instead of a USERNAME is refused
    /// by the server (no password is known for it until its username has been seen): browsers
    /// and the apps' WebRTC send a USERNAME.
    fn authorize(&mut self, transport: TransportType, from: SocketAddr, data: &[u8]) -> bool {
        let Ok(msg) = Message::from_bytes(data) else {
            // Not ours to judge: the server answers it (or not) as the protocol says.
            return true;
        };
        let Ok(username) = msg.attribute::<Username>() else {
            return true;
        };
        let username = username.username();
        let key = (transport == TransportType::Tcp, username.to_owned());
        if !credentials::current(username, SystemTime::now()) {
            let playing = self.allocations.values().any(|a| a.client == (key.0, from));
            return playing && self.known.contains(&key);
        }
        // Learned only from a message signed with the username's password, so a stranger making
        // up usernames or addresses (UDP needs no handshake) cannot grow `known` or `players`
        // without end. An unsigned or wrongly signed one still goes on: the server answers it
        // with a 401.
        let Some(password) = signed_password(&self.secret, &msg, username) else { return true };
        if let Some(player) = credentials::player(username) {
            if self.players.len() >= self.max_allocations * 4 {
                let allocated: HashSet<_> = self.allocations.values().map(|a| a.client).collect();
                self.players.retain(|client, _| allocated.contains(client));
            }
            self.players.insert((key.0, from), player.to_owned());
        }
        if self.known.insert(key) {
            self.server(transport).add_user(username.to_owned(), password);
        }
        true
    }

    /// [`authorize`](Self::authorize) for every STUN message complete in a TCP client's stream
    /// once `data` is added to it.
    fn authorize_tcp(&mut self, from: SocketAddr, data: &[u8]) -> bool {
        let Some(client) = self.tcp_clients.get_mut(&from) else {
            return false;
        };
        let mut messages = Vec::new();
        let first = client.framing.incoming_tcp(Transmit::new(
            data,
            TransportType::Tcp,
            from,
            self.tcp_addr,
        ));
        match first {
            Err(_) => return false,
            Ok(Some(IncomingTcp::CompleteMessage(t, range))) => {
                messages.push(t.data[range].to_vec())
            }
            Ok(Some(IncomingTcp::StoredMessage(m, _))) => messages.push(m),
            Ok(_) => {}
        }
        loop {
            match client.framing.poll_recv() {
                Err(_) => return false,
                Ok(Some(StoredTcp::Message(m))) => messages.push(m),
                Ok(Some(StoredTcp::Channel(_))) => {}
                Ok(None) => break,
            }
        }
        messages.iter().all(|m| self.authorize(TransportType::Tcp, from, m))
    }

    /// Runs both servers until neither has anything to do now: opens and closes what they ask
    /// for and sends what they have queued. Returns when to call it again.
    async fn drive(&mut self) -> Instant {
        let mut wake = self.now() + std::time::Duration::from_secs(3600);
        for transport in [TransportType::Udp, TransportType::Tcp] {
            // After a drain that sent nothing, one more look: a TCP client's buffered message,
            // handled while draining, can leave work (an allocation) without sending anything.
            let mut looked_again = false;
            loop {
                let now = self.now();
                match self.server(transport).poll(now) {
                    TurnServerPollRet::WaitUntil(at) => {
                        wake = wake.min(at);
                        let mut sent = false;
                        while let Some(t) = self.server(transport).poll_transmit(now) {
                            self.send(t).await;
                            sent = true;
                        }
                        if sent {
                            looked_again = false;
                        } else if looked_again {
                            break;
                        } else {
                            looked_again = true;
                        }
                    }
                    TurnServerPollRet::AllocateSocket {
                        transport,
                        listen_addr,
                        client_addr,
                        allocation_transport,
                        family,
                    } => {
                        let result = self
                            .allocate(transport, client_addr, allocation_transport, family)
                            .await;
                        self.server(transport).allocated_socket(
                            transport,
                            listen_addr,
                            client_addr,
                            allocation_transport,
                            family,
                            result,
                            now,
                        );
                    }
                    TurnServerPollRet::SocketClose { listen_addr, .. } => {
                        if let Some(a) = self.allocations.remove(&listen_addr) {
                            a.cancel.cancel();
                            self.forwarding.retain(|(relayed, _)| *relayed != listen_addr);
                            self.stats.allocations.store(self.allocations.len(), Ordering::Relaxed);
                            tracing::info!(relayed = %listen_addr, "relay allocation closed");
                        }
                    }
                    TurnServerPollRet::TcpConnect {
                        relayed_addr,
                        peer_addr,
                        listen_addr,
                        client_addr,
                    } => {
                        // TURN-TCP is refused at allocation, so no allocation can ask this.
                        self.server(transport).tcp_connected(
                            relayed_addr,
                            peer_addr,
                            listen_addr,
                            client_addr,
                            Err(TcpConnectError::Forbidden),
                            now,
                        );
                    }
                    TurnServerPollRet::TcpClose { local_addr, remote_addr } => {
                        if local_addr == self.tcp_addr
                            && let Some(c) = self.tcp_clients.remove(&remote_addr)
                        {
                            c.cancel.cancel();
                        }
                    }
                }
            }
        }
        wake
    }

    /// Opens a relay socket for a client's allocation, beside the game sessions.
    async fn allocate(
        &mut self,
        transport: TransportType,
        client: SocketAddr,
        allocation_transport: TransportType,
        family: AddressFamily,
    ) -> Result<SocketAddr, SocketAllocateError> {
        let advertised = self.peers.advertised;
        let ours = if advertised.is_ipv4() { AddressFamily::IPV4 } else { AddressFamily::IPV6 };
        if family != ours {
            return Err(SocketAllocateError::AddressFamilyNotSupported);
        }
        if allocation_transport != TransportType::Udp
            || self.allocations.len() >= self.max_allocations
        {
            tracing::warn!(
                client = %client,
                open = self.allocations.len(),
                "relay allocation refused (TCP, or the relay is full)"
            );
            return Err(SocketAllocateError::InsufficientCapacity);
        }
        // An allocation is asked for signed (the server answers the first, unsigned, with 401),
        // so the player is known by now.
        let tcp = transport == TransportType::Tcp;
        let player = self.players.get(&(tcp, client)).cloned().unwrap_or_default();
        let theirs = self.allocations.values().filter(|a| a.player == player).count();
        if theirs >= PER_PLAYER {
            tracing::warn!(client = %client, player = %player, open = theirs, "relay allocation refused: this player holds too many");
            return Err(SocketAllocateError::InsufficientCapacity);
        }
        let (socket, local) = relay_socket(&self.peers).await.map_err(|e| {
            tracing::warn!(error = %e, "opening a relay socket");
            SocketAllocateError::InsufficientCapacity
        })?;
        let relayed = SocketAddr::new(advertised, local.port());
        let socket = Arc::new(socket);
        let cancel = self.cancel.child_token();
        tokio::spawn(read_udp(
            socket.clone(),
            Some((relayed, self.peers)),
            self.events.clone(),
            cancel.clone(),
        ));
        self.allocations.insert(
            relayed,
            Allocation { client: (tcp, client), player, socket, local, transport, cancel },
        );
        self.stats.allocations.store(self.allocations.len(), Ordering::Relaxed);
        tracing::info!(client = %client, transport = %transport, relayed = %relayed, "relay allocation opened");
        Ok(relayed)
    }

    /// Sends what a server produced: to a client (over UDP or its TCP connection), or from an
    /// allocation to a game session, and only to one.
    async fn send(&mut self, t: Transmit<Vec<u8>>) {
        if t.from == self.listen_addr(t.transport) {
            match t.transport {
                TransportType::Udp => {
                    if let Err(e) = self.udp.send_to(&t.data, t.to).await {
                        tracing::debug!(error = %e, client = %t.to, "relay: sending to a client");
                    }
                }
                TransportType::Tcp => {
                    if let Some(c) = self.tcp_clients.get(&t.to) {
                        // Full: the client is not keeping up; this packet is lost, as on UDP.
                        let _ = c.writer.try_send(t.data);
                    }
                }
            }
            return;
        }
        let Some(a) = self.allocations.get(&t.from) else {
            return;
        };
        let Some(to) = self.peers.route(t.to) else {
            tracing::debug!(peer = %t.to, "relay: refused, not a game session");
            return;
        };
        if self.forwarding.insert((t.from, to.port())) {
            // Nobody listening (tests, a server without sessions) is no error.
            let _ = self.forwards.send(Forward {
                session_port: to.port(),
                from: a.local,
                transport: a.transport.into(),
            });
        }
        self.stats.bytes.fetch_add(t.data.len() as u64, Ordering::Relaxed);
        if let Err(e) = a.socket.send_to(&t.data, to).await {
            tracing::debug!(error = %e, peer = %to, "relay: sending to a game session");
        }
    }
}

/// A relay socket beside the sessions, never on one of their ports: one there would stop a
/// game starting on it. The system picks the port; one in the sessions' range is held while
/// the next is asked for, so it is not given again.
async fn relay_socket(peers: &Peers) -> std::io::Result<(UdpSocket, SocketAddr)> {
    let mut held = Vec::new();
    for _ in 0..BIND_TRIES {
        let socket = UdpSocket::bind(SocketAddr::new(peers.local(), 0)).await?;
        let local = socket.local_addr()?;
        if !peers.is_session_port(local.port()) {
            return Ok((socket, local));
        }
        held.push(socket);
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AddrInUse,
        "every port the system offered is a session's",
    ))
}

/// Reads datagrams from a socket until cancelled: the relay's own (`relayed` none, from clients),
/// or an allocation's (from game sessions, anything else dropped).
async fn read_udp(
    socket: Arc<UdpSocket>,
    relayed: Option<(SocketAddr, Peers)>,
    events: mpsc::Sender<Event>,
    cancel: CancellationToken,
) {
    let mut buf = vec![0; DATAGRAM];
    loop {
        let (n, from) = tokio::select! {
            () = cancel.cancelled() => return,
            r = socket.recv_from(&mut buf) => match r {
                Ok(r) => r,
                // An ICMP error from an earlier send (a client gone): not this socket's end.
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                Err(e) => {
                    tracing::warn!(error = %e, "relay: reading a socket");
                    return;
                }
            },
        };
        let data = buf[..n].to_vec();
        let event = match relayed {
            None => Event::Udp { from, data },
            Some((relayed, peers)) => match peers.source(from) {
                Some(from) => Event::Peer { relayed, from, data },
                None => continue,
            },
        };
        if events.send(event).await.is_err() {
            return;
        }
    }
}

/// Accepts TCP clients until cancelled, up to `limit` at once and [`TCP_PER_ADDRESS`] from any
/// one address.
async fn accept_tcp(
    listener: TcpListener,
    limit: usize,
    events: mpsc::Sender<Event>,
    cancel: CancellationToken,
) {
    let open = Arc::new(AtomicUsize::new(0));
    let per_address = Arc::new(Mutex::new(HashMap::<IpAddr, usize>::new()));
    loop {
        let (stream, from) = tokio::select! {
            () = cancel.cancelled() => return,
            r = listener.accept() => match r {
                Ok(r) => r,
                Err(e) => {
                    tracing::debug!(error = %e, "relay: accepting a TCP client");
                    continue;
                }
            },
        };
        if open.load(Ordering::Relaxed) >= limit {
            tracing::warn!(client = %from, "relay: too many TCP clients, refused");
            continue;
        }
        let Some(slot) = AddressSlot::take(&per_address, from.ip()) else {
            tracing::debug!(client = %from, "relay: too many TCP clients from this address, refused");
            continue;
        };
        let _ = stream.set_nodelay(true);
        let (writer, rx) = mpsc::channel(TCP_QUEUE);
        let conn = cancel.child_token();
        if events.send(Event::TcpOpen { from, writer, cancel: conn.clone() }).await.is_err() {
            return;
        }
        open.fetch_add(1, Ordering::Relaxed);
        let (events, open) = (events.clone(), open.clone());
        tokio::spawn(async move {
            let _slot = slot;
            tcp_client(stream, from, rx, events.clone(), conn).await;
            open.fetch_sub(1, Ordering::Relaxed);
            let _ = events.send(Event::TcpClosed { from }).await;
        });
    }
}

/// One of an address's [`TCP_PER_ADDRESS`] connections, given back when dropped.
#[derive(Debug)]
struct AddressSlot {
    counts: Arc<Mutex<HashMap<IpAddr, usize>>>,
    ip: IpAddr,
}

impl AddressSlot {
    fn take(counts: &Arc<Mutex<HashMap<IpAddr, usize>>>, ip: IpAddr) -> Option<Self> {
        let mut map = counts.lock().unwrap_or_else(|e| e.into_inner());
        let n = map.entry(ip).or_default();
        if *n >= TCP_PER_ADDRESS {
            return None;
        }
        *n += 1;
        Some(Self { counts: counts.clone(), ip })
    }
}

impl Drop for AddressSlot {
    fn drop(&mut self) {
        let mut map = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = map.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                map.remove(&self.ip);
            }
        }
    }
}

/// One TCP client: forwards what it sends, writes what the relay queues, until either side ends,
/// or the client sends nothing for [`TCP_FIRST_MESSAGE`] after connecting or [`TCP_IDLE`] after.
async fn tcp_client(
    stream: TcpStream,
    from: SocketAddr,
    mut rx: mpsc::Receiver<Vec<u8>>,
    events: mpsc::Sender<Event>,
    cancel: CancellationToken,
) {
    let (mut read, mut write) = stream.into_split();
    let mut buf = vec![0; DATAGRAM];
    let quiet = tokio::time::sleep(TCP_FIRST_MESSAGE);
    tokio::pin!(quiet);
    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            () = &mut quiet => {
                tracing::debug!(client = %from, "relay: TCP client sent nothing, closing");
                break;
            }
            n = read.read(&mut buf) => match n {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    quiet.as_mut().reset(tokio::time::Instant::now() + TCP_IDLE);
                    if events.send(Event::Tcp { from, data: buf[..n].to_vec() }).await.is_err() {
                        break;
                    }
                }
            },
            out = rx.recv() => match out {
                Some(data) => {
                    if write.write_all(&data).await.is_err() {
                        break;
                    }
                }
                None => break,
            },
        }
    }
    let _ = write.shutdown().await;
}

/// The password of `username`, if `msg` carries a MESSAGE-INTEGRITY made with it: proof that its
/// sender was given these credentials, not only their (guessable) username.
fn signed_password(secret: &[u8], msg: &Message<'_>, username: &str) -> Option<String> {
    let password = credentials::password(secret, username);
    let key = LongTermKeyCredentials::new(username.to_owned(), password.clone(), REALM.to_owned());
    msg.validate_integrity(&key.into()).is_ok().then_some(password)
}

#[cfg(test)]
mod tests {
    use turn_server_proto::types::stun::attribute::Realm;
    use turn_server_proto::types::stun::message::{
        BINDING, IntegrityAlgorithm, MessageWrite, MessageWriteExt, MessageWriteVec,
    };

    use super::*;

    /// A binding request naming `username`, signed with `password` (or not signed).
    fn request(username: &str, password: Option<&str>) -> Vec<u8> {
        let mut msg = Message::builder_request(BINDING, MessageWriteVec::new());
        msg.add_attribute(&Username::new(username).unwrap()).unwrap();
        msg.add_attribute(&Realm::new(REALM).unwrap()).unwrap();
        if let Some(password) = password {
            let key = LongTermKeyCredentials::new(
                username.to_owned(),
                password.to_owned(),
                REALM.to_owned(),
            );
            msg.add_message_integrity(&key.into(), IntegrityAlgorithm::Sha1).unwrap();
        }
        msg.finish()
    }

    #[test]
    fn only_a_message_signed_with_the_minted_password_teaches_a_username() {
        let secret = b"relay secret";
        let username = "99999999999:7";
        let password = credentials::password(secret, username);

        let signed = request(username, Some(&password));
        let msg = Message::from_bytes(&signed).unwrap();
        assert_eq!(signed_password(secret, &msg, username), Some(password));

        // A made-up username (anyone can write a future expiry) signed with a guess, or not at
        // all: nothing is learned.
        let guessed = request(username, Some("guess"));
        assert_eq!(
            signed_password(secret, &Message::from_bytes(&guessed).unwrap(), username),
            None
        );
        let unsigned = request(username, None);
        assert_eq!(
            signed_password(secret, &Message::from_bytes(&unsigned).unwrap(), username),
            None
        );
    }

    #[tokio::test]
    async fn relay_sockets_keep_off_the_session_ports() {
        let peers = |ports| Peers {
            advertised: "192.0.2.10".parse().unwrap(),
            bind: "0.0.0.0".parse().unwrap(),
            ports,
        };
        let (_socket, local) = relay_socket(&peers((50000, 50009))).await.unwrap();
        assert!(!(50000..=50009).contains(&local.port()), "{local}");
        // Every port a session's: no socket, rather than one on a session's port.
        assert!(relay_socket(&peers((1, u16::MAX))).await.is_err());
    }

    /// A connected pair: the relay's end (accepted) and the client's.
    async fn tcp_pair() -> (TcpStream, SocketAddr, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
        let (server, from) = listener.accept().await.unwrap();
        (server, from, client)
    }

    /// Runs [`tcp_client`] on `server` and returns once it closes the connection, with how
    /// long that took (time is paused: it moves only to the next timer).
    async fn closes_after(server: TcpStream, from: SocketAddr, client: &mut TcpStream) -> Duration {
        let (events, mut rx) = mpsc::channel(16);
        let (_writer, queue) = mpsc::channel(1);
        let start = tokio::time::Instant::now();
        let task = tokio::spawn(tcp_client(server, from, queue, events, CancellationToken::new()));
        // Drain what the client forwards, so it never waits on the relay.
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
        let mut buf = [0; 16];
        assert_eq!(client.read(&mut buf).await.unwrap(), 0, "the relay closes the connection");
        task.await.unwrap();
        start.elapsed()
    }

    #[tokio::test(start_paused = true)]
    async fn closes_a_tcp_client_that_sends_nothing() {
        let (server, from, mut client) = tcp_pair().await;
        let took = closes_after(server, from, &mut client).await;
        assert!(took >= TCP_FIRST_MESSAGE && took < TCP_IDLE, "{took:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn closes_a_tcp_client_once_it_goes_quiet() {
        let (server, from, mut client) = tcp_pair().await;
        client.write_all(b"hello").await.unwrap();
        let took = closes_after(server, from, &mut client).await;
        assert!(took >= TCP_IDLE, "{took:?}");
    }

    #[test]
    fn caps_tcp_clients_per_address() {
        let counts = Arc::new(Mutex::new(HashMap::new()));
        let (a, b): (IpAddr, IpAddr) = ("192.0.2.1".parse().unwrap(), "192.0.2.2".parse().unwrap());
        let mut slots: Vec<_> =
            (0..TCP_PER_ADDRESS).map(|_| AddressSlot::take(&counts, a).unwrap()).collect();
        assert!(AddressSlot::take(&counts, a).is_none());
        assert!(AddressSlot::take(&counts, b).is_some(), "another address is unaffected");
        slots.pop();
        assert!(AddressSlot::take(&counts, a).is_some(), "a closed connection frees its slot");
        drop(slots);
        assert!(counts.lock().unwrap().is_empty(), "{counts:?}");
    }
}

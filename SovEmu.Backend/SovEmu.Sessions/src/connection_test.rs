//! A player's connection test (#395): a `sovemu-worker connection-test` on a port from the same
//! pool as the game sessions, answered as a game is, which checks the client's link and says what
//! it means for a game. The worker leaves on its own (the client disconnects, or its time is up);
//! its port goes back to the pool when it does.
//!
//! A test takes a game port, so few run at once ([`MAX_RUNNING`]), one per user, and a user starts
//! only so many in a while ([`PER_USER`] in [`WINDOW`]). While a test runs, the relay's reports of
//! the addresses it forwards from reach it as they reach a session ([`Workers::tell_test`]).

use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sovemu_ipc::{Reply, Request};
use sovemu_protocol::SessionDescription;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::Error;
use crate::workers::Workers;

/// How long a test may last, connected or not: long enough for a client on a slow network to
/// connect through a relay, be measured, and time a few round trips.
pub const TEST_SECONDS: u64 = 30;

/// The longest the check of the link takes, once connected.
const BUDGET_MS: u64 = 10_000;

/// Tests running at once, server-wide: each holds a game port.
const MAX_RUNNING: usize = 2;

/// Tests one user may start in [`WINDOW`].
const PER_USER: usize = 5;
const WINDOW: Duration = Duration::from_secs(600);

/// How long the worker gets to answer the offer.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);

/// After its own time is up, how long the worker gets to go before it is killed.
const EXIT_GRACE: Duration = Duration::from_secs(5);

/// A test that is running: whose it is, and the way to its worker's stdin.
#[derive(Debug)]
pub(crate) struct Running {
    user: i64,
    tell: mpsc::UnboundedSender<Request>,
}

impl Workers {
    /// Answers a client's offer with a connection-test worker on a free game port, for `user`.
    /// The worker checks the link and echoes the client's data channel for up to
    /// [`TEST_SECONDS`]. Refused ([`Error::Refused`]) when too many tests run, when the user
    /// has one running, or when they have started too many lately.
    pub async fn test_connection(
        self: &Arc<Self>,
        offer: SessionDescription,
        user: i64,
    ) -> Result<SessionDescription, Error> {
        let (tell, mut told) = mpsc::unbounded_channel();
        let port = self.admit_test(user, tell, Instant::now())?;
        let config = self.config();
        let mut command = self.worker_command("connection-test", port);
        command
            .arg("--timeout")
            .arg(TEST_SECONDS.to_string())
            .arg("--video-min-kbps")
            .arg(config.video_min_kbps.to_string())
            .arg("--video-max-kbps")
            .arg(config.video_max_kbps.to_string())
            .arg("--audio-kbps")
            .arg(config.audio_kbps.to_string())
            .arg("--budget-ms")
            .arg(BUDGET_MS.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Its few log lines go straight to the server's own log.
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                self.end_test(port);
                return Err(Error::Spawn(self.worker_bin(), e));
            }
        };
        let mut stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");

        let answered = tokio::time::timeout(ANSWER_TIMEOUT, async {
            write_line(&mut stdin, &Request::Offer { id: 1, offer, codec: None }).await?;
            let mut reply = String::new();
            BufReader::new(stdout).read_line(&mut reply).await?;
            match serde_json::from_str::<Reply>(&reply) {
                Ok(Reply::Answer { answer, .. }) => Ok(answer),
                Ok(Reply::Error { message, .. }) => Err(Error::Worker(message)),
                _ if reply.is_empty() => Err(Error::Exited),
                _ => Err(Error::Unexpected(reply.trim().to_owned())),
            }
        })
        .await
        .unwrap_or(Err(Error::Timeout("the connection test did not answer")));

        // The worker owns the port until it exits; it is killed if it overstays. Its stdin
        // carries what the relay reports meanwhile, and closing it tells the worker the server
        // has gone.
        let workers = self.clone();
        tokio::spawn(async move {
            let limit = tokio::time::sleep(Duration::from_secs(TEST_SECONDS) + EXIT_GRACE);
            tokio::pin!(limit);
            loop {
                tokio::select! {
                    _ = child.wait() => break,
                    () = &mut limit => {
                        tracing::warn!(udp.port = port, "connection test overstayed; killing it");
                        let _ = child.kill().await;
                        break;
                    }
                    Some(request) = told.recv() => {
                        let _ = write_line(&mut stdin, &request).await;
                    }
                }
            }
            drop(stdin);
            workers.end_test(port);
        });
        answered
    }

    /// Tells the connection test on UDP `port`, if one runs there, of `request` (the relay
    /// naming a client's address); whether there was one.
    pub fn tell_test(&self, port: u16, request: Request) -> bool {
        self.lock().tests.get(&port).is_some_and(|test| test.tell.send(request).is_ok())
    }

    /// Takes a port for `user`'s test at `now`, unless it is refused.
    pub(crate) fn admit_test(
        &self,
        user: i64,
        tell: mpsc::UnboundedSender<Request>,
        now: Instant,
    ) -> Result<u16, Error> {
        let ports = self.port_count();
        let mut guard = self.lock();
        // Borrowed through one reference, so its fields can be borrowed apart.
        let inner = &mut *guard;
        if inner.tests.values().any(|t| t.user == user) {
            return Err(Error::Refused("A connection test is already running for you."));
        }
        if inner.tests.len() >= MAX_RUNNING {
            return Err(Error::Refused(
                "Two connection tests are running on this server. Try again in a minute.",
            ));
        }
        let started = inner.tests_started.entry(user).or_default();
        while started.front().is_some_and(|at| now.duration_since(*at) >= WINDOW) {
            started.pop_front();
        }
        if started.len() >= PER_USER {
            return Err(Error::Refused(
                "You've run five connection tests in ten minutes. Try again later.",
            ));
        }
        let port = inner.free_ports.pop_first().ok_or(Error::NoPort(ports))?;
        started.push_back(now);
        inner.tests.insert(port, Running { user, tell });
        Ok(port)
    }

    /// The test on `port` has ended: its port goes back to the pool.
    pub(crate) fn end_test(&self, port: u16) {
        let mut inner = self.lock();
        inner.tests.remove(&port);
        inner.free_ports.insert(port);
    }
}

/// Writes one request as a JSON line. A worker that has already gone (it could not start) has
/// closed its stdin: that is it exiting, not a fault of the pipe's ("Broken pipe" would tell
/// nobody anything).
async fn write_line(
    stdin: &mut tokio::process::ChildStdin,
    request: &Request,
) -> Result<(), Error> {
    let mut line = serde_json::to_string(request)?;
    line.push('\n');
    stdin.write_all(line.as_bytes()).await.map_err(|_| Error::Exited)
}

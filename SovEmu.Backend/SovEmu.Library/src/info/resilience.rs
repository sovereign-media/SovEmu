//! How a source's requests are made safely: one [`Gate`] per source, which every lookup and
//! every media download goes through.
//!
//! - **Bulkhead** ([`Limiter`]): at most the account's threads open at once, their starts spaced
//!   by its per-minute limit. A download holds its slot until its body is read, so lookups and
//!   downloads together stay within the account.
//! - **Retry** ([`RetryPolicy`]): a transient failure (no answer, a timeout, a 5xx, a busy or
//!   thread-limit answer) is tried again after a growing, jittered wait, or after the wait the
//!   service asked for. Nothing else is retried.
//! - **Circuit breaker** ([`Breaker`]): after [`Breaker::THRESHOLD`] requests in a row fail even
//!   after their retries, the source is paused for a cooldown that doubles each time, then one
//!   request is let through to test it; a success closes it again. A quota that is used up
//!   pauses it until the service's daily reset, and refused credentials stop it for good.
//!
//! Waits use Tokio's clock, so tests run them with paused time.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::Instant;

use super::SourceState;

/// Requests open at once and the pause between their starts, resized as the account is learnt.
#[derive(Debug)]
pub(crate) struct Limiter {
    slots: Arc<Semaphore>,
    count: AtomicUsize,
    next_start: tokio::sync::Mutex<Option<Instant>>,
    interval: Mutex<Duration>,
}

impl Limiter {
    pub(crate) fn new(threads: usize, interval: Duration) -> Self {
        let threads = threads.max(1);
        Self {
            slots: Arc::new(Semaphore::new(threads)),
            count: AtomicUsize::new(threads),
            next_start: tokio::sync::Mutex::new(None),
            interval: Mutex::new(interval),
        }
    }

    /// Requests that may be open at once now.
    #[cfg(test)]
    pub(crate) fn threads(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }

    /// Slots free now (tests).
    #[cfg(test)]
    pub(crate) fn available(&self) -> usize {
        self.slots.available_permits()
    }

    pub(crate) fn interval(&self) -> Duration {
        *self.interval.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn set_interval(&self, interval: Duration) {
        *self.interval.lock().unwrap_or_else(|e| e.into_inner()) = interval;
    }

    /// Resizes the pool. Slots in use are not taken back: it shrinks as they are returned.
    pub(crate) fn resize(&self, threads: usize) {
        let want = threads.max(1);
        let have = self.count.swap(want, Ordering::SeqCst);
        if want > have {
            self.slots.add_permits(want - have);
        } else if want < have {
            let gone = self.slots.forget_permits(have - want);
            if gone < have - want {
                // In use now: forgotten when they come back.
                let slots = self.slots.clone();
                let owed = have - want - gone;
                tokio::spawn(async move {
                    if let Ok(p) = slots.acquire_many_owned(owed as u32).await {
                        p.forget();
                    }
                });
            }
        }
    }

    /// A slot, held until the permit is dropped, taken no sooner than the pacing allows.
    pub(crate) async fn acquire(&self) -> OwnedSemaphorePermit {
        let permit = self.slots.clone().acquire_owned().await.expect("the pool is never closed");
        // Reserve a start, then wait for it outside the lock, so slots wait for turns together.
        let start = {
            let mut next = self.next_start.lock().await;
            let now = Instant::now();
            let start = next.map_or(now, |t| t.max(now));
            *next = Some(start + self.interval());
            start
        };
        tokio::time::sleep_until(start).await;
        permit
    }
}

/// How a transient failure is retried: the waits before each new try.
#[derive(Debug, Clone)]
pub(crate) struct RetryPolicy {
    pub(crate) waits: Vec<Duration>,
    /// The longest wait a service's own `Retry-After` is followed for.
    pub(crate) max_wait: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            waits: vec![Duration::from_secs(2), Duration::from_secs(8), Duration::from_secs(30)],
            max_wait: Duration::from_secs(120),
        }
    }
}

impl RetryPolicy {
    /// The wait before try `n + 1` (after the `n`th failed), or none when the tries are used up:
    /// the service's own wait when it gave one, else the policy's, give or take a quarter.
    pub(crate) fn wait(&self, n: usize, asked: Option<Duration>) -> Option<Duration> {
        let base = self.waits.get(n)?;
        Some(match asked {
            Some(a) => a.min(self.max_wait),
            None => jitter(*base),
        })
    }
}

/// `d` give or take a quarter, so requests that failed together do not retry together.
fn jitter(d: Duration) -> Duration {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.subsec_nanos());
    d.mul_f64(0.75 + f64::from(nanos % 1000) / 2000.0)
}

/// Why a source is not asked now.
#[derive(Debug, Clone, PartialEq)]
enum Open {
    /// Until then; a request after it is let through to test the source.
    Until { at: Instant, reason: String },
    /// Until the server restarts (refused credentials).
    Stopped { reason: String },
}

#[derive(Debug, Default)]
struct BreakerState {
    /// Requests in a row that failed after their retries.
    failures: u32,
    /// Pauses in a row, which double the cooldown.
    trips: u32,
    open: Option<Open>,
    /// A test request is out: others wait for it.
    probing: bool,
}

/// The circuit breaker (see the module's notes).
#[derive(Debug, Default)]
pub(crate) struct Breaker {
    state: Mutex<BreakerState>,
}

/// The breaker refuses: the source is paused or stopped.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Refused {
    Paused { until: SystemTime, reason: String },
    Stopped { reason: String },
}

impl Breaker {
    /// Failures in a row that pause a source.
    pub(crate) const THRESHOLD: u32 = 5;
    /// The first pause; each pause in a row doubles it, up to [`Self::MAX_COOLDOWN`].
    pub(crate) const COOLDOWN: Duration = Duration::from_secs(120);
    pub(crate) const MAX_COOLDOWN: Duration = Duration::from_secs(30 * 60);

    fn lock(&self) -> std::sync::MutexGuard<'_, BreakerState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a request may go now. Once a pause is over, one request is let through to test
    /// the source; the others are refused until it answers.
    pub(crate) fn allow(&self) -> Result<(), Refused> {
        let mut s = self.lock();
        match &s.open {
            None => Ok(()),
            Some(Open::Stopped { reason }) => Err(Refused::Stopped { reason: reason.clone() }),
            Some(Open::Until { at, reason }) => {
                if Instant::now() >= *at && !s.probing {
                    s.probing = true;
                    Ok(())
                } else {
                    Err(Refused::Paused { until: to_system(*at), reason: reason.clone() })
                }
            }
        }
    }

    /// A request got an answer: the source works.
    pub(crate) fn success(&self) {
        let mut s = self.lock();
        if matches!(s.open, Some(Open::Stopped { .. })) {
            return;
        }
        *s = BreakerState::default();
    }

    /// A request failed after its retries. Returns the pause it started, if it did.
    pub(crate) fn failure(&self, reason: &str) -> Option<Refused> {
        let mut s = self.lock();
        if matches!(s.open, Some(Open::Stopped { .. })) {
            return None;
        }
        s.failures += 1;
        let test_failed = s.probing;
        s.probing = false;
        if s.failures < Self::THRESHOLD && !test_failed {
            return None;
        }
        let cooldown = Self::COOLDOWN.saturating_mul(1 << s.trips.min(4)).min(Self::MAX_COOLDOWN);
        s.trips += 1;
        s.failures = 0;
        let at = Instant::now() + cooldown;
        s.open = Some(Open::Until { at, reason: reason.to_owned() });
        Some(Refused::Paused { until: to_system(at), reason: reason.to_owned() })
    }

    /// Pauses the source until `until` (a quota used up, until its reset).
    pub(crate) fn pause_until(&self, until: SystemTime, reason: &str) -> Refused {
        let mut s = self.lock();
        let left = until.duration_since(SystemTime::now()).unwrap_or_default();
        s.open = Some(Open::Until { at: Instant::now() + left, reason: reason.to_owned() });
        s.probing = false;
        s.failures = 0;
        Refused::Paused { until, reason: reason.to_owned() }
    }

    /// Stops the source until the server restarts (refused credentials).
    pub(crate) fn stop(&self, reason: &str) -> Refused {
        let mut s = self.lock();
        s.open = Some(Open::Stopped { reason: reason.to_owned() });
        Refused::Stopped { reason: reason.to_owned() }
    }

    /// What admins see.
    pub(crate) fn state(&self) -> SourceState {
        let s = self.lock();
        match &s.open {
            None => SourceState::Ready,
            Some(Open::Stopped { reason }) => SourceState::Stopped { reason: reason.clone() },
            Some(Open::Until { at, reason }) if Instant::now() < *at => {
                SourceState::Paused { until: to_system(*at), reason: reason.clone() }
            }
            // Over: the next request tests it.
            Some(Open::Until { .. }) => SourceState::Ready,
        }
    }
}

/// A point on Tokio's clock as wall-clock time.
fn to_system(at: Instant) -> SystemTime {
    let now = Instant::now();
    if at >= now { SystemTime::now() + (at - now) } else { SystemTime::now() - (now - at) }
}

/// The next midnight UTC after `now`: when a daily quota starts again.
pub(crate) fn next_midnight_utc(now: SystemTime) -> SystemTime {
    let secs = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    UNIX_EPOCH + Duration::from_secs((secs / 86_400 + 1) * 86_400)
}

/// What one try of a request came to.
#[derive(Debug)]
pub(crate) enum Try<T> {
    Done(T),
    /// Worth trying again, after the service's own wait if it gave one.
    Transient {
        reason: String,
        after: Option<Duration>,
    },
    /// Not worth trying again; the source works, so the breaker counts no failure.
    Final(String),
    /// The daily quota is used up: the source pauses until it starts again.
    Quota(String),
    /// The credentials were refused: the source stops.
    Refused(String),
}

/// A request's end, after its retries.
#[derive(Debug)]
pub(crate) enum Ended<T> {
    Done(T, OwnedSemaphorePermit),
    /// Failed for good, or after its retries.
    Failed(String),
    /// The source is paused or stopped (by this request or before it).
    Refused(Refused),
}

/// A source's bulkhead, retry policy and circuit breaker together.
#[derive(Debug)]
pub(crate) struct Gate {
    pub(crate) limiter: Limiter,
    pub(crate) breaker: Breaker,
    pub(crate) policy: RetryPolicy,
}

impl Gate {
    pub(crate) fn new(threads: usize, interval: Duration) -> Self {
        Self {
            limiter: Limiter::new(threads, interval),
            breaker: Breaker::default(),
            policy: RetryPolicy::default(),
        }
    }

    /// Makes a request: `attempt` is one try, run in a slot. The slot comes back with the
    /// answer, so a download keeps it while its body is read. `waiting` is told when it waits.
    pub(crate) async fn run<T, F, Fut>(
        &self,
        mut attempt: F,
        waiting: &(dyn Fn() + Sync),
    ) -> Ended<T>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Try<T>>,
    {
        let mut tries = 0;
        loop {
            if let Err(r) = self.breaker.allow() {
                return Ended::Refused(r);
            }
            let permit = self.limiter.acquire().await;
            match attempt().await {
                Try::Done(value) => {
                    self.breaker.success();
                    return Ended::Done(value, permit);
                }
                Try::Final(reason) => {
                    self.breaker.success();
                    return Ended::Failed(reason);
                }
                Try::Quota(reason) => {
                    return Ended::Refused(
                        self.breaker.pause_until(next_midnight_utc(SystemTime::now()), &reason),
                    );
                }
                Try::Refused(reason) => return Ended::Refused(self.breaker.stop(&reason)),
                Try::Transient { reason, after } => {
                    drop(permit);
                    match self.policy.wait(tries, after) {
                        Some(wait) => {
                            tracing::debug!(wait_s = wait.as_secs_f64(), reason = %reason, "retrying");
                            waiting();
                            tokio::time::sleep(wait).await;
                            tries += 1;
                        }
                        None => {
                            return match self.breaker.failure(&reason) {
                                Some(paused) => Ended::Refused(paused),
                                None => Ended::Failed(reason),
                            };
                        }
                    }
                }
            }
        }
    }
}

/// The wait a `Retry-After` header asks for, in seconds (the HTTP-date form is ignored).
pub(crate) fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    value.trim().parse::<u64>().ok().map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    fn quiet() {}

    #[tokio::test(start_paused = true)]
    async fn a_transient_failure_is_retried_and_then_succeeds() {
        let gate = Gate::new(1, Duration::ZERO);
        let tries = AtomicU32::new(0);
        let start = Instant::now();
        let ended = gate
            .run(
                || {
                    let n = tries.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if n < 2 {
                            Try::Transient { reason: "timed out".into(), after: None }
                        } else {
                            Try::Done(n)
                        }
                    }
                },
                &quiet,
            )
            .await;
        assert!(matches!(ended, Ended::Done(2, _)));
        // 2 s and 8 s, give or take a quarter.
        let waited = start.elapsed();
        assert!(waited >= Duration::from_millis(7500) && waited <= Duration::from_millis(12500));
        assert_eq!(gate.breaker.state(), SourceState::Ready);
    }

    #[tokio::test(start_paused = true)]
    async fn the_services_own_wait_is_followed_up_to_a_limit() {
        let policy = RetryPolicy::default();
        assert_eq!(policy.wait(0, Some(Duration::from_secs(5))), Some(Duration::from_secs(5)));
        assert_eq!(policy.wait(0, Some(Duration::from_secs(900))), Some(Duration::from_secs(120)));
        assert_eq!(policy.wait(3, None), None, "three retries, then it gives up");
    }

    #[tokio::test(start_paused = true)]
    async fn a_final_failure_is_not_retried_and_does_not_pause() {
        let gate = Gate::new(1, Duration::ZERO);
        let tries = AtomicU32::new(0);
        for _ in 0..10 {
            let ended = gate
                .run(
                    || {
                        tries.fetch_add(1, Ordering::SeqCst);
                        async { Try::<()>::Final("no such media".into()) }
                    },
                    &quiet,
                )
                .await;
            assert!(matches!(ended, Ended::Failed(r) if r == "no such media"));
        }
        assert_eq!(tries.load(Ordering::SeqCst), 10, "once each");
        assert_eq!(gate.breaker.state(), SourceState::Ready);
    }

    #[tokio::test(start_paused = true)]
    async fn repeated_failures_pause_the_source_and_one_request_resumes_it() {
        let gate = Gate::new(1, Duration::ZERO);
        let busy = || async { Try::<()>::Transient { reason: "busy".into(), after: None } };
        for i in 1..Breaker::THRESHOLD {
            assert!(matches!(gate.run(busy, &quiet).await, Ended::Failed(_)), "failure {i}");
        }
        assert!(matches!(
            gate.run(busy, &quiet).await,
            Ended::Refused(Refused::Paused { ref reason, .. }) if reason == "busy"
        ));
        assert!(matches!(gate.breaker.state(), SourceState::Paused { .. }));
        // While paused, nothing is sent.
        let sent = AtomicU32::new(0);
        let count = || {
            sent.fetch_add(1, Ordering::SeqCst);
            async { Try::Done(()) }
        };
        assert!(matches!(gate.run(count, &quiet).await, Ended::Refused(_)));
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        // After the cooldown one request tests it, and its success closes the breaker.
        tokio::time::advance(Breaker::COOLDOWN + Duration::from_secs(1)).await;
        assert_eq!(gate.breaker.state(), SourceState::Ready);
        assert!(matches!(gate.run(count, &quiet).await, Ended::Done((), _)));
        assert_eq!(sent.load(Ordering::SeqCst), 1);
        assert_eq!(gate.breaker.state(), SourceState::Ready);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_test_pauses_again_for_longer() {
        let breaker = Breaker::default();
        for _ in 0..Breaker::THRESHOLD {
            breaker.failure("busy");
        }
        tokio::time::advance(Breaker::COOLDOWN).await;
        assert!(breaker.allow().is_ok(), "the test request");
        assert!(breaker.allow().is_err(), "only one");
        let Some(Refused::Paused { until, .. }) = breaker.failure("busy") else { panic!() };
        let left = until.duration_since(SystemTime::now()).unwrap();
        assert!(left > Breaker::COOLDOWN, "doubled: {left:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_quota_pauses_until_midnight_and_refused_credentials_stop() {
        let gate = Gate::new(1, Duration::ZERO);
        let ended = gate.run(|| async { Try::<()>::Quota("quota".into()) }, &quiet).await;
        let Ended::Refused(Refused::Paused { until, .. }) = ended else { panic!("{ended:?}") };
        assert_eq!(until, next_midnight_utc(SystemTime::now()));
        let gate = Gate::new(1, Duration::ZERO);
        let ended = gate.run(|| async { Try::<()>::Refused("login".into()) }, &quiet).await;
        assert!(matches!(ended, Ended::Refused(Refused::Stopped { .. })));
        gate.breaker.success();
        assert!(matches!(gate.breaker.state(), SourceState::Stopped { .. }), "stays stopped");
        assert_eq!(
            next_midnight_utc(UNIX_EPOCH + Duration::from_secs(86_400 + 5)),
            UNIX_EPOCH + Duration::from_secs(2 * 86_400)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_limiter_keeps_to_its_threads_and_resizes() {
        let limiter = Arc::new(Limiter::new(2, Duration::ZERO));
        let a = limiter.acquire().await;
        let _b = limiter.acquire().await;
        assert_eq!(limiter.available(), 0);
        let waiting = {
            let l = limiter.clone();
            tokio::spawn(async move { l.acquire().await })
        };
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished(), "a third waits");
        drop(a);
        let _c = waiting.await.unwrap();
        limiter.resize(4);
        assert_eq!((limiter.threads(), limiter.available()), (4, 2));
        limiter.resize(1);
        assert_eq!(limiter.threads(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn the_limiter_spaces_request_starts() {
        let limiter = Limiter::new(4, Duration::from_secs(1));
        let start = Instant::now();
        for _ in 0..3 {
            drop(limiter.acquire().await);
        }
        assert_eq!(start.elapsed(), Duration::from_secs(2), "starts at 0, 1 and 2 s");
    }

    #[test]
    fn reads_retry_after_in_seconds() {
        let mut h = reqwest::header::HeaderMap::new();
        assert_eq!(retry_after(&h), None);
        h.insert(reqwest::header::RETRY_AFTER, "7".parse().unwrap());
        assert_eq!(retry_after(&h), Some(Duration::from_secs(7)));
    }
}

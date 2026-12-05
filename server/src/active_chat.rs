//! Bounded, visible-chat reads. No provider labels, writes, or bodies in notifications.
//!
//! Kept independent of Config/HTTP so scheduling and cancellation can be tested in
//! isolation. The integration supplies existing common Messaging reads and gates.
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};
use tokio::{sync::Notify, task::JoinHandle};

pub const INTERVAL_MS: u64 = 10_000;
pub const LEASE_MS: u64 = 25_000;
const RETAIN_MS: u64 = 60_000;
const MAX_CLIENTS: usize = 128;
const MAX_TARGETS: usize = 32;
const MAX_IN_FLIGHT: usize = 2;

/// Canonical remote identities, resolved by the authenticated server endpoint.
/// Different local source aliases for the same destination share this key.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Target {
    pub connection: String,
    pub conversation: String,
    pub thread: Option<String>,
}
impl Target {
    fn valid(&self) -> bool {
        [&self.connection, &self.conversation]
            .into_iter()
            .all(|s| !s.is_empty() && s.len() <= 2048)
            && self
                .thread
                .as_ref()
                .is_none_or(|s| !s.is_empty() && s.len() <= 2048)
    }
}

/// Category discovery exposes operations as names and changes.native as a bool.
/// Missing/invalid capability is unknown, never permission to poll.
pub fn needs_polling(row: &Value) -> bool {
    row["changes"]["native"] == false
        && row["operations"].as_array().is_some_and(|ops| {
            ops.iter()
                .any(|op| op.as_str() == Some("messaging.messages.list"))
        })
}

#[derive(Clone, Debug)]
pub enum PollError {
    /// Terminal source/root auth or revoked access; only explicit recovery resumes.
    Paused,
    /// Resource-specific denial must not pause unrelated targets on the account.
    TargetPaused,
    /// Provider backoff, transport errors and invalid responses retain a deadline.
    RetryAfter(u64),
}
struct Interest {
    sequence: u64,
    until: u64,
    touched: u64,
    target: Option<Target>,
}
struct Entry {
    due: u64,
    touched: u64,
    running: Option<u64>,
    paused: bool,
    snapshot: Option<(u64, Value)>,
}
#[derive(Clone, Debug)]
pub struct Work {
    pub target: Target,
    pub ticket: u64,
}
#[derive(Default)]
pub struct Plan {
    pub cancel: Vec<u64>,
    pub start: Vec<Work>,
}
#[derive(Default)]
pub struct Coordinator {
    clients: HashMap<String, Interest>,
    entries: BTreeMap<Target, Entry>,
    ticket: u64,
}
impl Coordinator {
    /// Sequence tombstones prevent delayed old renewals from resurrecting a tab.
    /// An inactive request never renews the separate reconciliation activity lease.
    pub fn interest(
        &mut self,
        client: &str,
        sequence: u64,
        target: Option<Target>,
        now: u64,
    ) -> Result<(), &'static str> {
        if uuid::Uuid::parse_str(client).is_err()
            || sequence == 0
            || target.as_ref().is_some_and(|t| !t.valid())
        {
            return Err("Invalid active chat interest");
        }
        self.prune(now);
        if let Some(old) = self.clients.get(client) {
            if sequence <= old.sequence {
                return Ok(());
            }
        } else if self.clients.len() >= MAX_CLIENTS {
            return Err("Too many active chat clients");
        }
        if let Some(t) = &target {
            if !self.entries.contains_key(t) && self.entries.len() >= MAX_TARGETS {
                return Err("Too many active chat targets");
            }
            self.entries
                .entry(t.clone())
                .or_insert(Entry {
                    due: now,
                    touched: now,
                    running: None,
                    paused: false,
                    snapshot: None,
                })
                .touched = now;
        }
        self.clients.insert(
            client.into(),
            Interest {
                sequence,
                until: now.saturating_add(LEASE_MS),
                touched: now,
                target,
            },
        );
        Ok(())
    }
    fn active(&self, target: &Target, now: u64) -> bool {
        self.clients
            .values()
            .any(|i| i.until > now && i.target.as_ref() == Some(target))
    }
    fn prune(&mut self, now: u64) {
        self.clients
            .retain(|_, i| now.saturating_sub(i.touched) < LEASE_MS + RETAIN_MS);
        let clients = &self.clients;
        self.entries.retain(|t, e| {
            e.running.is_some()
                || e.paused
                || e.due > now
                || now.saturating_sub(e.touched) < RETAIN_MS
                || clients
                    .values()
                    .any(|i| i.until > now && i.target.as_ref() == Some(t))
        });
    }
    pub fn plan(&mut self, now: u64, allowed: impl Fn(&Target) -> bool) -> Plan {
        self.prune(now);
        let mut result = Plan::default();
        let wanted: Vec<_> = self
            .entries
            .iter()
            .map(|(t, e)| (t.clone(), !e.paused && self.active(t, now) && allowed(t)))
            .collect();
        for (target, wanted) in &wanted {
            let e = self.entries.get_mut(target).unwrap();
            if !wanted {
                if let Some(ticket) = e.running.take() {
                    result.cancel.push(ticket);
                    // Rapid tab toggles cannot buy extra reads.
                    e.due = e.due.max(now.saturating_add(INTERVAL_MS));
                }
            }
        }
        let running = self
            .entries
            .values()
            .filter(|e| e.running.is_some())
            .count();
        let mut candidates: Vec<_> = wanted
            .into_iter()
            .filter(|(t, wanted)| {
                let e = &self.entries[t];
                *wanted && !e.paused && e.running.is_none() && e.due <= now
            })
            .collect();
        candidates.sort_by_key(|(t, _)| self.entries[t].due);
        for (target, _) in candidates
            .into_iter()
            .take(MAX_IN_FLIGHT.saturating_sub(running))
        {
            self.ticket += 1;
            self.entries.get_mut(&target).unwrap().running = Some(self.ticket);
            result.start.push(Work {
                target,
                ticket: self.ticket,
            });
        }
        result
    }
    /// Returns true only for a changed successful snapshot still owned by a lease.
    pub fn complete(&mut self, work: &Work, result: Result<Value, PollError>, now: u64) -> bool {
        let active = self.active(&work.target, now);
        let Some(e) = self.entries.get_mut(&work.target) else {
            return false;
        };
        if e.running != Some(work.ticket) {
            return false;
        }
        e.running = None;
        e.touched = now;
        e.due = now.saturating_add(INTERVAL_MS);
        if !active {
            return false;
        }
        if matches!(result, Err(PollError::Paused)) {
            for (target, entry) in &mut self.entries {
                if target.connection == work.target.connection {
                    entry.paused = true;
                    entry.snapshot = None;
                }
            }
            return false;
        }
        match result {
            Ok(value) => {
                let changed = e
                    .snapshot
                    .as_ref()
                    .is_none_or(|(_, previous)| previous != &value);
                e.snapshot = Some((now, value));
                changed
            }
            Err(PollError::Paused) => unreachable!(),
            Err(PollError::TargetPaused) => {
                e.paused = true;
                e.snapshot = None;
                false
            }
            Err(PollError::RetryAfter(ms)) => {
                e.due = now.saturating_add(ms.clamp(60_000, 86_400_000));
                e.snapshot = None;
                false
            }
        }
    }
    #[cfg(test)]
    pub fn snapshot(&self, target: &Target, now: u64) -> Option<Value> {
        if !self.active(target, now) {
            return None;
        }
        let e = self.entries.get(target)?;
        if e.paused {
            return None;
        }
        e.snapshot
            .as_ref()
            .filter(|(at, _)| now.saturating_sub(*at) <= LEASE_MS)
            .map(|(_, v)| v.clone())
    }
    /// Called on verified auth recovery, not on a heartbeat or manual refresh.
    pub fn resume(&mut self, connection: &str) {
        for (target, entry) in &mut self.entries {
            if target.connection == connection {
                entry.paused = false;
            }
        }
    }
    pub fn reset(&mut self) {
        self.clients.clear();
        self.entries.clear();
        // Tickets remain unique, so old responses cannot match a new request.
    }
}

pub type ReadFuture = Pin<Box<dyn Future<Output = Result<Value, PollError>> + Send>>;
pub type Reader = Arc<dyn Fn(Target) -> ReadFuture + Send + Sync>;
pub type Gate = Arc<dyn Fn(&Target) -> bool + Send + Sync>;
pub type Changed = Arc<dyn Fn(&Target) + Send + Sync>;

pub struct Runtime {
    state: Mutex<Coordinator>,
    polling: RwLock<HashSet<String>>,
    wake: Notify,
    origin: Instant,
    reads: Mutex<HashMap<Target, SharedRead>>,
}
type CachedRead = Option<(Instant, Result<Value, PollError>)>;
struct SharedRead {
    touched: Instant,
    cell: Arc<tokio::sync::Mutex<CachedRead>>,
}
// Dropping the coordinator task must also cancel all of its HTTP reads.
#[derive(Default)]
struct Jobs(HashMap<u64, JoinHandle<()>>);
impl Drop for Jobs {
    fn drop(&mut self) {
        for job in self.0.values() {
            job.abort();
        }
    }
}
impl Default for Runtime {
    fn default() -> Self {
        Self {
            state: Mutex::new(Coordinator::default()),
            polling: RwLock::new(HashSet::new()),
            wake: Notify::new(),
            origin: Instant::now(),
            reads: Mutex::new(HashMap::new()),
        }
    }
}
impl Runtime {
    fn now(&self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }
    /// Replace only from a successful Messaging category discovery snapshot.
    /// Auth/transport failures must gate work without inventing a capability.
    pub fn discovery(&self, data: &Value) {
        let connections = data["connections"].as_array();
        let eligible = connections
            .into_iter()
            .flatten()
            .filter(|row| needs_polling(row))
            .filter_map(|row| row["id"].as_str().map(str::to_owned))
            .collect();
        *self.polling.write().unwrap() = eligible;
        self.wake.notify_one();
    }
    pub fn supports(&self, connection: &str) -> bool {
        self.polling.read().unwrap().contains(connection)
    }
    /// Ordinary latest-page GETs and scheduled reads share the same in-flight
    /// request/cache. Initial tab history therefore cannot overlap a poll. Older
    /// pages bypass this method. The bounded cache is private, never an SSE body.
    pub async fn read_shared<F, Fut>(&self, target: &Target, read: F) -> Result<Value, PollError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Value, PollError>>,
    {
        let cell = {
            let mut reads = self.reads.lock().unwrap();
            if !reads.contains_key(target) && reads.len() >= MAX_TARGETS * 2 {
                let idle = reads
                    .iter()
                    .filter(|(target, r)| {
                        Arc::strong_count(&r.cell) == 1
                            && !self.state.lock().unwrap().active(target, self.now())
                    })
                    .min_by_key(|(_, r)| r.touched)
                    .map(|(t, _)| t.clone());
                if let Some(idle) = idle {
                    reads.remove(&idle);
                } else {
                    return Err(PollError::RetryAfter(60_000));
                }
            }
            let shared = reads.entry(target.clone()).or_insert_with(|| SharedRead {
                touched: Instant::now(),
                cell: Arc::new(tokio::sync::Mutex::new(None)),
            });
            shared.touched = Instant::now();
            shared.cell.clone()
        };
        let mut cached = cell.lock().await;
        if let Some((at, result)) = &*cached {
            let ttl = match result {
                Err(PollError::Paused | PollError::TargetPaused) => u64::MAX,
                Err(PollError::RetryAfter(ms)) => (*ms).clamp(60_000, 86_400_000),
                Ok(_) => INTERVAL_MS,
            };
            if at.elapsed().as_millis() < ttl as u128 {
                return result.clone();
            }
        }
        let result = read().await;
        *cached = Some((Instant::now(), result.clone()));
        result
    }
    pub fn interest(
        &self,
        client: &str,
        sequence: u64,
        target: Option<Target>,
    ) -> Result<(), &'static str> {
        let result = self
            .state
            .lock()
            .unwrap()
            .interest(client, sequence, target, self.now());
        self.wake.notify_one();
        result
    }
    #[cfg(test)]
    pub fn snapshot(&self, target: &Target) -> Option<Value> {
        if !self.supports(&target.connection) {
            return None;
        }
        self.state.lock().unwrap().snapshot(target, self.now())
    }
    pub fn resume(&self, connection: &str) {
        self.state.lock().unwrap().resume(connection);
        self.reads
            .lock()
            .unwrap()
            .retain(|t, _| t.connection != connection);
        self.wake.notify_one();
    }
    pub fn reset(&self) {
        self.state.lock().unwrap().reset();
        self.polling.write().unwrap().clear();
        self.reads.lock().unwrap().clear();
        self.wake.notify_one();
    }

    /// Cancellation drops the in-flight read future (including its HTTP request).
    /// A 100ms gate sweep also stops reads after source auth/capability revocation.
    /// No timer backlog: deadlines are measured from completion, never catch-up.
    pub async fn run(self: Arc<Self>, reader: Reader, gate: Gate, changed: Changed) {
        let mut jobs = Jobs::default();
        loop {
            jobs.0.retain(|_, j| !j.is_finished());
            let plan = self
                .state
                .lock()
                .unwrap()
                .plan(self.now(), |t| self.supports(&t.connection) && gate(t));
            for ticket in plan.cancel {
                if let Some(job) = jobs.0.remove(&ticket) {
                    job.abort();
                    let _ = job.await;
                }
            }
            // reset removes all entries; cancel any jobs no longer represented.
            let tickets: Vec<_> = self
                .state
                .lock()
                .unwrap()
                .entries
                .values()
                .filter_map(|e| e.running)
                .collect();
            let stale: Vec<_> = jobs
                .0
                .keys()
                .filter(|ticket| !tickets.contains(ticket))
                .copied()
                .collect();
            for ticket in stale {
                if let Some(job) = jobs.0.remove(&ticket) {
                    job.abort();
                    let _ = job.await;
                }
            }
            for work in plan.start {
                let runtime = self.clone();
                let reader = reader.clone();
                let gate = gate.clone();
                let changed = changed.clone();
                jobs.0.insert(
                    work.ticket,
                    tokio::spawn(async move {
                        let result = runtime
                            .read_shared(&work.target, || reader(work.target.clone()))
                            .await;
                        let result =
                            if runtime.supports(&work.target.connection) && gate(&work.target) {
                                result
                            } else {
                                match result {
                                    Err(e) => Err(e),
                                    Ok(_) => Err(PollError::RetryAfter(60_000)),
                                }
                            };
                        let updated =
                            runtime
                                .state
                                .lock()
                                .unwrap()
                                .complete(&work, result, runtime.now());
                        if updated {
                            changed(&work.target);
                        }
                        runtime.wake.notify_one();
                    }),
                );
            }
            tokio::select! { _ = self.wake.notified() => {}, _ = tokio::time::sleep(Duration::from_millis(100)) => {} }
        }
    }
}

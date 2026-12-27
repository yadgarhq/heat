//! `L`, the in-memory `Lease` double the replicas of a test share.
//!
//! One [`LeaseStore`] is the lease row; each replica holds a [`ReplicaLease`]
//! that names it. Expiry reads the test's clock, so a test lapses a lease by
//! moving the clock, as a crashed holder that stops renewing does.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use yadgar_heat::lease::{Lease, LeaseError};
use yadgar_heat::schedule::Clock;

use super::TestClock;

#[derive(Debug, Default)]
struct Row {
    holder: Option<String>,
    until: Option<SystemTime>,
    renewals: usize,
    refuse_renew_after: Option<usize>,
    unreachable: bool,
    attempts: usize,
}

/// The shared lease row.
#[derive(Clone, Debug)]
pub struct LeaseStore {
    row: Arc<Mutex<Row>>,
    clock: TestClock,
}

impl LeaseStore {
    /// An empty row whose expiry reads `clock`.
    pub fn new(clock: TestClock) -> Self {
        Self {
            row: Arc::default(),
            clock,
        }
    }

    /// The lease as replica `name` sees it.
    pub fn replica(&self, name: &str) -> ReplicaLease {
        ReplicaLease {
            name: name.to_owned(),
            store: self.clone(),
        }
    }

    /// Refuse every renew after the first `n` renews succeed.
    pub fn refuse_renew_after(&self, n: usize) {
        self.row.lock().unwrap().refuse_renew_after = Some(n);
    }

    /// Answer every call with an error.
    pub fn unreachable(&self) {
        self.row.lock().unwrap().unreachable = true;
    }

    /// How many `try_acquire` calls reached the row, by any replica,
    /// answered or not.
    pub fn attempts(&self) -> usize {
        self.row.lock().unwrap().attempts
    }

    /// The current holder, if the lease has not lapsed.
    pub fn holder(&self) -> Option<String> {
        let now = self.clock.now();
        let row = self.row.lock().unwrap();
        match row.until {
            Some(until) if until > now => row.holder.clone(),
            _ => None,
        }
    }
}

/// One replica's view of `L`.
#[derive(Clone, Debug)]
pub struct ReplicaLease {
    name: String,
    store: LeaseStore,
}

impl ReplicaLease {
    fn acquire(&self, ttl: Duration) -> Result<bool, LeaseError> {
        let now = self.store.clock.now();
        let mut row = self.store.row.lock().unwrap();
        row.attempts += 1;
        if row.unreachable {
            return Err(LeaseError("the double is unreachable".into()));
        }
        let lapsed = row.until.is_none_or(|until| until <= now);
        if lapsed || row.holder.as_deref() == Some(&self.name) {
            row.holder = Some(self.name.clone());
            row.until = Some(now + ttl);
            return Ok(true);
        }
        Ok(false)
    }

    fn extend(&self, ttl: Duration) -> Result<bool, LeaseError> {
        let now = self.store.clock.now();
        let mut row = self.store.row.lock().unwrap();
        if row.unreachable {
            return Err(LeaseError("the double is unreachable".into()));
        }
        if row.refuse_renew_after.is_some_and(|n| row.renewals >= n) {
            return Ok(false);
        }
        let mine = row.holder.as_deref() == Some(&self.name);
        let live = row.until.is_some_and(|until| until > now);
        if mine && live {
            row.renewals += 1;
            row.until = Some(now + ttl);
            return Ok(true);
        }
        Ok(false)
    }
}

impl Lease for ReplicaLease {
    async fn try_acquire(&self, ttl: Duration) -> Result<bool, LeaseError> {
        self.acquire(ttl)
    }

    async fn renew(&self, ttl: Duration) -> Result<bool, LeaseError> {
        self.extend(ttl)
    }

    async fn release(&self) -> Result<(), LeaseError> {
        let mut row = self.store.row.lock().unwrap();
        if row.holder.as_deref() == Some(&self.name) {
            row.holder = None;
            row.until = None;
        }
        Ok(())
    }
}

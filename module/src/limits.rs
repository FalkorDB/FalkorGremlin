//! Limits on connections and logins, so that one client address cannot block the others.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{oneshot, OwnedSemaphorePermit, Semaphore};

/// Room for connections that have not logged in, when `max-connections` is lower.
const MIN_PENDING_CONNECTIONS: usize = 16;
/// Logins that one address can check at the same time.
const LOGINS_PER_ADDRESS: usize = 4;
/// Logins that all addresses together can check at the same time.
const MAX_LOGIN_CHECKS: usize = 16;
/// How long a failed login keeps its place, and how late its reply is.
pub const FAILED_LOGIN_DELAY: Duration = Duration::from_secs(1);

pub struct Limits {
    connections: Arc<Semaphore>,
    max_pending: usize,
    /// Connections that have not logged in, oldest first.
    pending: Mutex<PendingConnections>,
    logins: Mutex<HashMap<IpAddr, Arc<Semaphore>>>,
    /// Password checks that run at the same time, for all addresses. They outlive evictions.
    checks: Arc<Semaphore>,
}

#[derive(Default)]
struct PendingConnections {
    next_id: u64,
    entries: Vec<PendingEntry>,
}

struct PendingEntry {
    id: u64,
    address: IpAddr,
    evict: oneshot::Sender<()>,
}

/// The place of a connection that has not logged in, which dropping it gives up.
pub struct PendingConnection {
    id: u64,
    address: IpAddr,
    limits: Arc<Limits>,
}

impl Limits {
    pub fn new(max_connections: usize) -> Arc<Self> {
        Arc::new(Self {
            connections: Arc::new(Semaphore::new(max_connections)),
            max_pending: max_connections.max(MIN_PENDING_CONNECTIONS),
            pending: Mutex::default(),
            logins: Mutex::default(),
            checks: Arc::new(Semaphore::new(MAX_LOGIN_CHECKS)),
        })
    }

    /// Admits a new connection. When there is no room, the oldest connection of the address with
    /// the most of them is evicted, and its receiver gets a message.
    pub fn admit(self: &Arc<Self>, address: IpAddr) -> (PendingConnection, oneshot::Receiver<()>) {
        let address = client_network(address);
        let (evict, evicted) = oneshot::channel();
        let mut pending = lock(&self.pending);
        let id = pending.next_id;
        pending.next_id += 1;
        pending.entries.push(PendingEntry { id, address, evict });
        if pending.entries.len() > self.max_pending {
            let mut counts = HashMap::new();
            for entry in &pending.entries {
                *counts.entry(entry.address).or_insert(0_usize) += 1;
            }
            let most = counts.values().copied().max().unwrap_or(0);
            if let Some(index) = pending
                .entries
                .iter()
                .position(|entry| counts[&entry.address] == most)
            {
                let _ = pending.entries.remove(index).evict.send(());
            }
        }
        drop(pending);
        let connection = PendingConnection {
            id,
            address,
            limits: self.clone(),
        };
        (connection, evicted)
    }
}

impl PendingConnection {
    /// Waits until this address may check another login.
    pub async fn login_permit(&self) -> OwnedSemaphorePermit {
        let logins = {
            let mut logins = lock(&self.limits.logins);
            // An address without a waiting or failed login needs no entry.
            logins.retain(|_, logins| Arc::strong_count(logins) > 1);
            logins
                .entry(self.address)
                .or_insert_with(|| Arc::new(Semaphore::new(LOGINS_PER_ADDRESS)))
                .clone()
        };
        logins
            .acquire_owned()
            .await
            .expect("the semaphore is never closed")
    }

    /// Bounds the password checks. A check needs one permit, but not during the delay after a failure.
    pub fn login_checks(&self) -> Arc<Semaphore> {
        self.limits.checks.clone()
    }

    /// Exchanges this place for one of the `max-connections` places, if any is free. After that, the
    /// connection cannot be evicted.
    pub fn log_in(self) -> Option<OwnedSemaphorePermit> {
        let mut pending = lock(&self.limits.pending);
        let index = pending
            .entries
            .iter()
            .position(|entry| entry.id == self.id)?;
        let permit = self.limits.connections.clone().try_acquire_owned().ok()?;
        pending.entries.remove(index);
        Some(permit)
    }
}

impl Drop for PendingConnection {
    fn drop(&mut self) {
        lock(&self.limits.pending)
            .entries
            .retain(|entry| entry.id != self.id);
    }
}

/// One IPv6 client usually controls a whole /64 network, so its addresses count as one.
fn client_network(address: IpAddr) -> IpAddr {
    let address: IpAddr = address;
    match address.to_canonical() {
        IpAddr::V6(address) => {
            IpAddr::V6(Ipv6Addr::from_bits(address.to_bits() & (u128::MAX << 64)))
        }
        address => address,
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn one_address_cannot_block_others() {
        let limits = Limits::new(1);
        let other = limits.admit(address("192.0.2.2"));
        let mut greedy = (0..MIN_PENDING_CONNECTIONS)
            .map(|_| limits.admit(address("192.0.2.1")))
            .collect::<Vec<_>>();
        // The greedy address loses its own oldest connection, not the one of the other address.
        assert_eq!(greedy[0].1.try_recv(), Ok(()));
        let mut newcomer = limits.admit(address("192.0.2.3"));
        assert_eq!(greedy[1].1.try_recv(), Ok(()));
        assert!(greedy[2].1.try_recv().is_err());
        assert!(newcomer.1.try_recv().is_err());
        let (other, mut evicted) = other;
        assert!(evicted.try_recv().is_err());

        // A connection that logs in frees its place without being evicted.
        let _permit = other.log_in().unwrap();
        assert_ne!(evicted.try_recv(), Ok(()));
        let _next = limits.admit(address("192.0.2.1"));
        assert!(greedy[2].1.try_recv().is_err());
    }

    #[test]
    fn logged_in_connections_are_limited_separately() {
        let limits = Limits::new(1);
        let (first, _) = limits.admit(address("192.0.2.1"));
        let (second, _) = limits.admit(address("192.0.2.1"));
        let (third, _) = limits.admit(address("192.0.2.1"));
        let permit = first.log_in().unwrap();
        assert!(second.log_in().is_none());
        drop(permit);
        assert!(third.log_in().is_some());
        assert!(lock(&limits.pending).entries.is_empty());
    }

    #[test]
    fn an_evicted_connection_cannot_log_in() {
        let limits = Limits::new(1);
        let (evicted, _) = limits.admit(address("192.0.2.1"));
        let _others = (0..MIN_PENDING_CONNECTIONS)
            .map(|_| limits.admit(address("192.0.2.1")))
            .collect::<Vec<_>>();
        assert!(evicted.log_in().is_none());
        assert_eq!(limits.connections.available_permits(), 1);
    }

    #[tokio::test]
    async fn failed_logins_hold_back_only_their_address() {
        let limits = Limits::new(16);
        let (guesser, _) = limits.admit(address("2001:db8::1"));
        let (neighbor, _) = limits.admit(address("2001:db8::2"));
        let (other, _) = limits.admit(address("2001:db8:0:1::1"));
        let mut permits = Vec::new();
        for _ in 0..LOGINS_PER_ADDRESS {
            permits.push(guesser.login_permit().await);
        }
        let wait = Duration::from_millis(20);
        assert!(tokio::time::timeout(wait, neighbor.login_permit())
            .await
            .is_err());
        assert!(tokio::time::timeout(wait, other.login_permit())
            .await
            .is_ok());
        permits.pop();
        assert!(tokio::time::timeout(wait, neighbor.login_permit())
            .await
            .is_ok());
        permits.clear();
        drop(other.login_permit().await);
        assert_eq!(lock(&limits.logins).len(), 1);
    }

    #[test]
    fn groups_addresses_by_network() {
        for (left, right, same) in [
            ("192.0.2.1", "::ffff:192.0.2.1", true),
            ("192.0.2.1", "192.0.2.2", false),
            ("2001:db8::1", "2001:db8::ffff:1", true),
            ("2001:db8::1", "2001:db8:0:1::1", false),
        ] {
            let equal = client_network(address(left)) == client_network(address(right));
            assert_eq!(equal, same, "{left} and {right}");
        }
    }
}

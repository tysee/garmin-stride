//! src/interface/network_gate.rs is the server's single Garmin slot. A request made through
//! MCP claims it at once; when the background scheduler holds it, the request asks the
//! scheduler to yield at its next window and waits briefly, so background work never
//! displaces a user's own operation. The scheduler only claims a free, uncontested slot.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub(super) struct NetworkGate {
    slot: Arc<Semaphore>,
    background: AtomicBool,
    yield_requested: AtomicBool,
}

/// The scheduler's hold on the slot; dropping it releases the slot.
pub(super) struct BackgroundPermit {
    gate: Arc<NetworkGate>,
    _permit: OwnedSemaphorePermit,
}
impl Drop for BackgroundPermit {
    fn drop(&mut self) {
        self.gate.background.store(false, Ordering::SeqCst);
    }
}

impl NetworkGate {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            slot: Arc::new(Semaphore::new(1)),
            background: AtomicBool::new(false),
            yield_requested: AtomicBool::new(false),
        })
    }
    pub(super) fn busy(&self) -> bool {
        self.slot.available_permits() == 0
    }
    /// Claim the slot for a user's request. Busy with another request: `None` at once. Busy
    /// with the scheduler: ask it to yield and wait up to `patience`.
    pub(super) async fn claim(&self, patience: Duration) -> Option<OwnedSemaphorePermit> {
        if let Ok(permit) = self.slot.clone().try_acquire_owned() {
            return Some(permit);
        }
        if !self.background.load(Ordering::SeqCst) {
            return None;
        }
        self.yield_requested.store(true, Ordering::SeqCst);
        let claimed = tokio::time::timeout(patience, self.slot.clone().acquire_owned()).await;
        self.yield_requested.store(false, Ordering::SeqCst);
        claimed.ok()?.ok()
    }
    /// Claim a free slot for the scheduler; `None` while anything else holds or wants it.
    pub(super) fn try_background(self: &Arc<Self>) -> Option<BackgroundPermit> {
        if self.yield_requested.load(Ordering::SeqCst) {
            return None;
        }
        let permit = self.slot.clone().try_acquire_owned().ok()?;
        self.background.store(true, Ordering::SeqCst);
        Some(BackgroundPermit {
            gate: self.clone(),
            _permit: permit,
        })
    }
    /// Whether a user's request is waiting for the scheduler to let go.
    pub(super) fn yield_requested(&self) -> bool {
        self.yield_requested.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_user_request_never_waits_behind_another_request_and_the_scheduler_never_takes_a_busy_slot()
    -> anyhow::Result<()> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()?;
        let gate = NetworkGate::new();
        let user = runtime.block_on(gate.claim(Duration::from_millis(10)));
        assert!(user.is_some() && gate.busy());
        // The scheduler does not take or queue for a slot a request holds.
        assert!(gate.try_background().is_none());
        // A second request is told at once that the slot is busy.
        assert!(
            runtime
                .block_on(gate.claim(Duration::from_secs(5)))
                .is_none()
        );
        drop(user);
        assert!(gate.try_background().is_some());
        Ok(())
    }

    #[test]
    fn the_scheduler_yields_to_a_user_request_at_its_next_window() -> anyhow::Result<()> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()?;
        let gate = NetworkGate::new();
        let background = gate
            .try_background()
            .ok_or_else(|| anyhow::anyhow!("free slot"))?;
        let watcher = gate.clone();
        let worker = std::thread::spawn(move || {
            // The scheduler checks between windows and lets go when asked.
            while !watcher.yield_requested() {
                std::thread::sleep(Duration::from_millis(5));
            }
            drop(background);
        });
        let user = runtime.block_on(gate.claim(Duration::from_secs(5)));
        assert!(user.is_some());
        assert!(!gate.yield_requested());
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("scheduler thread panicked"))?;
        // While the request runs, the scheduler cannot come back.
        assert!(gate.try_background().is_none());
        Ok(())
    }
}

//! Serializes the passes that rewrite or delete blocks in the store.
//!
//! The garbage collector deletes blocks no retained commit references, while the
//! legacy-block converter rewrites every block in place. Run together, either can
//! pull the other's work out from under it: the collector may remove a block
//! between the converter's read and its write, or the converter may rewrite a
//! block the collector just judged unreachable. One process-wide gate, held for a
//! whole pass, keeps them apart.

use std::sync::Arc;

use tokio::sync::{Mutex, OwnedMutexGuard};

/// The gate shared by the garbage collector and the block converter.
#[derive(Clone, Default)]
pub struct BlockMaintenanceGate {
    lock: Arc<Mutex<()>>,
}

impl BlockMaintenanceGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Hold the gate for a pass, waiting for the other pass to finish.
    pub async fn hold(&self) -> OwnedMutexGuard<()> {
        self.lock.clone().lock_owned().await
    }

    /// Hold the gate only if no other pass owns it.
    pub fn try_hold(&self) -> Option<OwnedMutexGuard<()>> {
        self.lock.clone().try_lock_owned().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The collector must step aside rather than start a pass it cannot complete.
    #[test]
    fn a_held_gate_turns_the_other_pass_away() {
        let gate = BlockMaintenanceGate::new();
        let held = gate.try_hold().expect("the gate is free");
        assert!(gate.try_hold().is_none(), "a second pass must wait");
        drop(held);
        assert!(
            gate.try_hold().is_some(),
            "the gate frees when the pass ends"
        );
    }

    /// The one-shot conversion waits for a running collection instead of failing
    /// and leaving the store in the migration window until the next start.
    #[tokio::test]
    async fn a_pass_can_wait_for_the_other_one() {
        let gate = BlockMaintenanceGate::new();
        let held = gate.try_hold().unwrap();
        let waiter = {
            let gate = gate.clone();
            tokio::spawn(async move {
                let _guard = gate.hold().await;
            })
        };
        tokio::task::yield_now().await;
        assert!(!waiter.is_finished(), "the waiting pass has not started");
        drop(held);
        waiter.await.unwrap();
    }
}

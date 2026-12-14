//! Confirmed graphics restrictions are local to one process lifetime.
use std::collections::BTreeMap;

use super::ProcessInstance;

#[derive(Default)]
pub(super) struct RestrictedProcesses {
    by_pid: BTreeMap<u32, RestrictedInstance>,
}

struct RestrictedInstance {
    created: u64,
    seen: bool,
}

impl RestrictedProcesses {
    pub(super) fn remember(&mut self, (pid, created): ProcessInstance) {
        self.by_pid.insert(
            pid,
            RestrictedInstance {
                created,
                seen: true,
            },
        );
    }

    pub(super) fn begin_scan(&mut self, managed: impl Iterator<Item = u32>) {
        if self.by_pid.is_empty() {
            return;
        }
        // A manual action may have acquired ownership since the last pass.
        // Never suppress verification, handoff or release for that PID.
        for id in managed {
            self.by_pid.remove(&id);
        }
        for entry in self.by_pid.values_mut() {
            entry.seen = false;
        }
    }

    pub(super) fn observe(&mut self, pid: u32, created: Option<u64>) -> bool {
        let Some(entry) = self.by_pid.get_mut(&pid) else {
            return false;
        };
        entry.seen = created == Some(entry.created);
        entry.seen
    }

    pub(super) fn finish_scan(&mut self) {
        self.by_pid.retain(|_, entry| entry.seen);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restriction_tracks_one_live_generation_even_across_an_interrupted_scan() {
        let mut cache = RestrictedProcesses::default();
        cache.remember((42, 111));
        cache.begin_scan(std::iter::empty());
        assert!(!cache.observe(43, Some(112)));
        // A pause ended the previous scan early. Only complete inventories prune.
        cache.begin_scan(std::iter::empty());
        assert!(cache.observe(42, Some(111)));
        cache.finish_scan();

        cache.begin_scan(std::iter::empty());
        assert!(!cache.observe(42, Some(222)));
        cache.finish_scan();
        assert!(cache.by_pid.is_empty());
        cache.remember((42, 222));
        cache.begin_scan(std::iter::empty());
        assert!(!cache.observe(42, None));
        cache.finish_scan();
        assert!(cache.by_pid.is_empty());
    }

    #[test]
    fn managed_and_exited_processes_cannot_leave_restrictions_behind() {
        let mut cache = RestrictedProcesses::default();
        for pid in [10, 20, 30] {
            cache.remember((pid, 123));
        }
        cache.begin_scan([10].into_iter());
        assert!(!cache.observe(10, Some(123)));
        assert!(cache.observe(20, Some(123)));
        cache.finish_scan();
        assert_eq!(cache.by_pid.keys().copied().collect::<Vec<_>>(), [20]);
    }
}

use super::*;
pub(crate) use super::{changed_topology, claim, claim_for};
use crate::foreground::ProcessInfo;

/// Provide synthetic observations and failure injection without exposing the fake platform.
pub(crate) struct PlacementFixture(CpuAllocationCoordinator<FakePlatform>);

impl PlacementFixture {
    pub(crate) fn new() -> Self {
        Self(coordinator())
    }

    pub(crate) fn coordinator(
        &mut self,
    ) -> &mut CpuAllocationCoordinator<impl CpuAllocationPlatform> {
        &mut self.0
    }

    pub(crate) fn add_worker(&mut self, id: u32) {
        let mut worker = process_state(&self.0);
        worker.identity = identity(id, 7);
        self.0
            .platform
            .state
            .borrow_mut()
            .processes
            .insert(id, worker);
    }

    pub(crate) fn set_guarded_instance(
        &mut self,
        name: &str,
        path: &Path,
        creation: u64,
        deny: bool,
    ) {
        let mut state = self.0.platform.state.borrow_mut();
        state.deny_open = deny;
        state.processes.get_mut(&42).unwrap().identity =
            ProcessIdentity::new(42, name.into(), path.to_owned(), creation, Some(1));
    }

    pub(crate) fn set_external_affinity(&mut self, mask: usize) {
        self.0
            .platform
            .state
            .borrow_mut()
            .processes
            .get_mut(&42)
            .unwrap()
            .affinity = mask;
    }

    pub(crate) fn affinity(&self, id: u32) -> usize {
        self.0.platform.state.borrow().processes[&id].affinity
    }

    pub(crate) fn cpu_sets(&self, id: u32) -> Vec<u32> {
        self.0.platform.state.borrow().processes[&id]
            .cpu_sets
            .clone()
    }

    pub(crate) fn events(&self) -> Vec<String> {
        self.0.platform.state.borrow().events.clone()
    }

    pub(crate) fn clear_events(&mut self) {
        self.0.platform.state.borrow_mut().events.clear();
    }

    pub(crate) fn deny_open(&mut self, id: u32) {
        self.0
            .platform
            .state
            .borrow_mut()
            .denied_processes
            .insert(id);
    }

    pub(crate) fn fail_next_affinity_apply(&mut self) {
        self.0
            .platform
            .state
            .borrow_mut()
            .affinity_apply_failures_remaining = 1;
    }

    pub(crate) fn fail_next_cpu_sets_apply(&mut self) {
        self.0.platform.state.borrow_mut().fail_next_cpu_sets_apply = true;
    }

    pub(crate) fn fail_next_commit(&mut self) {
        self.0.platform.state.borrow_mut().fail_next_commit = true;
    }

    pub(crate) fn fail_inventory(&mut self, fail: bool) {
        self.0.platform.state.borrow_mut().fail_inventory = fail;
    }

    pub(crate) fn queue_handoff(&mut self) {
        let key = process_state(&self.0).identity.key();
        self.0
            .pending_reconciliations
            .insert(key, PendingReconciliation::Handoff);
    }

    pub(crate) fn assert_only_handoff_retries(&self) {
        assert!(self
            .0
            .pending_reconciliations
            .values()
            .all(|pending| matches!(pending, PendingReconciliation::HandoffRetry)));
    }

    pub(crate) fn assert_no_adaptive_claims(&self) {
        assert!(self.0.claims[&ControlOwner::AdaptiveEngine].is_empty());
    }

    pub(crate) fn assert_no_other_adaptive_claims(&self, id: u32) {
        assert!(self
            .0
            .claims
            .get(&ControlOwner::AdaptiveEngine)
            .is_none_or(|claims| claims.keys().all(|key| *key == target(id, 7).key())));
    }
}

pub(crate) fn with_guarded_affinity(
    run: impl FnOnce(ProcessInfo, &Path, CpuSelection, usize, usize, &dyn Fn() -> usize),
) {
    use crate::platform::windows::process;
    crate::control::process_guard_fixture::with_guarded_process(
        "hard-affinity",
        |process, path, _| {
            let readback = process::open_safety_only(process.id).unwrap();
            windows_cpu_allocation::validate_group_zero_affinity(&readback).unwrap();
            let read_mask = || windows_cpu_allocation::query_affinity(&readback).unwrap().0;
            let baseline = read_mask();
            assert!(
                baseline.count_ones() > 1,
                "the disposable process needs two available processors"
            );
            let requested = 1usize << baseline.trailing_zeros();
            let topology = windows_cpu_allocation::topology::query().unwrap();
            let selection =
                CpuSelection::from_group_zero_mask(&topology, requested as u64).unwrap();
            run(process, path, selection, baseline, requested, &read_mask);
        },
    );
}

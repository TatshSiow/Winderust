//! API calls on the opt-in idle fixture's worker only, including retries and fallbacks.
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct NativeDemand {
    pub(crate) basic_queries: u64,
    pub(crate) toolhelp_snapshots: u64,
    pub(crate) toolhelp_first: u64,
    pub(crate) toolhelp_next: u64,
    pub(crate) open_attempts: u64,
    pub(crate) opens: u64,
}

thread_local! {
    static COUNTERS: Cell<Option<NativeDemand>> = const { Cell::new(None) };
}

pub(super) fn record(update: impl FnOnce(&mut NativeDemand)) {
    if let Some(mut counters) = COUNTERS.get() {
        update(&mut counters);
        COUNTERS.set(Some(counters));
    }
}

#[test]
fn read_only_opens_distinguish_attempts_from_handles_and_drain_once() {
    use super::process::{open, ProcessAccess};

    NativeDemand::start();
    assert!(open(0, ProcessAccess::SafetyOnly).is_err());
    assert!(open(std::process::id(), ProcessAccess::SafetyOnly).is_ok());
    let mut counts = NativeDemand::default();
    counts.collect_pass();
    assert_eq!((counts.open_attempts, counts.opens), (2, 1));
    counts.collect_pass();
    assert_eq!((counts.open_attempts, counts.opens), (2, 1));
}

impl NativeDemand {
    pub(crate) fn start() {
        COUNTERS.set(Some(Self::default()));
    }

    pub(crate) fn collect_pass(&mut self) {
        let pass = COUNTERS.replace(Some(Self::default())).unwrap();
        self.basic_queries += pass.basic_queries;
        self.toolhelp_snapshots += pass.toolhelp_snapshots;
        self.toolhelp_first += pass.toolhelp_first;
        self.toolhelp_next += pass.toolhelp_next;
        self.open_attempts += pass.open_attempts;
        self.opens += pass.opens;
    }
}

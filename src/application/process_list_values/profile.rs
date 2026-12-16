use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

use super::{LiveSampler, LiveSnapshot, PriorityRequest};

#[derive(Debug, Default)]
pub(super) struct StageTimings {
    pub(super) catalog: Duration,
    pub(super) gpu_usage: Duration,
    pub(super) gpu_memory: Duration,
    pub(super) resources: Duration,
    pub(super) cpu_delta: Duration,
    pub(super) priorities: Duration,
}

thread_local! {
    static ACTIVE: RefCell<Option<(Instant, StageTimings)>> = const { RefCell::new(None) };
}

pub(super) fn sample(
    sampler: &mut LiveSampler,
    request: PriorityRequest,
) -> (LiveSnapshot, StageTimings) {
    ACTIVE.set(Some((Instant::now(), StageTimings::default())));
    let snapshot = sampler.sample(true, true, request);
    let (_, timings) = ACTIVE.take().expect("profiled refresh timings");
    (snapshot, timings)
}

pub(super) fn start_stage() {
    mark(|_, _| {});
}

pub(super) fn mark(record: impl FnOnce(&mut StageTimings, Duration)) {
    ACTIVE.with_borrow_mut(|active| {
        if let Some((previous, timings)) = active {
            let now = Instant::now();
            record(timings, now.duration_since(*previous));
            *previous = now;
        }
    });
}

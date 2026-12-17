//! Per-generation affinity qualification, minimum hold and cooldown.
use crate::{
    config::{CpuLimiterAffinityLimit, ProcessGuardSettings},
    process_values::{cpu_limiter::CpuLimiterAffinityStatus, ProcessCpuSample, ProcessInfo},
    runtime::observations::process_cpu_time_percent,
};
use std::time::{Duration, Instant};

/// A retained duty claim still protects the target while its release is pending.
pub(crate) fn blocked_status(
    duty_owned: bool,
    limit: &CpuLimiterAffinityLimit,
    process: &ProcessInfo,
    self_id: u32,
    session: Option<u32>,
    guard: &ProcessGuardSettings,
) -> Option<CpuLimiterAffinityStatus> {
    if duty_owned {
        Some(CpuLimiterAffinityStatus::Shadowed)
    } else if !limit.is_valid() || !super::eligible_process(process, self_id, session, guard) {
        Some(CpuLimiterAffinityStatus::Unavailable)
    } else {
        None
    }
}

const MAX_SAMPLE_GAP: Duration = Duration::from_secs(3);
const MIN_HOLD: Duration = Duration::from_secs(10);
const RELEASE_SUSTAIN: Duration = Duration::from_secs(3);
const COOLDOWN: Duration = Duration::from_secs(20);
const RELEASE_THRESHOLD_FRACTION: f32 = 0.7;

pub(crate) struct ObservedProcess {
    rule: CpuLimiterAffinityLimit,
    previous_sample: Option<ProcessCpuSample>,
    phase: Phase,
}

#[derive(Default)]
enum Phase {
    #[default]
    Qualifying,
    Sustaining(Instant),
    Holding {
        since: Instant,
        low_since: Option<Instant>,
        processors: usize,
    },
    CoolingDown(Instant, CpuLimiterAffinityStatus),
}

pub(crate) enum Decision {
    Wait(CpuLimiterAffinityStatus),
    Claim(Instant),
}

impl ObservedProcess {
    pub(crate) fn new(rule: &CpuLimiterAffinityLimit) -> Self {
        Self {
            rule: rule.clone(),
            previous_sample: None,
            phase: Phase::Qualifying,
        }
    }

    pub(crate) fn observe(
        &mut self,
        current: ProcessCpuSample,
        logical_processors: usize,
    ) -> Decision {
        use CpuLimiterAffinityStatus::{CoolingDown, Qualifying};

        let now = current.sampled_at;
        let previous = self.previous_sample.replace(current);
        if let Phase::CoolingDown(until, status) = self.phase {
            if now < until {
                return Decision::Wait(status);
            }
            self.phase = Phase::Qualifying;
        }
        let usage = previous
            .filter(|previous| {
                now > previous.sampled_at
                    && now.duration_since(previous.sampled_at) <= MAX_SAMPLE_GAP
            })
            .and_then(|previous| process_cpu_time_percent(previous, current, logical_processors));
        let Some(usage) = usage else {
            return if matches!(self.phase, Phase::Holding { .. }) {
                self.cool_down(now, CoolingDown)
            } else {
                self.phase = Phase::Qualifying;
                Decision::Wait(Qualifying)
            };
        };
        let trigger = f32::from(self.rule.trigger_percent);
        if let Phase::Holding {
            since,
            ref mut low_since,
            processors,
        } = self.phase
        {
            let max_restricted_usage = processors as f32 * 100.0 / logical_processors as f32;
            let release_threshold = trigger.min(max_restricted_usage) * RELEASE_THRESHOLD_FRACTION;
            if usage < release_threshold {
                let low_since = *low_since.get_or_insert(now);
                if now.duration_since(since) >= MIN_HOLD
                    && now.duration_since(low_since) >= RELEASE_SUSTAIN
                {
                    return self.cool_down(now, CoolingDown);
                }
            } else {
                *low_since = None;
            }
            return Decision::Claim(since);
        }
        if usage < trigger {
            self.phase = Phase::Qualifying;
            return Decision::Wait(Qualifying);
        }
        if let Phase::Sustaining(since) = self.phase {
            if now.duration_since(since) >= Duration::from_secs(self.rule.sustain_seconds) {
                return Decision::Claim(now);
            }
        } else {
            self.phase = Phase::Sustaining(now);
        }
        Decision::Wait(Qualifying)
    }

    fn cool_down(&mut self, now: Instant, status: CpuLimiterAffinityStatus) -> Decision {
        self.phase = Phase::CoolingDown(now + COOLDOWN, status);
        Decision::Wait(status)
    }

    pub(crate) fn matches(&self, rule: &CpuLimiterAffinityLimit) -> bool {
        self.rule == *rule
    }

    pub(crate) fn missing_sample(
        &mut self,
        owns_limit: bool,
        now: impl FnOnce() -> Instant,
    ) -> CpuLimiterAffinityStatus {
        self.previous_sample = None;
        let sampled_at = (owns_limit || matches!(self.phase, Phase::CoolingDown(..))).then(now);
        match (&self.phase, sampled_at) {
            // A pending restoration must not restart an unexpired policy deadline.
            (Phase::CoolingDown(until, status), Some(at)) if at < *until => *status,
            (_, Some(at)) if owns_limit => {
                self.cool_down(at, CpuLimiterAffinityStatus::CoolingDown);
                CpuLimiterAffinityStatus::CoolingDown
            }
            _ => {
                self.phase = Phase::Qualifying;
                CpuLimiterAffinityStatus::Qualifying
            }
        }
    }

    pub(crate) fn reconcile(
        &mut self,
        since: Instant,
        sampled_at: Instant,
        status: CpuLimiterAffinityStatus,
    ) {
        match status {
            CpuLimiterAffinityStatus::Active(count) => self.confirm(since, count),
            _ => {
                self.cool_down(sampled_at, status);
            }
        }
    }

    fn confirm(&mut self, since: Instant, processors: usize) {
        if let Phase::Holding {
            processors: previous,
            ..
        } = &mut self.phase
        {
            *previous = processors;
        } else {
            self.phase = Phase::Holding {
                since,
                low_since: None,
                processors,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(start: Instant, seconds: u64, cpu_100ns: u64) -> ProcessCpuSample {
        ProcessCpuSample {
            sampled_at: start + Duration::from_secs(seconds),
            cpu_time_100ns: cpu_100ns,
        }
    }

    #[test]
    fn qualifies_from_total_cpu_usage_and_holds_while_restricted_cores_are_busy() {
        let start = Instant::now();
        let mut process = ObservedProcess::new(&CpuLimiterAffinityLimit {
            trigger_percent: 25,
            sustain_seconds: 2,
            ..Default::default()
        });
        for second in 0..3 {
            assert!(matches!(
                process.observe(sample(start, second, second * 30_000_000), 8),
                Decision::Wait(CpuLimiterAffinityStatus::Qualifying)
            ));
        }
        let Decision::Claim(since) = process.observe(sample(start, 3, 90_000_000), 8) else {
            panic!("three busy logical processors exceed 25% of an eight-processor host");
        };
        process.confirm(since, 1);
        for second in 4..=25 {
            assert!(matches!(
                process.observe(
                    sample(start, second, 90_000_000 + (second - 3) * 10_000_000),
                    8
                ),
                Decision::Claim(_)
            ));
        }
        for second in 26..29 {
            assert!(matches!(
                process.observe(sample(start, second, 310_000_000), 8),
                Decision::Claim(_)
            ));
        }
        assert!(matches!(
            process.observe(sample(start, 29, 310_000_000), 8),
            Decision::Wait(CpuLimiterAffinityStatus::CoolingDown)
        ));
        assert_eq!(
            process.missing_sample(false, || start + Duration::from_secs(30)),
            CpuLimiterAffinityStatus::CoolingDown
        );
        assert!(process.previous_sample.is_none());
        let busy = |second| sample(start, second, 310_000_000 + (second - 29) * 30_000_000);
        for second in 31..49 {
            assert!(
                matches!(
                    process.observe(busy(second), 8),
                    Decision::Wait(CpuLimiterAffinityStatus::CoolingDown)
                ),
                "expected cooldown at second {second}"
            );
        }
        for second in 49..51 {
            assert!(matches!(
                process.observe(busy(second), 8),
                Decision::Wait(CpuLimiterAffinityStatus::Qualifying)
            ));
        }
        assert!(matches!(
            process.observe(busy(51), 8),
            Decision::Claim(since) if since == start + Duration::from_secs(51)
        ));
    }

    #[test]
    fn a_gap_resets_qualification_and_releases_a_held_limit() {
        let start = Instant::now();
        let mut process = ObservedProcess::new(&CpuLimiterAffinityLimit {
            trigger_percent: 10,
            sustain_seconds: 1,
            ..Default::default()
        });
        for second in [0, 1, 5, 6] {
            assert!(matches!(
                process.observe(sample(start, second, second * 10_000_000), 8),
                Decision::Wait(CpuLimiterAffinityStatus::Qualifying)
            ));
        }
        let Decision::Claim(since) = process.observe(sample(start, 7, 70_000_000), 8) else {
            panic!("fresh samples sustained the configured threshold");
        };
        process.confirm(since, 1);
        assert!(matches!(
            process.observe(sample(start, 11, 110_000_000), 8),
            Decision::Wait(CpuLimiterAffinityStatus::CoolingDown)
        ));
    }

    #[test]
    fn duty_coverage_precedes_affinity_eligibility_and_releases_only_to_valid_targets() {
        use crate::cpu_topology::{CpuSelection, ProcessorId};
        use CpuLimiterAffinityStatus::{Shadowed, Unavailable};
        let mut limit = CpuLimiterAffinityLimit::default();
        let process = ProcessInfo {
            creation_time: Some(1),
            session_id: Some(1),
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
            ..ProcessInfo::from_entry(7, 0, "encoder.exe".into())
        };
        let guard = ProcessGuardSettings::default();
        let status = |duty, limit: &CpuLimiterAffinityLimit, session| {
            blocked_status(duty, limit, &process, 99, Some(session), &guard)
        };
        assert_eq!(status(true, &limit, 1), Some(Shadowed));
        assert_eq!(status(false, &limit, 1), Some(Unavailable));
        limit.selection = CpuSelection::new(
            vec![ProcessorId {
                group: 0,
                number: 0,
            }],
            None,
        )
        .unwrap();
        assert_eq!(status(false, &limit, 2), Some(Unavailable));
        assert_eq!(status(true, &limit, 1), Some(Shadowed));
        assert_eq!(status(false, &limit, 1), None);
    }

    #[test]
    fn lost_sample_only_starts_cooldown_for_a_confirmed_limit() {
        use CpuLimiterAffinityStatus::{CoolingDown, Qualifying};
        let start = Instant::now();
        let mut p = ObservedProcess::new(&CpuLimiterAffinityLimit::default());
        p.observe(sample(start, 1, 0), 8);
        assert_eq!(
            p.missing_sample(false, || panic!("no deadline needed")),
            Qualifying
        );
        assert!(p.previous_sample.is_none());
        p.observe(sample(start, 1, 0), 8);
        p.observe(sample(start, 2, 30_000_000), 8);
        assert_eq!(
            p.missing_sample(false, || panic!("still qualifying")),
            Qualifying
        );
        let since = start + Duration::from_secs(2);
        p.reconcile(since, since, CpuLimiterAffinityStatus::Active(2));
        assert_eq!(p.missing_sample(true, || since), CoolingDown);
        // A pending restore may still be in the coordinator's confirmed ledger.
        assert_eq!(
            p.missing_sample(true, || start + Duration::from_secs(10)),
            CoolingDown
        );
        assert!(matches!(
            p.observe(sample(start, 21, 0), 8),
            Decision::Wait(CoolingDown)
        ));
        assert!(matches!(
            p.observe(sample(start, 22, 0), 8),
            Decision::Wait(Qualifying)
        ));
    }

    #[test]
    fn rejected_claim_cools_down_from_the_sample_without_starting_a_hold() {
        let start = Instant::now();
        for status in [
            CpuLimiterAffinityStatus::Shadowed,
            CpuLimiterAffinityStatus::Unavailable,
        ] {
            let mut p = ObservedProcess::new(&CpuLimiterAffinityLimit::default());
            let sampled = start + Duration::from_secs(4);
            p.reconcile(start, sampled, status);
            assert_eq!(
                p.missing_sample(false, || start + Duration::from_secs(5)),
                status
            );
            assert!(matches!(
                p.observe(sample(start, 23, 0), 8),
                Decision::Wait(s) if s == status
            ));
            assert_eq!(
                p.missing_sample(false, || start + Duration::from_secs(24)),
                CpuLimiterAffinityStatus::Qualifying
            );
            assert!(matches!(
                p.observe(sample(start, 24, 0), 8),
                Decision::Wait(CpuLimiterAffinityStatus::Qualifying)
            ));
        }
    }
}

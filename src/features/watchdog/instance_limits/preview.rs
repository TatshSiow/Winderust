//! Sample-only intervention simulation. An ordinary incident never supplies grace or eligibility.
use std::{sync::Arc, time::Instant};

use crate::process_values::instance_limits::{
    InstanceLimitsStatus, Preview, PreviewHistory, PreviewOutcome, PreviewTarget, SampleCount,
    MAX_PREVIEW_MEMBERS, MAX_PREVIEW_SECONDS, MAX_SAMPLE_AGE,
};

pub(crate) fn competing_automation(settings: &crate::config::Settings) -> bool {
    settings.keep_running.enabled || settings.instance_balancing.enabled
}

pub(crate) fn start(
    status: &InstanceLimitsStatus,
    index: usize,
    grace_seconds: u64,
    now: Instant,
) -> Option<Preview> {
    let row = status.rows.get(index)?;
    let path = row.path.as_ref()?;
    if !(1..=MAX_PREVIEW_SECONDS).contains(&grace_seconds)
        || crate::config::is_builtin_process_excluded(path)
        || !status.monitoring
        || !status.watcher_active
        || now.checked_duration_since(status.sampled_at?)? > MAX_SAMPLE_AGE
        || !matches!(row.count, SampleCount::Exact(1..))
        || row.maximum == 0
    {
        return None;
    }
    Some(waiting(Arc::new(PreviewTarget {
        rule: row.rule.clone(),
        path: path.clone(),
        maximum: row.maximum,
        grace_seconds,
    })))
}

pub(crate) fn waiting(target: Arc<PreviewTarget>) -> Preview {
    Preview {
        target,
        history: None,
        outcome: PreviewOutcome::Waiting,
    }
}

/// A new pass must independently verify the entire installation. A sorted list
/// compares actual generations, including the members that would be left alone.
pub(crate) fn advance(
    previous: &Preview,
    sample: &InstanceLimitsStatus,
    mut members: Vec<(u32, u64)>,
    foreground: Option<u32>,
    owner_busy: bool,
    now: Instant,
) -> Preview {
    use PreviewOutcome::*;
    let target = &previous.target;
    let stopped = |outcome| Preview {
        target: Arc::clone(target),
        history: None,
        outcome,
    };
    let Some(at) = sample.sampled_at.filter(|at| {
        sample.monitoring
            && sample.watcher_active
            && now
                .checked_duration_since(*at)
                .is_some_and(|age| age <= MAX_SAMPLE_AGE)
    }) else {
        return stopped(Incomplete);
    };
    let mut matching = sample.rows.iter().filter(|row| {
        row.rule == target.rule
            && row.path.as_ref() == Some(&target.path)
            && row.maximum == target.maximum
    });
    let Some(SampleCount::Exact(count)) = matching.next().map(|row| row.count) else {
        return stopped(Incomplete);
    };
    if matching.next().is_some() {
        return stopped(Ambiguous);
    }
    if count as usize > MAX_PREVIEW_MEMBERS {
        return stopped(OverCapacity { count });
    }
    if count as usize != members.len() {
        return stopped(Ambiguous);
    }
    if count <= target.maximum {
        return stopped(Within);
    }
    if owner_busy {
        return stopped(Owner);
    }
    let Some(foreground) = foreground.filter(|id| *id != 0) else {
        return stopped(ForegroundUnavailable);
    };
    members.sort_unstable();
    if members.iter().any(|&(id, time)| id == 0 || time == 0)
        || members.windows(2).any(|pair| pair[0].0 == pair[1].0)
    {
        return stopped(Ambiguous);
    }
    let Some(&(pid, created)) = members.iter().max_by_key(|m| m.1) else {
        return stopped(Incomplete);
    };
    if members
        .iter()
        .any(|&(id, time)| time == created && id != pid)
    {
        return stopped(Ambiguous);
    }
    // No fallback to an older process when the newest member is foreground.
    if pid == foreground {
        return stopped(Foreground);
    }
    let since = previous
        .history
        .as_ref()
        .filter(|history| {
            history.members == members
                && at > history.last
                && at.duration_since(history.last) <= MAX_SAMPLE_AGE
        })
        .map_or(now, |history| history.since);
    // The recheck must *start* after the grace deadline. A slow read cannot finish grace.
    let elapsed_seconds = at.saturating_duration_since(since).as_secs();
    Preview {
        target: Arc::clone(target),
        history: Some(PreviewHistory {
            since,
            last: at,
            members,
        }),
        outcome: if elapsed_seconds >= target.grace_seconds {
            Consider { pid }
        } else {
            Grace { elapsed_seconds }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process_values::instance_limits::{
        Incident, Installation, Notification, DEFAULT_PREVIEW_SECONDS,
    };
    use std::time::Duration;

    fn status(at: Instant) -> InstanceLimitsStatus {
        InstanceLimitsStatus {
            monitoring: true,
            watcher_active: true,
            sampled_at: Some(at),
            rows: vec![Installation {
                rule: "worker.exe".into(),
                path: Some(r"C:\A\worker.exe".into()),
                maximum: 1,
                preview_grace_seconds: DEFAULT_PREVIEW_SECONDS,
                count: SampleCount::Exact(2),
                incident: Incident::Excess,
                notification: Notification::Accepted,
            }],
            ..Default::default()
        }
    }

    #[test]
    fn preview_capacity_clears_grace_without_guessing_a_candidate() {
        use PreviewOutcome::*;
        let now = Instant::now();
        let limit = MAX_PREVIEW_MEMBERS as u32;
        let selected = start(&status(now), 0, 1, now).unwrap();
        let check = |previous: &Preview, seconds, count, duplicate| {
            let at = now + Duration::from_secs(seconds);
            let mut sample = status(at);
            sample.rows[0].count = count;
            if duplicate {
                sample.rows.push(sample.rows[0].clone());
            }
            // Runtime retains only the first 128 identities, even for larger exact counts.
            let capped = (1..=limit).map(|pid| (pid, u64::from(pid))).collect();
            advance(previous, &sample, capped, Some(limit + 2), false, at)
        };
        let full = SampleCount::Exact(limit);
        let ready = check(&check(&selected, 0, full, false), 1, full, false);
        assert_eq!(ready.outcome, Consider { pid: limit });
        let excess = SampleCount::Exact(limit + 1);
        let blocked = check(&ready, 2, excess, false);
        assert_eq!(blocked.outcome, OverCapacity { count: limit + 1 });
        assert!(blocked.history.is_none());
        assert_eq!(check(&ready, 2, excess, true).outcome, Ambiguous);
        assert_eq!(
            check(&ready, 2, SampleCount::AtLeast(limit + 1), false).outcome,
            Incomplete
        );
        let fresh = check(&blocked, 3, full, false);
        assert_eq!(fresh.outcome, Grace { elapsed_seconds: 0 });
        assert_eq!(
            check(&fresh, 4, full, false).outcome,
            Consider { pid: limit }
        );
    }

    #[test]
    fn preview_needs_a_fresh_post_grace_sample_of_every_generation() {
        use PreviewOutcome::*;
        let zero = Instant::now();
        let second = |s| zero + Duration::from_secs(s);
        let accepted = status(zero);
        let selected = start(&accepted, 0, 2, zero).unwrap();
        assert_eq!(selected.target.grace_seconds, 2);
        assert_eq!(
            accepted.rows[0].preview_grace_seconds,
            DEFAULT_PREVIEW_SECONDS
        );
        let first = advance(
            &selected,
            &status(zero),
            vec![(22, 10), (11, 20)],
            Some(50),
            false,
            zero,
        );
        let check = |previous: &Preview, at, finished, members| {
            advance(
                previous,
                &status(second(at)),
                members,
                Some(50),
                false,
                second(finished),
            )
            .outcome
        };
        let stable = || vec![(11, 20), (22, 10)];
        let new_grace = Grace { elapsed_seconds: 0 };
        assert_eq!(first.outcome, new_grace);
        assert_eq!(check(&first, 1, 2, stable()), Grace { elapsed_seconds: 1 });
        assert_eq!(check(&first, 2, 2, stable()), Consider { pid: 11 });
        assert_eq!(check(&first, 2, 2, vec![(11, 20), (22, 12)]), new_grace);
        assert_eq!(check(&first, 2, 2, vec![(11, 20), (11, 12)]), Ambiguous);
        assert_eq!(check(&first, 2, 2, vec![(11, 20), (22, 20)]), Ambiguous);
        assert_eq!(check(&first, 2, 2, vec![(11, 20)]), Ambiguous);
        assert_eq!(check(&first, 4, 4, stable()), new_grace);
        assert_eq!(check(&first, 2, 6, stable()), Incomplete);
        let mut added = status(second(2));
        added.rows[0].count = SampleCount::Exact(3);
        let change = advance(
            &first,
            &added,
            vec![(11, 20), (22, 10), (33, 5)],
            Some(50),
            false,
            second(2),
        );
        assert_eq!(change.outcome, new_grace);
        for (focus, busy, expected) in [
            (None, false, ForegroundUnavailable),
            (Some(11), false, Foreground),
            (Some(50), true, Owner),
        ] {
            let stale = advance(&first, &status(second(2)), stable(), focus, busy, second(2));
            assert_eq!(stale.outcome, expected);
            assert_eq!(check(&stale, 3, 3, stable()), new_grace);
        }
        let mut partial = status(second(2));
        partial.rows[0].count = SampleCount::AtLeast(2);
        let stale = advance(&first, &partial, stable(), Some(50), false, second(2));
        assert_eq!(stale.outcome, Incomplete);
        assert_eq!(check(&stale, 3, 3, stable()), new_grace);
        assert!(start(&partial, 0, 2, second(2)).is_none());
        for grace in [0, MAX_PREVIEW_SECONDS + 1] {
            assert!(start(&status(zero), 0, grace, zero).is_none());
        }
        let mut guarded = status(zero);
        guarded.rows[0].path = Some(r"C:\Windows\csrss.exe".into());
        assert!(start(&guarded, 0, 1, zero).is_none());
    }
}

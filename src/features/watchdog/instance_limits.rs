//! Per-installation qualification, notification eligibility and settings invalidation.
//! Counts carry no process handles or permission to change process state.
pub(crate) mod preview;

use std::{
    path::Path,
    time::{Duration, Instant},
};

use crate::{
    config::{
        ExecutableIdentity, ExecutableSelector, InstanceLimitsRule, InstanceLimitsSettings,
        Settings,
    },
    process_values::instance_limits::{
        CountObservation, Incident, Installation, InstanceLimitsStatus, Notification, PathCounts,
        SampleCount, MAX_SAMPLE_AGE,
    },
};

/// Bound presentation independently of qualification and notification processing.
const MAX_STATUS_ROWS: usize = 128;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InstanceLimitsEvent {
    Excess(usize),
    Recovered(usize),
    Notify(usize),
    Error(usize, String),
}

pub(crate) struct PathEvent {
    pub(crate) event: InstanceLimitsEvent,
    pub(crate) path: String,
    pub(crate) count: u32,
    pub(crate) status_row: Option<usize>,
}

pub(crate) fn instance_limits_required(settings: &Settings) -> bool {
    settings.general.enabled
        && settings.instance_limits.enabled
        && settings
            .instance_limits
            .rules
            .iter()
            .any(|rule| rule.enabled)
}

#[derive(Default)]
pub(crate) struct PendingResets {
    pub(crate) all: bool,
    pub(crate) notification_opt_in: bool,
    pub(crate) notification_paths: Vec<String>,
    pub(crate) paths: Vec<String>,
}

fn notifications_enabled(settings: &Settings) -> bool {
    settings.general.windows_notifications && settings.instance_limits.notify
}

impl PendingResets {
    pub(crate) fn invalidates_sample(&self) -> bool {
        self.all || !self.paths.is_empty()
    }

    pub(crate) fn record(
        &mut self,
        previous: &Settings,
        settings: &Settings,
        identity: &impl ExecutableIdentity,
    ) {
        self.all |= previous.general.enabled != settings.general.enabled
            || previous.instance_limits.enabled != settings.instance_limits.enabled;
        let notify = notifications_enabled(settings);
        self.notification_opt_in |= !notifications_enabled(previous) && notify;
        for (rules, other) in [
            (
                &previous.instance_limits.rules,
                &settings.instance_limits.rules,
            ),
            (
                &settings.instance_limits.rules,
                &previous.instance_limits.rules,
            ),
        ] {
            for rule in rules.iter().filter(|rule| {
                settings.advanced.process_guard.changed_for_selector(
                    &previous.advanced.process_guard,
                    &rule.selector,
                    identity,
                ) || !other.iter().any(|other| rule.same_monitor(other))
            }) {
                if !self.paths.iter().any(|path| path == rule.selector.value()) {
                    self.paths.push(rule.selector.value().to_owned());
                }
            }
        }
        if notify {
            for rule in settings
                .instance_limits
                .rules
                .iter()
                .filter(|rule| rule.enabled && rule.notify)
            {
                if previous
                    .instance_limits
                    .rules
                    .iter()
                    .any(|old| !old.notify && rule.same_monitor(old))
                    && !self
                        .notification_paths
                        .iter()
                        .any(|path| path == rule.selector.value())
                {
                    self.notification_paths
                        .push(rule.selector.value().to_owned());
                }
            }
        }
    }
}

pub(crate) fn enabled_selectors(settings: &InstanceLimitsSettings) -> Vec<&ExecutableSelector> {
    settings
        .rules
        .iter()
        .filter(|rule| rule.enabled)
        .map(|rule| &rule.selector)
        .collect()
}

/// Expand the compact response to the configured order before committing the sample.
pub(crate) fn ordered_counts(
    settings: &InstanceLimitsSettings,
    requested: usize,
    observed: Vec<PathCounts>,
) -> Vec<PathCounts> {
    if observed.len() != requested {
        return vec![
            PathCounts::no_sample(
                "Instance Limits received a mismatched collector result.",
            );
            settings.rules.len()
        ];
    }
    if requested == settings.rules.len() {
        return observed;
    }
    let mut counts = vec![PathCounts::no_sample("The rule is disabled."); settings.rules.len()];
    for ((index, _), count) in settings
        .rules
        .iter()
        .enumerate()
        .filter(|(_, rule)| rule.enabled)
        .zip(observed)
    {
        counts[index] = count;
    }
    counts
}

/// The native collector has already verified exact spellings and assigned
/// overlapping selectors. Only name rules need grouping by observed path.
pub(crate) fn project_counts(
    selector: &ExecutableSelector,
    total: CountObservation,
    paths: impl Iterator<Item = String>,
    identity: &impl ExecutableIdentity,
) -> PathCounts {
    if let Some(path) = selector.exact_path() {
        return PathCounts {
            present: vec![(path.into(), total)],
            absent: CountObservation::Complete(0),
        };
    }
    let absent = match total {
        CountObservation::Complete(_) => CountObservation::Complete(0),
        CountObservation::Incomplete { reason, .. } => CountObservation::Incomplete {
            known_lower_bound: 0,
            reason,
        },
        other => other,
    };
    let mut counts: Vec<(String, u32, bool)> = Vec::new();
    'members: for path in paths {
        let mut uncertain = false;
        for (key, count, partial) in &mut counts {
            match identity.try_same_path(Path::new(key), Path::new(&path)) {
                Some(true) => {
                    *count += 1;
                    continue 'members;
                }
                Some(false) => {}
                None => {
                    *partial = true;
                    uncertain = true;
                }
            }
        }
        counts.push((path, 1, uncertain));
    }
    let present = counts
        .into_iter()
        .map(|(path, count, uncertain)| {
            let observation = match &absent {
                CountObservation::Incomplete { reason, .. } => CountObservation::Incomplete {
                    known_lower_bound: count,
                    reason: reason.clone(),
                },
                _ if uncertain => CountObservation::UnresolvedAliases(count),
                _ => CountObservation::Complete(count),
            };
            (path, observation)
        })
        .collect();
    PathCounts { present, absent }
}

/// Resolve every filesystem-dependent comparison before Runtime accepts the sample.
#[derive(Clone, Copy)]
enum PathSample {
    Absent,
    Uncertain,
    Observed(usize),
    Superseded,
}

pub(crate) struct ResolvedCounts<'a> {
    counts: &'a [PathCounts],
    samples: Vec<Vec<PathSample>>,
}

fn resolve_paths(
    states: &[(String, RuleState)],
    counts: &PathCounts,
    identity: &impl ExecutableIdentity,
) -> Vec<PathSample> {
    // A complete spelling was distinguished from every other group in this pass.
    // Repeating those comparisons could turn known differences into uncertainty.
    let mut samples: Vec<_> = states
        .iter()
        .map(|(key, _)| {
            counts
                .present
                .iter()
                .position(|(path, count)| {
                    key == path && matches!(count, CountObservation::Complete(_))
                })
                .map_or(PathSample::Absent, PathSample::Observed)
        })
        .collect();
    for (index, (path, _)) in counts.present.iter().enumerate() {
        let mut matched = None;
        let mut possible_incident = false;
        for (slot, (key, state)) in states.iter().enumerate() {
            let same = match samples[slot] {
                PathSample::Superseded => continue,
                PathSample::Observed(i) if i == index => Some(true),
                PathSample::Observed(i)
                    if matches!(counts.present[i].1, CountObservation::Complete(_)) =>
                {
                    continue
                }
                _ => identity.try_same_path(Path::new(key), Path::new(path)),
            };
            match same {
                Some(false) => {}
                None => {
                    if state.incident {
                        possible_incident = true;
                        if matches!(samples[slot], PathSample::Absent) {
                            samples[slot] = PathSample::Uncertain;
                        }
                    }
                }
                Some(true)
                    if matches!(samples[slot], PathSample::Observed(i) if i != index)
                        || (key != path
                            && counts.present.iter().any(|(other, _)| key == other)) =>
                {
                    // A retry cannot combine two groups that projection kept separate.
                    possible_incident |= state.incident;
                }
                Some(true) => {
                    // A fresh match can reunite spellings that were previously separate.
                    // Retain the original notification reservation exactly once.
                    let rank = (state.notification_attempted, state.incident, key == path);
                    if let Some((prior, priority)) = matched {
                        if priority >= rank {
                            samples[slot] = PathSample::Superseded;
                            continue;
                        }
                        samples[prior] = PathSample::Superseded;
                    }
                    matched = Some((slot, rank));
                }
            }
        }
        match matched {
            Some((slot, _)) if !possible_incident || states[slot].1.incident => {
                samples[slot] = PathSample::Observed(index);
            }
            None if !possible_incident => samples.push(PathSample::Observed(index)),
            _ => {}
        }
    }
    samples
}

#[derive(Default)]
struct RuleState {
    sampled_at: Option<Instant>,
    excess_since: Option<Instant>,
    notification_since: Option<Instant>,
    recovery_since: Option<Instant>,
    incident: bool,
    notification_attempted: bool,
    notification_result: Option<bool>,
    last_error: Option<String>,
}

#[derive(Default)]
pub(crate) struct InstanceLimitsPolicy {
    enabled: bool,
    settings: InstanceLimitsSettings,
    rules: Vec<Vec<(String, RuleState)>>,
}

impl InstanceLimitsPolicy {
    pub(crate) fn apply_settings(&mut self, settings: &Settings, resets: &PendingResets) {
        if resets.all {
            self.sync(&settings.instance_limits, false);
        } else {
            self.reset_paths(&resets.paths);
        }
        if notifications_enabled(settings) {
            if resets.notification_opt_in {
                self.requalify_notifications();
            }
            if !resets.notification_paths.is_empty() {
                self.requalify_rule_notifications(&resets.notification_paths);
            }
        }
        self.sync(&settings.instance_limits, settings.general.enabled);
    }

    pub(crate) fn sync(&mut self, settings: &InstanceLimitsSettings, master_enabled: bool) {
        let enabled = master_enabled && settings.enabled;
        if enabled == self.enabled && settings == &self.settings {
            return;
        }
        if settings.notify && !self.settings.notify {
            self.requalify_notifications();
        }
        let mut previous: Vec<_> = self
            .settings
            .rules
            .iter()
            .zip(std::mem::take(&mut self.rules))
            .collect();
        self.rules = settings
            .rules
            .iter()
            .map(|rule| {
                if enabled && self.enabled {
                    if let Some(index) = previous
                        .iter()
                        .position(|(previous_rule, _)| previous_rule.same_monitor(rule))
                    {
                        let (previous_rule, mut state) = previous.swap_remove(index);
                        if rule.notify && !previous_rule.notify {
                            state
                                .iter_mut()
                                .for_each(|(_, state)| state.notification_since = None);
                        }
                        return state;
                    }
                }
                Vec::new()
            })
            .collect();
        self.enabled = enabled;
        self.settings = settings.clone();
    }

    fn requalify_notifications(&mut self) {
        for (_, state) in self.rules.iter_mut().flatten() {
            if !state.notification_attempted {
                state.excess_since = None;
                state.notification_since = None;
            }
        }
    }

    fn requalify_rule_notifications(&mut self, paths: &[String]) {
        for (rule, state) in self.settings.rules.iter().zip(&mut self.rules) {
            if paths.iter().any(|path| path == rule.selector.value()) {
                state
                    .iter_mut()
                    .for_each(|(_, state)| state.notification_since = None);
            }
        }
    }

    pub(crate) fn invalidate(&mut self) {
        for (_, state) in self.rules.iter_mut().flatten() {
            state.sampled_at = None;
            state.excess_since = None;
            state.notification_since = None;
            state.recovery_since = None;
        }
    }

    fn reset_paths(&mut self, paths: &[String]) {
        for (rule, state) in self.settings.rules.iter().zip(&mut self.rules) {
            if paths.iter().any(|path| path == rule.selector.value()) {
                state.clear();
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn observe(
        &mut self,
        counts: &[CountObservation],
        now: Instant,
    ) -> Vec<InstanceLimitsEvent> {
        let counts: Vec<_> = self
            .settings
            .rules
            .iter()
            .zip(counts)
            .map(|(rule, count)| PathCounts {
                present: vec![(rule.selector.value().into(), count.clone())],
                absent: CountObservation::Complete(0),
            })
            .collect();
        self.observe_groups(&counts, now, true, &crate::config::TestIdentity)
            .into_iter()
            .map(|entry| entry.event)
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn observe_groups(
        &mut self,
        counts: &[PathCounts],
        now: Instant,
        windows_notifications: bool,
        identity: &impl ExecutableIdentity,
    ) -> Vec<PathEvent> {
        let resolved = self.resolve_counts(counts, identity);
        self.commit_counts(resolved, now, windows_notifications, None)
    }

    pub(crate) fn resolve_counts<'a>(
        &self,
        counts: &'a [PathCounts],
        identity: &impl ExecutableIdentity,
    ) -> ResolvedCounts<'a> {
        // Stable complete batches already have a one-to-one order. No alias lookup or
        // temporary routing table is needed for them.
        let aligned = self.rules.iter().zip(counts).all(|(states, counts)| {
            states.len() == counts.present.len()
                && states
                    .iter()
                    .zip(&counts.present)
                    .all(|((key, _), (path, count))| {
                        key == path && matches!(count, CountObservation::Complete(_))
                    })
        });
        let samples = if self.enabled && counts.len() == self.rules.len() && !aligned {
            self.rules
                .iter()
                .zip(counts)
                .map(|(states, counts)| resolve_paths(states, counts, identity))
                .collect()
        } else {
            Vec::new()
        };
        ResolvedCounts { counts, samples }
    }

    pub(crate) fn commit_counts(
        &mut self,
        resolved: ResolvedCounts<'_>,
        now: Instant,
        windows_notifications: bool,
        mut status: Option<&mut InstanceLimitsStatus>,
    ) -> Vec<PathEvent> {
        if !self.enabled {
            return Vec::new();
        }
        let notify = windows_notifications && self.settings.notify;
        let mut events = Vec::new();
        let mismatch = PathCounts::no_sample("Instance Limits received a mismatched rule count.");
        for (index, (rule, states)) in self.settings.rules.iter().zip(&mut self.rules).enumerate() {
            if !rule.enabled {
                continue;
            }
            let counts = if resolved.counts.len() == self.settings.rules.len() {
                &resolved.counts[index]
            } else {
                &mismatch
            };
            let samples = resolved
                .samples
                .get(index)
                .map(Vec::as_slice)
                .unwrap_or_default();
            for sample in samples.iter().skip(states.len()) {
                if let PathSample::Observed(i) = *sample {
                    states.push((counts.present[i].0.clone(), RuleState::default()));
                }
            }
            if states.is_empty() && counts.absent != CountObservation::Complete(0) {
                states.push((rule.selector.value().to_owned(), RuleState::default()));
            }
            let mut represented = false;
            let mut slot = 0;
            states.retain_mut(|(path, state)| {
                let sample = if samples.is_empty() && slot < counts.present.len() {
                    PathSample::Observed(slot)
                } else {
                    samples.get(slot).copied().unwrap_or(PathSample::Absent)
                };
                slot += 1;
                let count = match sample {
                    PathSample::Superseded if state.is_fresh(now) => return false,
                    PathSample::Uncertain
                        if matches!(counts.absent, CountObservation::Complete(_)) =>
                    {
                        &CountObservation::UnresolvedAliases(0)
                    }
                    PathSample::Observed(i) => &counts.present[i].1,
                    PathSample::Absent | PathSample::Uncertain | PathSample::Superseded => {
                        &counts.absent
                    }
                };
                let fresh = status.is_some() && state.is_fresh(now);
                let transitions = state.observe(rule, index, notify, count, now);
                let status_row = status.as_deref_mut().and_then(|status| {
                    let recovered = transitions.contains(&InstanceLimitsEvent::Recovered(index));
                    // A departed installation without an open or just-resolved incident
                    // must not obscure the remaining installations with a phantom zero.
                    if !matches!(sample, PathSample::Observed(_)) && !state.incident && !recovered {
                        return None;
                    }
                    represented = true;
                    let installation = match sample {
                        PathSample::Observed(i) if count.lower_bound() > 0 => {
                            Some(counts.present[i].0.as_str())
                        }
                        _ if state.incident || recovered => Some(path.as_str()),
                        _ => None,
                    };
                    let count = (fresh && rule.max_instances > 0).then_some(count);
                    state.report(status, rule, installation, count, notify, recovered)
                });
                events.extend(transitions.into_iter().map(|event| PathEvent {
                    event,
                    path: path.clone(),
                    count: count.lower_bound(),
                    status_row,
                }));
                matches!(sample, PathSample::Observed(_))
                    || state.incident
                    || state.last_error.is_some()
            });
            if let Some(status) = status.as_deref_mut().filter(|_| !represented) {
                RuleState::default().report(
                    status,
                    rule,
                    None,
                    Some(&counts.absent),
                    notify,
                    false,
                );
            }
        }
        events
    }

    /// Called synchronously for a reserved attempt. The path is the policy's own
    /// installation key, not a new filesystem comparison or a new authorization.
    pub(crate) fn record_delivery(&mut self, rule: usize, path: &str, accepted: bool) {
        if let Some((_, state)) = self.rules[rule].iter_mut().find(|(key, _)| key == path) {
            state.notification_result = Some(accepted);
        }
    }
}

impl RuleState {
    fn report(
        &self,
        status: &mut InstanceLimitsStatus,
        rule: &InstanceLimitsRule,
        path: Option<&str>,
        count: Option<&CountObservation>,
        notify: bool,
        recovered: bool,
    ) -> Option<usize> {
        let index = status.rows.len();
        if index == MAX_STATUS_ROWS {
            status.omitted += 1;
            return None;
        }
        let excess = count.is_some_and(|count| count.lower_bound() > rule.max_instances);
        let count = match count {
            Some(CountObservation::Complete(n)) => SampleCount::Exact(*n),
            Some(
                CountObservation::UnresolvedAliases(n)
                | CountObservation::Incomplete {
                    known_lower_bound: n,
                    ..
                },
            ) => SampleCount::AtLeast(*n),
            Some(CountObservation::Conflict) => SampleCount::Conflict,
            Some(CountObservation::Unavailable { .. }) | None => SampleCount::Unavailable,
        };
        let incident = if recovered {
            Incident::Recovered
        } else if self.incident {
            if self.recovery_since.is_some() {
                Incident::Recovering
            } else if excess {
                Incident::Excess
            } else {
                Incident::Unresolved
            }
        } else if self.excess_since.is_some() {
            Incident::Qualifying
        } else if matches!(count, SampleCount::Exact(_)) {
            Incident::Within
        } else {
            Incident::Unknown
        };
        let notification =
            if self.notification_attempted || (recovered && self.notification_result.is_some()) {
                match self.notification_result {
                    Some(true) => Notification::Accepted,
                    Some(false) => Notification::Failed,
                    None => Notification::Attempted,
                }
            } else if !notify || !rule.notify {
                Notification::Off
            } else if self.notification_since.is_some() {
                Notification::Qualifying
            } else {
                Notification::None
            };
        status.rows.push(Installation {
            rule: rule.selector.value().to_owned(),
            path: path.map(str::to_owned),
            maximum: rule.max_instances,
            preview_grace_seconds: rule.preview_grace_seconds,
            count,
            incident,
            notification,
        });
        Some(index)
    }

    fn is_fresh(&self, now: Instant) -> bool {
        self.sampled_at.is_none_or(|previous| now > previous)
    }

    fn observe(
        &mut self,
        rule: &InstanceLimitsRule,
        index: usize,
        notify: bool,
        count: &CountObservation,
        now: Instant,
    ) -> Vec<InstanceLimitsEvent> {
        let mut events = Vec::new();
        if self
            .sampled_at
            .is_some_and(|previous| now.saturating_duration_since(previous) > MAX_SAMPLE_AGE)
        {
            self.excess_since = None;
            self.notification_since = None;
            self.recovery_since = None;
        }
        let fresh = self.is_fresh(now);
        let count = if rule.max_instances == 0 {
            CountObservation::Unavailable {
                reason: "Instance Limits received an invalid zero maximum.".into(),
            }
        } else if !fresh {
            CountObservation::Unavailable {
                reason: "Instance Limits received a duplicate or out-of-order sample.".into(),
            }
        } else {
            count.clone()
        };
        let error = match &count {
            CountObservation::Complete(_) | CountObservation::UnresolvedAliases(_) => None,
            CountObservation::Incomplete { reason, .. }
            | CountObservation::Unavailable { reason } => Some(reason.clone()),
            CountObservation::Conflict => {
                Some("Equivalent executable targets have conflicting Instance Limits rules.".into())
            }
        };
        if error != self.last_error {
            if let Some(error) = &error {
                events.push(InstanceLimitsEvent::Error(index, error.clone()));
            }
            self.last_error = error;
        }
        let excess = count.lower_bound() > rule.max_instances;
        let complete_within_limit =
            matches!(count, CountObservation::Complete(n) if n <= rule.max_instances);
        if fresh {
            self.sampled_at = Some(now);
        }
        if excess {
            self.recovery_since = None;
            if !self.incident && qualifying_sample(&mut self.excess_since, now) {
                self.incident = true;
                self.notification_result = None;
                events.push(InstanceLimitsEvent::Excess(index));
            }
            if notify
                && rule.notify
                && !self.notification_attempted
                && qualifying_sample(&mut self.notification_since, now)
                && self.incident
            {
                self.notification_attempted = true;
                self.notification_result = None;
                events.push(InstanceLimitsEvent::Notify(index));
            }
        } else {
            self.excess_since = None;
            self.notification_since = None;
            if complete_within_limit && self.incident {
                if qualifying_sample(&mut self.recovery_since, now) {
                    self.incident = false;
                    self.notification_attempted = false;
                    self.recovery_since = None;
                    events.push(InstanceLimitsEvent::Recovered(index));
                }
            } else {
                self.recovery_since = None;
            }
        }
        events
    }
}

fn qualifying_sample(since: &mut Option<Instant>, now: Instant) -> bool {
    match *since {
        Some(since) => now.saturating_duration_since(since) >= Duration::from_secs(1),
        None => {
            *since = Some(now);
            false
        }
    }
}

#[cfg(test)]
mod tests;

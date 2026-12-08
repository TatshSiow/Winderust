use std::{
    path::Path,
    time::{Duration, Instant},
};

use crate::{
    config::{InstanceLimitsRule, InstanceLimitsSettings},
    control::instance_limits::{CountObservation, PathCounts},
    foreground::same_executable_path,
};

pub(crate) const MAX_SAMPLE_AGE: Duration = Duration::from_secs(3);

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
}

fn same_path(left: &str, right: &str) -> bool {
    same_executable_path(Path::new(left), Path::new(right))
}

#[derive(Default)]
struct RuleState {
    sampled_at: Option<Instant>,
    excess_since: Option<Instant>,
    notification_since: Option<Instant>,
    recovery_since: Option<Instant>,
    incident: bool,
    notification_attempted: bool,
    last_error: Option<String>,
}

#[derive(Default)]
pub(crate) struct InstanceLimitsManager {
    enabled: bool,
    settings: InstanceLimitsSettings,
    rules: Vec<Vec<(String, RuleState)>>,
}

impl InstanceLimitsManager {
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

    pub(crate) fn requalify_notifications(&mut self) {
        for (_, state) in self.rules.iter_mut().flatten() {
            if !state.notification_attempted {
                state.excess_since = None;
                state.notification_since = None;
            }
        }
    }

    pub(crate) fn requalify_rule_notifications(&mut self, paths: &[String]) {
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

    pub(crate) fn reset_paths(&mut self, paths: &[String]) {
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
        self.observe_groups(&counts, now, true)
            .into_iter()
            .map(|entry| entry.event)
            .collect()
    }

    pub(crate) fn observe_groups(
        &mut self,
        counts: &[PathCounts],
        now: Instant,
        windows_notifications: bool,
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
            let counts = if counts.len() == self.settings.rules.len() {
                &counts[index]
            } else {
                &mismatch
            };
            for (path, _) in &counts.present {
                if !states.iter().any(|(key, _)| same_path(key, path)) {
                    states.push((path.clone(), RuleState::default()));
                }
            }
            if states.is_empty() && counts.absent != CountObservation::Complete(0) {
                states.push((rule.selector.value().to_owned(), RuleState::default()));
            }
            states.retain_mut(|(path, state)| {
                let observed = counts
                    .present
                    .iter()
                    .find(|(key, _)| same_path(key, path))
                    .map(|(_, count)| count);
                let count = observed.unwrap_or(&counts.absent);
                let n = match count {
                    CountObservation::Complete(n) => *n,
                    CountObservation::Incomplete {
                        known_lower_bound, ..
                    } => *known_lower_bound,
                    _ => 0,
                };
                events.extend(
                    state
                        .observe(rule, index, notify, count, now)
                        .into_iter()
                        .map(|event| PathEvent {
                            event,
                            path: path.clone(),
                            count: n,
                        }),
                );
                observed.is_some() || state.incident || state.last_error.is_some()
            });
        }
        events
    }
}

impl RuleState {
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
        let fresh = self.sampled_at.is_none_or(|previous| now > previous);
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
            CountObservation::Complete(_) => None,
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
        let excess = match count {
            CountObservation::Complete(n) => n > rule.max_instances,
            CountObservation::Incomplete {
                known_lower_bound, ..
            } => known_lower_bound > rule.max_instances,
            CountObservation::Unavailable { .. } | CountObservation::Conflict => false,
        };
        let complete_within_limit =
            matches!(count, CountObservation::Complete(n) if n <= rule.max_instances);
        if fresh {
            self.sampled_at = Some(now);
        }
        if excess {
            self.recovery_since = None;
            if !self.incident && qualifying_sample(&mut self.excess_since, now) {
                self.incident = true;
                events.push(InstanceLimitsEvent::Excess(index));
            }
            if notify
                && rule.notify
                && !self.notification_attempted
                && qualifying_sample(&mut self.notification_since, now)
                && self.incident
            {
                self.notification_attempted = true;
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

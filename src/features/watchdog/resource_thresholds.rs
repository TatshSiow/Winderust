//! Resource Thresholds selects candidates and owns continuity, qualification and response intent.
pub(crate) mod actions;

use crate::{
    config::{
        executable_identity::{executable_basename_may_match, path_has_executable_name},
        ExecutableIdentity, ProcessGuardSettings, ResourceThresholdsMetric,
        ResourceThresholdsResource, ResourceThresholdsResponse, ResourceThresholdsSelector,
        ResourceThresholdsSettings,
    },
    process_values::{
        ProcessActionTarget, ProcessCpuSample, ProcessInfo, ProcessResourceSample,
        ResourceThresholdsSnapshot,
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Only exact-path candidates with a known generation may request a verified image.
pub(crate) struct Executables<I> {
    pub(crate) identity: I,
    pub(crate) verified_match: fn(&ProcessInfo, &str) -> bool,
}

pub(crate) struct Readings<'a> {
    pub(crate) samples: &'a BTreeMap<u32, ProcessResourceSample>,
    pub(crate) total_memory: Option<u64>,
    pub(crate) now: Instant,
    pub(crate) own_pid: u32,
}

pub(crate) struct Candidates<'a> {
    matched: Vec<&'a ProcessInfo>,
    gaps: BTreeMap<u32, MemberObservationGap<'a>>,
}

impl<'a> Candidates<'a> {
    pub(crate) fn processes(&self) -> impl Iterator<Item = &'a ProcessInfo> + Clone + '_ {
        self.matched.iter().copied()
    }
}

#[derive(Default)]
struct BatchActivity {
    monitored: bool,
    alerting: bool,
    skipped: bool,
}

pub(crate) struct ResourceThresholdsEvent {
    pub(crate) rule_index: usize,
    pub name: String,
    pub process_count: usize,
    pub process_id: Option<u32>,
    pub targets: Vec<ProcessActionTarget>,
    pub critical: bool,
    pub metric: ResourceThresholdsMetric,
    pub value: f64,
    pub response: ResourceThresholdsResponse,
    pub notify: bool,
}

#[derive(Default)]
struct ThresholdState {
    since: Option<Instant>,
    fired: bool,
}

impl ThresholdState {
    fn observe(&mut self, value: f64, threshold: u64, delay: Duration, now: Instant) -> bool {
        let threshold = threshold as f64;
        if value < threshold {
            self.since = None;
            // A small recovery margin prevents repeated alerts around the threshold.
            if value < threshold * 0.95 {
                self.fired = false;
            }
            return false;
        }
        let since = *self.since.get_or_insert(now);
        if !self.fired && now.saturating_duration_since(since) >= delay {
            self.fired = true;
            true
        } else {
            false
        }
    }
}

#[derive(Default)]
struct ResourceState {
    warning: ThresholdState,
    critical: ThresholdState,
}

impl ResourceState {
    fn interrupt(&mut self) {
        self.warning.since = None;
        self.critical.since = None;
    }
}

type ProcessIdentity = (u32, u64);
type StateKey = (usize, PathBuf);

#[cfg_attr(test, derive(Clone))]
enum MemberObservationGap<'a> {
    UnknownGeneration {
        observed_path: Option<&'a Path>,
    },
    UnknownPath {
        creation_time: u64,
        fallback_path: Option<&'a Path>,
    },
}

#[derive(Default)]
struct AppState {
    members: BTreeMap<ProcessIdentity, Option<ProcessCpuSample>>,
    last_observed: Option<Instant>,
    resources: [ResourceState; 2],
}

impl AppState {
    fn interrupt_observation(&mut self) {
        self.members.values_mut().for_each(|sample| *sample = None);
        self.resources.iter_mut().for_each(ResourceState::interrupt);
    }
}

#[derive(Default)]
pub(crate) struct ResourceThresholdsPolicy {
    settings: ResourceThresholdsSettings,
    states: BTreeMap<StateKey, AppState>,
}

fn selector_basename_matches(
    selector: &ResourceThresholdsSelector,
    process_name: &str,
    identity: &impl ExecutableIdentity,
) -> bool {
    match selector {
        ResourceThresholdsSelector::ExactPath { executable_path } => Path::new(executable_path)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| executable_basename_may_match(process_name, name, identity)),
        ResourceThresholdsSelector::ExactName { executable_name } => {
            identity.same_name(process_name, executable_name)
        }
        ResourceThresholdsSelector::NamePattern {
            executable_name_pattern,
        } => executable_name_pattern.matches(process_name, identity),
    }
}

fn needs_path_observation(
    process: &ProcessInfo,
    settings: &ResourceThresholdsSettings,
    prior_members: &BTreeSet<ProcessIdentity>,
    identity: &impl ExecutableIdentity,
) -> bool {
    // A snapshot PID can still belong to a prior member before its creation time is read.
    let first = (process.id, process.creation_time.unwrap_or(0));
    let last = (process.id, process.creation_time.unwrap_or(u64::MAX));
    prior_members.range(first..=last).next().is_some()
        || settings
            .rules
            .iter()
            .filter(|rule| rule.enabled)
            .any(|rule| selector_basename_matches(&rule.selector, &process.name, identity))
}

fn observed_path_matches_name(
    process: &ProcessInfo,
    executable_name: &str,
    identity: &impl ExecutableIdentity,
) -> bool {
    identity.same_name(&process.name, executable_name)
        && process
            .image_path
            .as_deref()
            .is_some_and(|path| path_has_executable_name(path, executable_name, identity))
}

fn matching_path<'a>(
    selector: &'a ResourceThresholdsSelector,
    process: &'a ProcessInfo,
    executables: &Executables<impl ExecutableIdentity>,
) -> Option<&'a Path> {
    let identity = &executables.identity;
    match selector {
        ResourceThresholdsSelector::ExactPath { executable_path } => {
            let selected_path = Path::new(executable_path);
            let matches = if process.creation_time.is_some() {
                (executables.verified_match)(process, executable_path)
            } else {
                // A cached image can show incomplete coverage, never authorize a target.
                let basename = selected_path.file_name()?.to_str()?;
                process.image_path.as_deref().is_some_and(|path| {
                    path.is_absolute()
                        && executable_basename_may_match(&process.name, basename, identity)
                        && identity.same_path(path, selected_path)
                })
            };
            matches.then_some(selected_path)
        }
        ResourceThresholdsSelector::ExactName { executable_name }
            if observed_path_matches_name(process, executable_name, identity) =>
        {
            process.image_path.as_deref()
        }
        ResourceThresholdsSelector::NamePattern {
            executable_name_pattern,
        } => process.image_path.as_deref().filter(|path| {
            executable_name_pattern.matches(&process.name, identity)
                && path_has_executable_name(path, &process.name, identity)
        }),
        _ => None,
    }
}

fn group_matches<'a>(
    selector: &'a ResourceThresholdsSelector,
    processes: impl IntoIterator<Item = &'a ProcessInfo>,
    executables: &Executables<impl ExecutableIdentity>,
) -> BTreeMap<&'a Path, Vec<&'a ProcessInfo>> {
    let mut groups = BTreeMap::<&Path, Vec<_>>::new();
    for process in processes {
        let Some(path) = matching_path(selector, process, executables) else {
            continue;
        };
        if let Some(group) = groups.get_mut(path) {
            group.push(process);
        } else if let Some((_, group)) = groups
            .iter_mut()
            .find(|(observed_path, _)| executables.identity.same_path(observed_path, path))
        {
            group.push(process);
        } else {
            groups.insert(path, vec![process]);
        }
    }
    groups
}

pub(crate) struct ObservationPlan<'a> {
    settings: &'a ResourceThresholdsSettings,
    guard: &'a ProcessGuardSettings,
    prior_members: BTreeSet<ProcessIdentity>,
    track_gaps: bool,
}

impl<'a> ObservationPlan<'a> {
    pub(crate) fn needs_path(
        &self,
        process: &ProcessInfo,
        identity: &impl ExecutableIdentity,
    ) -> bool {
        !self.guard.excludes(&process.name)
            && needs_path_observation(process, self.settings, &self.prior_members, identity)
    }

    pub(crate) fn select(
        &self,
        processes: &'a [ProcessInfo],
        is_helper: fn(u32) -> bool,
        executables: &Executables<impl ExecutableIdentity>,
    ) -> Candidates<'a> {
        let settings = self.settings;
        let guard = self.guard;
        let mut gaps = BTreeMap::new();
        let matched: Vec<_> = processes
            .iter()
            .filter(|process| !guard.excludes(&process.name) && !is_helper(process.id))
            .filter(|process| {
                let path = settings
                    .rules
                    .iter()
                    .filter(|rule| rule.enabled)
                    .find_map(|rule| matching_path(&rule.selector, process, executables));
                if self.track_gaps && process.is_critical != Some(true) {
                    let gap = match (process.creation_time, process.image_path.as_deref()) {
                        (None, observed_path) => {
                            Some(MemberObservationGap::UnknownGeneration { observed_path })
                        }
                        (Some(creation_time), None) => Some(MemberObservationGap::UnknownPath {
                            creation_time,
                            fallback_path: path,
                        }),
                        (Some(_), Some(_)) => None,
                    };
                    if let Some(gap) = gap {
                        gaps.insert(process.id, gap);
                    }
                }
                path.is_some()
            })
            .collect();

        Candidates { matched, gaps }
    }
}

impl ResourceThresholdsPolicy {
    pub(crate) fn reset_incidents(&mut self) {
        self.states.clear();
    }

    pub(crate) fn interrupt_observations(&mut self) {
        for state in self.states.values_mut() {
            state.interrupt_observation();
        }
    }

    pub(crate) fn withdraw_guarded(&mut self, names: &BTreeSet<&str>) {
        if !names.is_empty() {
            self.states.retain(|(_, path), _| {
                path.to_str()
                    .and_then(crate::config::builtin_process_name)
                    .is_none_or(|name| !names.contains(name))
            });
        }
    }

    pub(crate) fn prepare<'a>(
        &mut self,
        settings: &'a ResourceThresholdsSettings,
        guard: &'a ProcessGuardSettings,
        enabled: bool,
    ) -> Result<ObservationPlan<'a>, ResourceThresholdsSnapshot> {
        if !enabled || !settings.enabled {
            self.states.clear();
            return Err(ResourceThresholdsSnapshot::default());
        }
        if let Err(error) = settings.validate() {
            self.states.clear();
            return Err(ResourceThresholdsSnapshot {
                last_error: Some(error),
                ..Default::default()
            });
        }
        self.states
            .retain(|(_, path), _| path.to_str().is_none_or(|path| !guard.excludes(path)));
        let prior_members = self
            .states
            .values()
            .flat_map(|state| state.members.keys().copied())
            .collect();

        Ok(ObservationPlan {
            settings,
            guard,
            prior_members,
            track_gaps: !self.states.is_empty(),
        })
    }

    pub(crate) fn unavailable(
        &mut self,
        settings: &ResourceThresholdsSettings,
        error: String,
    ) -> ResourceThresholdsSnapshot {
        self.note_settings(settings);
        self.interrupt_observations();
        ResourceThresholdsSnapshot {
            last_error: Some(error),
            ..Default::default()
        }
    }

    fn note_settings(&mut self, settings: &ResourceThresholdsSettings) {
        if !self.settings.same_monitoring_policy(settings) {
            self.states.clear();
            self.settings.clone_from(settings);
        }
    }

    pub(crate) fn evaluate_catalog(
        &mut self,
        settings: &ResourceThresholdsSettings,
        candidates: Candidates<'_>,
        readings: Readings<'_>,
        executables: &Executables<impl ExecutableIdentity>,
        mut cpu_usage: impl FnMut(ProcessCpuSample, ProcessCpuSample) -> Option<f32>,
    ) -> (ResourceThresholdsSnapshot, Vec<ResourceThresholdsEvent>) {
        let Candidates { matched, mut gaps } = candidates;
        let Readings {
            samples,
            total_memory,
            now,
            own_pid,
        } = readings;
        // Treat fallback evidence as current only when this pass also sampled
        // the exact process generation.
        for (&pid, gap) in &mut gaps {
            if let MemberObservationGap::UnknownPath {
                creation_time,
                fallback_path,
            } = gap
            {
                *fallback_path = fallback_path.filter(|_| {
                    samples
                        .get(&pid)
                        .is_some_and(|sample| sample.creation_time == *creation_time)
                });
            }
        }
        self.note_settings(settings);
        let mut states = BTreeMap::new();
        let mut snapshot = ResourceThresholdsSnapshot {
            observation_known: true,
            ..Default::default()
        };
        // Count each process once per metric even if several rules match it.
        let mut activity = BTreeMap::<u32, BatchActivity>::new();
        let mut events = Vec::new();
        let delay = Duration::from_secs(settings.sustained_seconds);
        let unresolved_on_path =
            |&(pid, previous_generation): &ProcessIdentity, path: &Path| match gaps.get(&pid) {
                Some(MemberObservationGap::UnknownGeneration { observed_path }) => observed_path
                    .is_none_or(|observed| executables.identity.same_path(observed, path)),
                Some(MemberObservationGap::UnknownPath {
                    creation_time,
                    fallback_path,
                }) => {
                    *creation_time == previous_generation
                        && fallback_path
                            .is_none_or(|resolved| executables.identity.same_path(resolved, path))
                }
                None => false,
            };
        let groups = settings
            .rules
            .iter()
            .enumerate()
            .filter(|(_, rule)| rule.enabled)
            .flat_map(|(index, rule)| {
                group_matches(&rule.selector, matched.iter().copied(), executables)
                    .into_iter()
                    .map(move |(path, group)| ((index, path.to_owned()), rule, group))
            });
        for (key, rule, group) in groups {
            let mut matched = Vec::new();
            let mut members = BTreeMap::new();
            let mut complete = true;
            for process in group {
                if process.is_critical == Some(true) || process.id == own_pid {
                    activity.entry(process.id).or_default().skipped = true;
                    continue;
                }
                let sample = samples.get(&process.id).filter(|sample| {
                    process.is_critical == Some(false)
                        && Some(sample.creation_time) == process.creation_time
                });
                if let Some(creation_time) = process.creation_time {
                    members.insert((process.id, creation_time), sample.map(|sample| sample.cpu));
                }
                let Some(sample) = sample else {
                    complete = false;
                    activity.entry(process.id).or_default().skipped = true;
                    continue;
                };
                matched.push((process, sample));
            }
            let mut state = self
                .states
                .remove(&key)
                .or_else(|| {
                    let previous = self
                        .states
                        .range((key.0, PathBuf::new())..)
                        .take_while(|((index, _), _)| *index == key.0)
                        .find(|((_, path), _)| executables.identity.same_path(path, &key.1))
                        .map(|(key, _)| key.clone())?;
                    self.states.remove(&previous)
                })
                .unwrap_or_default();
            // An unreadable row can still be a prior member. Keep its incident state
            // without using the old identity or CPU sample to qualify or target it.
            for &identity in state
                .members
                .keys()
                .filter(|identity| unresolved_on_path(identity, &key.1))
            {
                if let std::collections::btree_map::Entry::Vacant(member) = members.entry(identity)
                {
                    member.insert(None);
                    activity.entry(identity.0).or_default().skipped = true;
                    complete = false;
                }
            }
            if members.is_empty() {
                continue;
            }
            if !members
                .keys()
                .any(|identity| state.members.contains_key(identity))
            {
                // A restarted app cannot inherit the previous app's sustained interval.
                state = AppState::default();
            } else if state
                .last_observed
                .is_some_and(|last| now.saturating_duration_since(last) > Duration::from_secs(3))
            {
                state.interrupt_observation();
            }
            // Catalog identity preserves the incident when a member's CPU baseline is unavailable.
            let previous_members = std::mem::replace(&mut state.members, members);
            state.last_observed = Some(now);
            let Some((first, _)) = matched.first().filter(|_| complete) else {
                for thresholds in &mut state.resources {
                    thresholds.interrupt();
                }
                for (process, _) in matched {
                    activity.entry(process.id).or_default().skipped = true;
                }
                states.insert(key, state);
                continue;
            };
            let mut alerting = false;
            let mut skipped = false;
            for (resource, thresholds) in ResourceThresholdsResource::ALL
                .into_iter()
                .zip(&mut state.resources)
            {
                let monitor = rule.monitor(resource);
                if !monitor.enabled {
                    continue;
                }
                let metric = rule.metric(resource);
                // Every member needs a valid sample; never evaluate a partial app total.
                let value = combined_metric_value(
                    metric,
                    &matched,
                    |process, sample| {
                        let previous = previous_members
                            .get(&(process.id, sample.creation_time))
                            .copied()
                            .flatten()?;
                        cpu_usage(previous, sample.cpu)
                    },
                    total_memory,
                );
                if let Some(value) = value.filter(|value| value.is_finite() && *value >= 0.0) {
                    let value = if metric == ResourceThresholdsMetric::CpuPercent {
                        value.min(100.0)
                    } else {
                        value
                    };
                    let critical = rule.responds_to(resource, monitor.critical.action)
                        && thresholds.critical.observe(
                            value,
                            monitor.critical.threshold,
                            delay,
                            now,
                        );
                    let warning_enabled = rule.responds_to(resource, monitor.warning.action);
                    let warning = warning_enabled
                        && thresholds
                            .warning
                            .observe(value, monitor.warning.threshold, delay, now);
                    if critical || warning {
                        if critical && warning_enabled {
                            thresholds.warning.fired = true;
                        }
                        let response = if critical {
                            &monitor.critical
                        } else {
                            &monitor.warning
                        };
                        let targets = if response.action.mutates_process() {
                            matched
                                .iter()
                                .map(|(process, sample)| ProcessActionTarget {
                                    id: process.id,
                                    name: process.name.clone(),
                                    executable_path: key.1.clone(),
                                    creation_time: sample.creation_time,
                                    session_id: process.session_id,
                                    is_service_account: process.is_service_account,
                                })
                                .collect()
                        } else {
                            Vec::new()
                        };
                        events.push(ResourceThresholdsEvent {
                            rule_index: key.0,
                            name: if rule.selector.exact_path().is_some() {
                                first.name.clone()
                            } else {
                                key.1.display().to_string()
                            },
                            process_count: matched.len(),
                            process_id: (matched.len() == 1).then_some(first.id),
                            targets,
                            critical,
                            metric,
                            value,
                            notify: settings.notify && rule.notify,
                            response: response.clone(),
                        });
                    }
                    alerting |= thresholds.warning.fired || thresholds.critical.fired;
                } else {
                    thresholds.interrupt();
                    skipped = true;
                }
            }
            for (process, _) in matched {
                let row = activity.entry(process.id).or_default();
                row.monitored = true;
                row.alerting |= alerting;
                row.skipped |= skipped;
            }
            states.insert(key, state);
        }
        // The whole group may be unreadable. Retain possible prior members until
        // the census distinguishes them from an exit or a reused PID.
        for (key, mut state) in std::mem::take(&mut self.states) {
            state
                .members
                .retain(|identity, _| unresolved_on_path(identity, &key.1));
            if !state.members.is_empty() {
                state.interrupt_observation();
                for &(pid, _) in state.members.keys() {
                    activity.entry(pid).or_default().skipped = true;
                }
                states.insert(key, state);
            }
        }
        for row in activity.into_values() {
            snapshot.monitored_processes += usize::from(row.monitored);
            snapshot.alerting_processes += usize::from(row.alerting);
            snapshot.skipped_processes += usize::from(row.skipped);
        }
        self.states = states;
        (snapshot, events)
    }
}

pub(crate) fn needs_working_sets(settings: &ResourceThresholdsSettings) -> bool {
    settings
        .rules
        .iter()
        .any(|rule| rule.enabled && rule.memory.enabled)
}

pub(crate) fn needs_physical_memory(
    settings: &ResourceThresholdsSettings,
    samples: &BTreeMap<u32, ProcessResourceSample>,
) -> bool {
    !samples.is_empty()
        && settings.rules.iter().any(|rule| {
            rule.enabled
                && rule.memory.enabled
                && rule.metric(ResourceThresholdsResource::Memory)
                    == ResourceThresholdsMetric::MemoryPercent
        })
}

fn combined_metric_value(
    metric: ResourceThresholdsMetric,
    members: &[(&ProcessInfo, &ProcessResourceSample)],
    mut cpu_usage: impl FnMut(&ProcessInfo, &ProcessResourceSample) -> Option<f32>,
    total_memory: Option<u64>,
) -> Option<f64> {
    match metric {
        ResourceThresholdsMetric::CpuPercent => {
            members.iter().try_fold(0.0, |total, (process, sample)| {
                Some(total + f64::from(cpu_usage(process, sample)?))
            })
        }
        ResourceThresholdsMetric::MemoryPercent | ResourceThresholdsMetric::MemoryMb => {
            let bytes = members.iter().try_fold(0_u64, |total, (_, sample)| {
                total.checked_add(sample.working_set_bytes?)
            })? as f64;
            if metric == ResourceThresholdsMetric::MemoryMb {
                Some(bytes / 1_000_000.0)
            } else {
                total_memory
                    .filter(|total| *total > 0)
                    .map(|total| bytes / total as f64 * 100.0)
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;

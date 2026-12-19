//! Resource Thresholds selects candidates and owns continuity, qualification and response intent.
pub(crate) mod actions;

use crate::{
    config::{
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
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Only exact-path candidates with a known generation may request a verified image.
pub(crate) struct Executables<I> {
    pub(crate) identity: I,
    pub(crate) verified_path: fn(&ProcessInfo) -> Option<Cow<'_, Path>>,
}

pub(crate) struct Readings<'a> {
    pub(crate) samples: &'a BTreeMap<u32, ProcessResourceSample>,
    pub(crate) total_memory: Option<u64>,
    pub(crate) now: Instant,
}

#[derive(Default)]
pub(crate) struct Candidates<'a> {
    skipped: Vec<u32>,
    matched: Vec<&'a ProcessInfo>,
    groups: Groups<'a>,
    gaps: Gaps<'a>,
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

struct Gap<'a> {
    generation: Option<u64>,
    observed: Option<&'a Path>,
    fallback: Option<&'a Path>,
}

impl Gap<'_> {
    fn unknown(row: &ProcessInfo) -> Self {
        Self {
            generation: row.creation_time,
            observed: None,
            fallback: None,
        }
    }
}

type Gaps<'a> = BTreeMap<(usize, u32), Gap<'a>>;

fn unresolved(
    gaps: &Gaps<'_>,
    key: &StateKey,
    &(pid, generation): &ProcessIdentity,
    samples: &BTreeMap<u32, ProcessResourceSample>,
    identity: &impl ExecutableIdentity,
) -> bool {
    let Some(gap) = gaps.get(&(key.0, pid)) else {
        return false;
    };
    if gap.generation.is_some_and(|current| current != generation) {
        return false;
    }
    // A different exact rule's fallback can dismiss a prior name-rule
    // member only with a current sample for the same process generation.
    let path = gap.observed.or_else(|| {
        gap.fallback.filter(|_| {
            samples
                .get(&pid)
                .is_some_and(|sample| sample.creation_time == generation)
        })
    });
    path.is_none_or(|actual| identity.try_same_path(actual, &key.1) != Some(false))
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

fn possible_member(process: &ProcessInfo, prior_members: &BTreeSet<ProcessIdentity>) -> bool {
    let first = (process.id, process.creation_time.unwrap_or(0));
    let last = (process.id, process.creation_time.unwrap_or(u64::MAX));
    prior_members.range(first..=last).next().is_some()
}

fn needs_path_observation(
    process: &ProcessInfo,
    settings: &ResourceThresholdsSettings,
    prior_members: &BTreeSet<ProcessIdentity>,
    identity: &impl ExecutableIdentity,
) -> bool {
    possible_member(process, prior_members)
        || settings
            .rules
            .iter()
            .filter(|rule| rule.enabled)
            .any(|rule| rule.selector.try_basename_match(&process.name, identity) != Some(false))
}

/// A row can be unresolved for one selector and confirmed for another.
enum Membership<'a> {
    Confirmed(&'a Path),
    Different,
    Unknown,
}

fn membership<'a>(
    selector: &'a ResourceThresholdsSelector,
    row: &'a ProcessInfo,
    reads: &Executables<impl ExecutableIdentity>,
    fallback: &mut Option<Option<Cow<'a, Path>>>,
) -> Membership<'a> {
    let identity = &reads.identity;
    match selector.try_basename_match(&row.name, identity) {
        Some(false) => return Membership::Different,
        None => return Membership::Unknown,
        Some(true) => {}
    }
    let cached = row.image_path.as_deref();
    let (path, matches) = if let Some(selected) = selector.exact_path() {
        let actual = match cached {
            Some(path) => Some(path),
            None if row.creation_time.is_some() => fallback
                .get_or_insert_with(|| (reads.verified_path)(row))
                .as_deref(),
            None => None,
        };
        let Some(actual) = actual.filter(|p| p.is_absolute()) else {
            return Membership::Unknown;
        };
        let path = Path::new(selected);
        (path, identity.try_same_path(actual, path))
    } else {
        // Name and pattern rules require the image observed in the catalog.
        let Some(path) = cached.filter(|p| p.is_absolute()) else {
            return Membership::Unknown;
        };
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return Membership::Unknown;
        };
        let expected = match selector {
            ResourceThresholdsSelector::ExactName { executable_name } => executable_name,
            _ => &row.name,
        };
        (path, identity.try_same_name(name, expected))
    };
    match matches {
        Some(true) => Membership::Confirmed(path),
        Some(false) => Membership::Different,
        None => Membership::Unknown,
    }
}

#[derive(Default)]
struct Group<'a> {
    rows: Vec<&'a ProcessInfo>,
    incomplete: bool,
}

type Groups<'a> = BTreeMap<(usize, &'a Path), Group<'a>>;

/// Distinct spellings may identify one installation. A failed comparison
/// cannot justify acting on either partial total.
fn record_group<'a>(
    groups: &mut Groups<'a>,
    index: usize,
    path: &'a Path,
    identity: &impl ExecutableIdentity,
    member: Option<&'a ProcessInfo>,
) {
    let mut key = (index, path);
    let group = if let Some(group) = groups.get_mut(&key) {
        group
    } else {
        let mut incomplete = false;
        for (&other, group) in groups
            .range_mut((index, Path::new(""))..)
            .take_while(|((rule, _), _)| *rule == index)
        {
            match identity.try_same_path(other.1, path) {
                Some(true) => {
                    key = other;
                    break;
                }
                Some(false) => {}
                None => {
                    group.incomplete = true;
                    incomplete = true;
                }
            }
        }
        let group = groups.entry(key).or_default();
        group.incomplete |= incomplete;
        group
    };
    if let Some(process) = member {
        group.rows.push(process);
    } else {
        group.incomplete = true;
    }
}

pub(crate) struct ObservationPlan<'a> {
    settings: &'a ResourceThresholdsSettings,
    guard: &'a ProcessGuardSettings,
    prior_members: BTreeSet<ProcessIdentity>,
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
        own_pid: u32,
        is_helper: fn(u32) -> bool,
        executables: &Executables<impl ExecutableIdentity>,
    ) -> Candidates<'a> {
        let mut candidates = Candidates::default();
        for process in processes
            .iter()
            .filter(|p| !self.guard.excludes(&p.name) && !is_helper(p.id))
        {
            let mut fallback = None;
            let mut confirmed_fallback = None;
            let mut selected = false;
            let excluded = process.id == own_pid || process.is_critical == Some(true);
            for (index, rule) in self
                .settings
                .rules
                .iter()
                .enumerate()
                .filter(|(_, r)| r.enabled)
            {
                let matched = membership(&rule.selector, process, executables, &mut fallback);
                if excluded {
                    if matches!(matched, Membership::Confirmed(_)) {
                        candidates.skipped.push(process.id);
                        break;
                    }
                    continue;
                }
                match matched {
                    Membership::Different => continue,
                    Membership::Confirmed(path) => {
                        record_group(
                            &mut candidates.groups,
                            index,
                            path,
                            &executables.identity,
                            Some(process),
                        );
                        selected = true;
                        if process.image_path.is_none() {
                            confirmed_fallback.get_or_insert(path);
                        }
                    }
                    Membership::Unknown => {
                        let selected_path = rule.selector.exact_path().map(Path::new);
                        if let Some(path) = selected_path.or(process.image_path.as_deref()) {
                            record_group(
                                &mut candidates.groups,
                                index,
                                path,
                                &executables.identity,
                                None,
                            );
                            candidates
                                .gaps
                                .insert((index, process.id), Gap::unknown(process));
                        }
                    }
                }
            }
            if selected {
                candidates.matched.push(process);
            }
            // An opaque snapshot can still be a member even if the basename changed.
            // Only generation-matched samples let a fallback dismiss prior membership.
            if !excluded
                && (process.creation_time.is_none() || process.image_path.is_none())
                && possible_member(process, &self.prior_members)
            {
                for (index, _) in self
                    .settings
                    .rules
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.enabled)
                {
                    candidates.gaps.entry((index, process.id)).or_insert(Gap {
                        generation: process.creation_time,
                        observed: process.image_path.as_deref(),
                        fallback: confirmed_fallback,
                    });
                }
            }
        }
        candidates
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
        let Candidates {
            mut groups,
            mut gaps,
            skipped,
            ..
        } = candidates;
        let Readings {
            samples,
            total_memory,
            now,
        } = readings;
        self.note_settings(settings);
        let mut states = BTreeMap::new();
        let mut snapshot = ResourceThresholdsSnapshot {
            observation_known: true,
            ..Default::default()
        };
        // Count each process once per metric even if several rules match it.
        let mut activity = BTreeMap::<u32, BatchActivity>::new();
        for pid in skipped {
            activity.entry(pid).or_default().skipped = true;
        }
        // Defer both sides of an unresolved alias before consuming any state.
        // Otherwise a different catalog or path order could move a fired latch
        // to a new installation or start a second incident at the same path.
        groups.retain(|&(index, _), group| {
            if group.incomplete {
                for process in &group.rows {
                    gaps.insert((index, process.id), Gap::unknown(process));
                    activity.entry(process.id).or_default().skipped = true;
                }
            }
            !group.incomplete
        });
        let mut events = Vec::new();
        let delay = Duration::from_secs(settings.sustained_seconds);
        for ((index, path), group) in groups {
            let rule = &settings.rules[index];
            let key = (index, path.to_owned());
            let mut matched = Vec::new();
            let mut members = BTreeMap::new();
            let mut complete = true;
            for process in group.rows {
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
            let mut state = if let Some(state) = self.states.remove(&key) {
                state
            } else {
                let mut prior = None;
                let mut ambiguous = false;
                for (old, _) in self
                    .states
                    .range((key.0, PathBuf::new())..)
                    .take_while(|((i, _), _)| *i == key.0)
                {
                    match executables.identity.try_same_path(&old.1, &key.1) {
                        Some(true) => {
                            prior = Some(old.clone());
                            break;
                        }
                        Some(false) => {}
                        None => ambiguous = true,
                    }
                }
                if ambiguous && prior.is_none() {
                    // Leave a fired incident under its prior spelling until
                    // the installation can be distinguished again.
                    for &(pid, creation) in members.keys() {
                        gaps.insert(
                            (key.0, pid),
                            Gap {
                                generation: Some(creation),
                                observed: None,
                                fallback: None,
                            },
                        );
                        activity.entry(pid).or_default().skipped = true;
                    }
                    continue;
                }
                prior
                    .and_then(|previous| self.states.remove(&previous))
                    .unwrap_or_default()
            };
            // An unreadable row can still be a prior member. Keep its incident state
            // without using the old identity or CPU sample to qualify or target it.
            if !gaps.is_empty() {
                for &identity in state.members.keys() {
                    let std::collections::btree_map::Entry::Vacant(member) =
                        members.entry(identity)
                    else {
                        continue;
                    };
                    if unresolved(&gaps, &key, &identity, samples, &executables.identity) {
                        member.insert(None);
                        activity.entry(identity.0).or_default().skipped = true;
                        complete = false;
                    }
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
            state.members.retain(|identity, _| {
                unresolved(&gaps, &key, identity, samples, &executables.identity)
            });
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

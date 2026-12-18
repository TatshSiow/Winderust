//! Rule eligibility, interrupted coverage and temporary Sleep Prevention claims.
//! The controller reports which requests Windows accepted after each transition.
use crate::{
    config::{
        executable_identity::path_has_executable_name, ExecutableIdentity, ExecutableSelector,
        ProcessGuardSettings, Settings, SleepPreventionSettings,
    },
    process_values::{
        sleep_prevention::{
            SleepPreventionMode, SleepPreventionRequests, SleepPreventionSnapshot,
            TemporarySleepPrevention, TemporarySleepPreventionDuration,
            TemporarySleepPreventionTimers,
        },
        ProcessInfo,
    },
    runtime::observations::ExecutableObservations,
};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

type AppIdentity = (u32, u64);

pub(crate) struct ProcessContext {
    pub(crate) own_pid: u32,
    pub(crate) current_session: Option<u32>,
    pub(crate) allow_cross_session: bool,
    pub(crate) is_helper: fn(u32) -> bool,
}

pub(crate) enum ObservationPlan {
    Inactive { enabled: bool },
    WatcherUnavailable,
    MatchApps,
}

const TIMERS: [TemporarySleepPrevention; 2] = [
    TemporarySleepPrevention::KeepAwake,
    TemporarySleepPrevention::KeepDisplayOn,
];

#[derive(Default)]
pub(crate) struct SleepPreventionPolicy {
    matches: Matches,
    suppressed: BTreeMap<AppIdentity, String>,
    suppress_next_observation: bool,
    rearmed_targets: Vec<ExecutableSelector>,
    configuration: Option<(bool, SleepPreventionSettings, ProcessGuardSettings)>,
    temporary: TemporarySleepPreventionTimers,
    rule_requests: SleepPreventionRequests,
}

#[derive(Default)]
struct Matches {
    apps: BTreeMap<AppIdentity, MatchedApp>,
    rules: usize,
    known: bool,
}

struct MatchedApp {
    path: String,
    display: bool,
    in_current_session: bool,
    suspended: bool,
}

impl SleepPreventionPolicy {
    pub(crate) fn set_temporary(
        &mut self,
        kind: TemporarySleepPrevention,
        duration: Option<TemporarySleepPreventionDuration>,
        now: Instant,
    ) {
        self.temporary
            .set(kind, duration.map(|duration| now + duration.duration()));
    }

    pub(crate) fn temporary_wait(&self, now: Instant) -> Option<Duration> {
        TIMERS
            .into_iter()
            .filter_map(|kind| self.temporary.until(kind))
            .min()
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    pub(crate) fn end_temporary_if_due(&mut self, now: Instant, permitted: bool) -> bool {
        let previous = self.temporary;
        for kind in TIMERS {
            if self
                .temporary
                .until(kind)
                .is_some_and(|expiry| !permitted || now >= expiry)
            {
                self.temporary.set(kind, None);
            }
        }
        self.temporary != previous
    }

    pub(crate) fn cancel_temporary(&mut self) {
        self.temporary = TemporarySleepPreventionTimers::default();
    }

    pub(crate) fn interrupted(&self, suspend_resume: bool, watcher_changed: bool) -> bool {
        suspend_resume || (watcher_changed && self.rule_system_requested())
    }

    fn rule_system_requested(&self) -> bool {
        self.rule_requests.system
    }

    pub(crate) fn plan(
        &mut self,
        configured_settings: &Settings,
        windows_event_watcher_active: bool,
    ) -> ObservationPlan {
        let settings = &configured_settings.sleep_prevention;
        let process_guard = &configured_settings.advanced.process_guard;
        let enabled = configured_settings.general.enabled && settings.enabled;
        self.note_configuration(configured_settings);
        if !enabled
            || !settings
                .rules
                .iter()
                .any(|rule| rule.enabled && matchable_target(&rule.selector, process_guard))
        {
            self.matches = Matches::default();

            return ObservationPlan::Inactive { enabled };
        }
        if !windows_event_watcher_active {
            if self.rule_system_requested() {
                self.suppress_current();
            }
            return ObservationPlan::WatcherUnavailable;
        }
        ObservationPlan::MatchApps
    }

    pub(crate) fn catalog_unavailable(&mut self, settings: &Settings) {
        self.retain_enabled_claims(
            &settings.sleep_prevention,
            &settings.advanced.process_guard,
            settings.general.allow_cross_session_process_control,
        );
        self.matches.known = false;
    }

    pub(crate) fn rule_decision(
        &mut self,
        suspended_instances: &[AppIdentity],
        error: Option<String>,
    ) -> (SleepPreventionMode, SleepPreventionSnapshot) {
        self.update_app_suspension(suspended_instances);
        (
            self.permitted_mode(self.rule_requests),
            SleepPreventionSnapshot {
                enabled: true,
                matched_rules: self.matches.rules,
                matched_processes: self.matches.apps.len(),
                observation_known: self.matches.known,
                last_error: error,
                ..Default::default()
            },
        )
    }

    pub(crate) fn unavailable_snapshot(&self, reason: &str) -> SleepPreventionSnapshot {
        SleepPreventionSnapshot {
            enabled: true,
            matched_rules: self.matches.rules,
            matched_processes: self.matches.apps.len(),
            last_error: Some(reason.to_owned()),
            ..Default::default()
        }
    }

    pub(crate) fn same_rearm_policy(previous: &Settings, next: &Settings) -> bool {
        fn enabled_selectors(
            settings: &SleepPreventionSettings,
        ) -> impl Iterator<Item = &ExecutableSelector> {
            settings
                .rules
                .iter()
                .filter(|rule| rule.enabled)
                .map(|rule| &rule.selector)
        }

        let previous_enabled = previous.general.enabled && previous.sleep_prevention.enabled;
        let next_enabled = next.general.enabled && next.sleep_prevention.enabled;
        previous_enabled == next_enabled
            && previous.advanced.process_guard == next.advanced.process_guard
            && (!next_enabled
                || enabled_selectors(&previous.sleep_prevention)
                    .eq(enabled_selectors(&next.sleep_prevention)))
    }

    pub(crate) fn note_configuration(&mut self, settings: &Settings) {
        let enabled = settings.general.enabled;
        let rules = &settings.sleep_prevention;
        let process_guard = &settings.advanced.process_guard;
        if self
            .configuration
            .as_ref()
            .is_some_and(|(old_enabled, old_rules, old_guard)| {
                *old_enabled == enabled && old_rules == rules && old_guard == process_guard
            })
        {
            return;
        }
        let current = (enabled, rules.clone(), process_guard.clone());
        if let Some(previous) = self.configuration.take() {
            self.suppressed
                .retain(|_, path| previous.2.excludes(path) == current.2.excludes(path));
            if self.suppress_next_observation {
                for &name in crate::config::BUILT_IN_PROCESS_EXCLUSIONS {
                    if previous.2.excludes(name) != current.2.excludes(name) {
                        if let Some(selector) = ExecutableSelector::from_name(name) {
                            self.rearmed_targets.push(selector);
                        }
                    }
                }
            }
            self.rearm_withdrawn(&previous, &current);
            self.rearm_withdrawn(&current, &previous);
        }
        self.configuration = Some(current);
    }

    fn rearm_withdrawn(
        &mut self,
        previous: &(bool, SleepPreventionSettings, ProcessGuardSettings),
        current: &(bool, SleepPreventionSettings, ProcessGuardSettings),
    ) {
        if !previous.0 || !previous.1.enabled {
            return;
        }
        for rule in previous.1.rules.iter().filter(|rule| rule.enabled) {
            let selector = &rule.selector;
            if !matchable_target(selector, &previous.2)
                || (current.0
                    && current.1.enabled
                    && current.1.rules.iter().any(|rule| {
                        rule.enabled
                            && rule.selector.same_target(selector, &ExecutableObservations)
                            && matchable_target(&rule.selector, &current.2)
                    }))
            {
                continue;
            }
            self.suppressed.retain(|_, suppressed| {
                let path = Path::new(suppressed);
                !selector.matches_path(path, &ExecutableObservations)
                    || (current.0
                        && current.1.enabled
                        && current.1.rules.iter().any(|rule| {
                            rule.enabled
                                && matchable_target(&rule.selector, &current.2)
                                && rule.selector.matches_path(path, &ExecutableObservations)
                        }))
            });
            if self.suppress_next_observation {
                self.rearmed_targets.push(selector.clone());
            }
        }
    }

    fn update_app_suspension(&mut self, suspended_instances: &[AppIdentity]) {
        for (identity, app) in &mut self.matches.apps {
            // A confirmed freeze withdraws immediately. Rearm only on a complete observation.
            app.suspended =
                (!self.matches.known && app.suspended) || suspended_instances.contains(identity);
        }
    }

    pub(crate) fn interrupt(&mut self, configured_settings: &Settings) {
        // Settings observed with the interruption may have been saved before it.
        self.configuration = Some((
            configured_settings.general.enabled,
            configured_settings.sleep_prevention.clone(),
            configured_settings.advanced.process_guard.clone(),
        ));
        self.suppress_current();
    }

    pub(crate) fn needs_path_observation(
        &self,
        process: &ProcessInfo,
        settings: &SleepPreventionSettings,
        process_guard: &ProcessGuardSettings,
    ) -> bool {
        if process_guard.excludes(&process.name) {
            return false;
        }
        // Unknown creation time can still belong to an accepted or suppressed app.
        let first = (process.id, process.creation_time.unwrap_or(0));
        let last = (process.id, process.creation_time.unwrap_or(u64::MAX));
        self.matches.apps.range(first..=last).next().is_some()
            || self.suppressed.range(first..=last).next().is_some()
            || settings.rules.iter().any(|rule| {
                rule.enabled
                    && matchable_target(&rule.selector, process_guard)
                    && rule
                        .selector
                        .basename_may_match(&process.name, &ExecutableObservations)
            })
    }

    pub(crate) fn observe(
        &mut self,
        settings: &SleepPreventionSettings,
        process_guard: &ProcessGuardSettings,
        processes: &[ProcessInfo],
        context: ProcessContext,
    ) {
        let previous = std::mem::take(&mut self.matches.apps);
        self.matches = match_rules(settings, process_guard, processes, &context);
        let ProcessContext {
            current_session,
            allow_cross_session,
            ..
        } = context;
        if !self.matches.known {
            for (identity, app) in previous {
                if let Some(current) = self.matches.apps.get_mut(&identity) {
                    // A rematched generation can still be waiting for complete post-thaw evidence.
                    current.suspended = app.suspended;
                    continue;
                }
                if processes.iter().any(|process| {
                    process.id == identity.0
                        && process
                            .creation_time
                            .is_none_or(|creation| creation == identity.1)
                        && process.image_path.as_ref().is_none_or(|path| {
                            ExecutableObservations.same_path(path, Path::new(&app.path))
                        })
                        && process.is_critical != Some(true)
                        && process.is_service_account != Some(true)
                        && process.session_id != Some(0)
                        && (allow_cross_session
                            || process
                                .session_id
                                .zip(current_session)
                                .is_none_or(|(session, current)| session == current))
                }) {
                    self.matches.apps.entry(identity).or_insert(app);
                }
            }
            self.retain_enabled_claims(settings, process_guard, allow_cross_session);
        }
        self.suppressed.retain(|(pid, creation), _| {
            processes.iter().any(|process| {
                process.id == *pid
                    && process
                        .creation_time
                        .is_none_or(|observed| observed == *creation)
            })
        });
        if self.suppress_next_observation {
            self.suppressed.extend(
                self.matches
                    .apps
                    .iter()
                    .filter(|(_, app)| {
                        !self.rearmed_targets.iter().any(|target| {
                            target.matches_path(Path::new(&app.path), &ExecutableObservations)
                        })
                    })
                    .map(|(identity, app)| (*identity, app.path.clone())),
            );
            if self.matches.known {
                self.suppress_next_observation = false;
                self.rearmed_targets.clear();
            }
        }
    }

    fn retain_enabled_claims(
        &mut self,
        settings: &SleepPreventionSettings,
        process_guard: &ProcessGuardSettings,
        allow_cross_session: bool,
    ) {
        self.matches.apps.retain(|_, app| {
            if process_guard.excludes(&app.path)
                || (!allow_cross_session && !app.in_current_session)
            {
                return false;
            }
            let mut rules = settings.rules.iter().filter(|rule| {
                rule.enabled
                    && matchable_target(&rule.selector, process_guard)
                    && rule
                        .selector
                        .matches_path(Path::new(&app.path), &ExecutableObservations)
            });
            let Some(first) = rules.next() else {
                return false;
            };
            app.display = first.keep_display_on || rules.any(|rule| rule.keep_display_on);
            true
        });
        self.matches.rules = settings
            .rules
            .iter()
            .filter(|rule| {
                rule.enabled
                    && matchable_target(&rule.selector, process_guard)
                    && self.matches.apps.values().any(|app| {
                        rule.selector
                            .matches_path(Path::new(&app.path), &ExecutableObservations)
                    })
            })
            .count();
    }

    fn suppress_current(&mut self) {
        self.rearmed_targets.clear();
        self.suppressed.extend(
            self.matches
                .apps
                .iter()
                .map(|(identity, app)| (*identity, app.path.clone())),
        );
        // Capture once after resume too: an event may precede the first app observation.
        self.suppress_next_observation = true;
    }

    fn desired_mode(&self) -> SleepPreventionMode {
        let mut mode = SleepPreventionMode::Off;
        for (identity, app) in &self.matches.apps {
            if !app.suspended && !self.suppressed.contains_key(identity) {
                if app.display {
                    return SleepPreventionMode::SystemAndDisplay;
                }
                mode = SleepPreventionMode::System;
            }
        }
        mode
    }

    fn permitted_mode(&self, accepted: SleepPreventionRequests) -> SleepPreventionMode {
        let desired = self.desired_mode();
        if self.matches.known {
            return desired;
        }
        retain_accepted_requests(desired, accepted)
    }

    pub(crate) fn requested_mode(&self, mode: SleepPreventionMode) -> SleepPreventionMode {
        if self
            .temporary
            .until(TemporarySleepPrevention::KeepDisplayOn)
            .is_some()
        {
            SleepPreventionMode::SystemAndDisplay
        } else if mode == SleepPreventionMode::Off && self.temporary.any_active() {
            SleepPreventionMode::System
        } else {
            mode
        }
    }

    /// Drop timers Windows did not accept. A display-only start can leave
    /// an unclaimed system request, which the controller must release.
    pub(crate) fn release_unclaimed_system(
        &mut self,
        mode: SleepPreventionMode,
        after: SleepPreventionRequests,
    ) -> bool {
        if !after.system {
            self.cancel_temporary();
        } else if !after.display {
            self.temporary
                .set(TemporarySleepPrevention::KeepDisplayOn, None);
            return mode == SleepPreventionMode::Off && !self.temporary.any_active();
        }
        false
    }

    pub(crate) fn record_accepted(
        &mut self,
        mode: SleepPreventionMode,
        after: SleepPreventionRequests,
        snapshot: &mut SleepPreventionSnapshot,
    ) {
        snapshot.temporary = self.temporary;
        self.rule_requests = SleepPreventionRequests {
            system: mode != SleepPreventionMode::Off && after.system,
            display: mode == SleepPreventionMode::SystemAndDisplay && after.display,
        };
        snapshot.system_requested = after.system;
        snapshot.display_requested = after.display;
    }
}

// Incomplete observations can retain or withdraw accepted counts.
fn retain_accepted_requests(
    desired: SleepPreventionMode,
    accepted: SleepPreventionRequests,
) -> SleepPreventionMode {
    match desired {
        SleepPreventionMode::Off => SleepPreventionMode::Off,
        _ if !accepted.system => SleepPreventionMode::Off,
        SleepPreventionMode::SystemAndDisplay if accepted.display => desired,
        _ => SleepPreventionMode::System,
    }
}

fn matchable_target(selector: &ExecutableSelector, process_guard: &ProcessGuardSettings) -> bool {
    selector.is_configured()
        && selector.exact_path().is_none_or(|executable| {
            let path = Path::new(executable.trim_start());
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| !process_guard.excludes(name))
        })
}

fn match_rules(
    settings: &SleepPreventionSettings,
    process_guard: &ProcessGuardSettings,
    processes: &[ProcessInfo],
    context: &ProcessContext,
) -> Matches {
    let ProcessContext {
        own_pid,
        current_session,
        allow_cross_session,
        is_helper,
    } = *context;
    let mut matches = Matches {
        known: processes.is_empty() || allow_cross_session || current_session.is_some(),
        ..Default::default()
    };
    if !matches.known {
        return matches;
    }
    for rule in settings.rules.iter().filter(|rule| rule.enabled) {
        if !matchable_target(&rule.selector, process_guard) {
            continue;
        }
        let mut rule_matched = false;
        for process in processes {
            if process.id == 0
                || process.id == own_pid
                || !rule
                    .selector
                    .basename_may_match(&process.name, &ExecutableObservations)
                || is_helper(process.id)
                || process_guard.excludes(&process.name)
                || process.is_critical == Some(true)
                || process.is_service_account == Some(true)
                || process.session_id == Some(0)
                || (!allow_cross_session
                    && process
                        .session_id
                        .zip(current_session)
                        .is_some_and(|(session, current)| session != current))
            {
                continue;
            }
            let Some(actual_path) = &process.image_path else {
                matches.known = false;
                continue;
            };
            if !rule
                .selector
                .matches_path(actual_path, &ExecutableObservations)
                || !path_has_executable_name(actual_path, &process.name, &ExecutableObservations)
            {
                continue;
            }
            let Some(actual_path) = actual_path.to_str() else {
                matches.known = false;
                continue;
            };
            let Some(creation) = process.creation_time.filter(|_| {
                process.is_critical == Some(false)
                    && process.is_service_account == Some(false)
                    && process.session_id.is_some()
            }) else {
                matches.known = false;
                continue;
            };
            if !process.can_set_information {
                continue;
            }
            matches
                .apps
                .entry((process.id, creation))
                .and_modify(|app| app.display |= rule.keep_display_on)
                .or_insert_with(|| MatchedApp {
                    path: actual_path.to_owned(),
                    display: rule.keep_display_on,
                    in_current_session: current_session.is_some()
                        && process.session_id == current_session,
                    suspended: false,
                });
            rule_matched = true;
        }
        matches.rules += usize::from(rule_matched);
    }
    matches
}

#[cfg(test)]
pub(crate) mod tests;

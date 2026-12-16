use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use crate::{
    config::{
        executable_identity::{
            path_has_executable_name, try_executable_basename_match, ExecutableIdentity,
        },
        ByRunningAppRule, ByRunningAppSettings, ExecutableSelector, ProcessGuardSettings,
    },
    process_values::{same_process_name, ProcessInfo},
    rules::RunningAppSelection,
    runtime::observations::{CycleObservations, ExecutableObservations},
};

#[cfg(test)]
use crate::config::is_builtin_process_excluded;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ByRunningAppSnapshot {
    pub observation_known: bool,
    pub active_rule: Option<String>,
    pub active_process: Option<String>,
    pub target_guid: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ByRunningAppPreviewMatch {
    Match,
    SameNameDifferentPath,
    Unavailable,
}

#[derive(Debug)]
pub(crate) struct ByRunningAppPreviewRow {
    pub(crate) pid: u32,
    pub(crate) path: Option<PathBuf>,
    pub(crate) kind: ByRunningAppPreviewMatch,
}

#[derive(Debug)]
pub(crate) struct ByRunningAppPreview {
    pub(crate) rules: Vec<Vec<ByRunningAppPreviewRow>>,
    pub(crate) winner: Option<usize>,
}

#[derive(Default)]
pub struct ByRunningAppManager {
    active: Option<ActiveByRunningApp<String>>,
    selection: Option<RunningAppSelection>,
    #[cfg(test)]
    pub(crate) use_catalog_for_candidate_reads: bool,
}

#[derive(Clone, Copy)]
struct ActiveByRunningApp<Text> {
    rule_index: usize,
    rule_name: Text,
    process_id: u32,
    process_name: Text,
    target_guid: Text,
}

impl ActiveByRunningApp<&str> {
    fn into_owned(self) -> ActiveByRunningApp<String> {
        ActiveByRunningApp {
            rule_index: self.rule_index,
            rule_name: self.rule_name.to_owned(),
            process_id: self.process_id,
            process_name: self.process_name.to_owned(),
            target_guid: self.target_guid.to_owned(),
        }
    }
}

impl ByRunningAppManager {
    pub fn update(
        &mut self,
        settings: &ByRunningAppSettings,
        process_guard: &ProcessGuardSettings,
        automation_enabled: bool,
        observations: &mut CycleObservations,
    ) -> Option<ByRunningAppSnapshot> {
        if !automation_enabled
            || !settings.enabled
            || !settings
                .rules
                .iter()
                .any(|rule| rule.configured_plan().is_some())
        {
            return self.release(RunningAppSelection::NoMatch);
        }

        let current_process_id = observations.current_process_id();
        let Some(current_session_id) = observations.current_session_id() else {
            return self.release(RunningAppSelection::Unknown);
        };

        let Ok(processes) = observations.processes() else {
            return self.release(RunningAppSelection::Unknown);
        };
        let session_source = |id| observations.process_session_id(id);
        let path_source = |row: &ProcessInfo| observations.observed_process_executable_path(row);
        #[cfg(test)]
        let session_source = |id| {
            if self.use_catalog_for_candidate_reads {
                processes.iter().find(|row| row.id == id)?.session_id
            } else {
                session_source(id)
            }
        };
        #[cfg(test)]
        let path_source = |row: &_| {
            if !self.use_catalog_for_candidate_reads {
                path_source(row)
            } else {
                row.image_path.clone()
            }
        };
        let (matched, selection) = matching_rule_process(
            settings,
            process_guard,
            &processes,
            current_process_id,
            current_session_id,
            session_source,
            path_source,
        );
        let Some(matched) = matched else {
            return self.release(selection);
        };

        // A generation change or an earlier unresolved candidate can leave all status labels intact.
        self.selection = Some(selection);
        if self.active_matches(&matched) {
            return None;
        }
        if let Some(active) = self.active.as_mut().filter(|active| {
            active.rule_name == matched.rule_name
                && active.process_name == matched.process_name
                && active.target_guid == matched.target_guid
        }) {
            active.rule_index = matched.rule_index;
            active.process_id = matched.process_id;
            return None;
        }

        let active = matched.into_owned();
        let status = ByRunningAppSnapshot {
            observation_known: true,
            active_rule: Some(active.rule_name.clone()),
            active_process: Some(active.process_name.clone()),
            target_guid: Some(active.target_guid.clone()),
        };
        self.active = Some(active);
        Some(status)
    }

    pub(crate) fn observation_known(&self) -> bool {
        self.active.is_some() || !self.selection().is_unknown()
    }

    pub(crate) fn selection(&self) -> &RunningAppSelection {
        self.selection
            .as_ref()
            .unwrap_or(&RunningAppSelection::Unknown)
    }

    pub(crate) fn rules_out_selection(&self, rule_index: usize) -> bool {
        // A later match can coexist with an unresolved candidate for an earlier rule.
        self.observation_known()
            && self
                .active
                .as_ref()
                .is_none_or(|active| active.rule_index < rule_index)
    }

    #[cfg(test)]
    pub(crate) fn active_process_id(&self) -> Option<u32> {
        self.active.as_ref().map(|active| active.process_id)
    }

    pub(crate) fn active_process_name(&self) -> Option<&str> {
        self.active
            .as_ref()
            .map(|active| active.process_name.as_str())
    }

    pub fn active_decision(&self) -> Option<(usize, String, String, String)> {
        self.active.as_ref().map(|active| {
            (
                active.rule_index,
                active.rule_name.clone(),
                active.process_name.clone(),
                active.target_guid.clone(),
            )
        })
    }

    fn active_matches(&self, matched: &ActiveByRunningApp<&str>) -> bool {
        self.active.as_ref().is_some_and(|active| {
            active.rule_index == matched.rule_index
                && active.rule_name == matched.rule_name
                && active.process_id == matched.process_id
                && same_process_name(&active.process_name, matched.process_name)
                && active.target_guid.eq_ignore_ascii_case(matched.target_guid)
        })
    }

    fn release(&mut self, selection: RunningAppSelection) -> Option<ByRunningAppSnapshot> {
        let had_active = self.active.take().is_some();
        // A fresh worker can share status that still reflects its predecessor.
        let changed = self.selection.as_ref() != Some(&selection);
        let observation_known = !selection.is_unknown();
        self.selection = Some(selection);
        (had_active || changed).then_some(ByRunningAppSnapshot {
            observation_known,
            ..ByRunningAppSnapshot::default()
        })
    }
}

pub(crate) fn preview_matches(
    settings: &ByRunningAppSettings,
    process_guard: &ProcessGuardSettings,
) -> Result<ByRunningAppPreview, String> {
    let mut observations = CycleObservations::default();
    let current_process_id = observations.current_process_id();
    let current_session_id = observations
        .process_session_id(current_process_id)
        .ok_or_else(|| "Could not determine the current Windows session.".to_owned())?;
    let processes = observations.processes()?;
    Ok(preview_rule_processes(
        settings,
        process_guard,
        &processes,
        current_process_id,
        current_session_id,
        |id| observations.process_session_id(id),
        |row| observations.observed_process_executable_path(row),
    ))
}

fn preview_rule_processes(
    settings: &ByRunningAppSettings,
    process_guard: &ProcessGuardSettings,
    processes: &[ProcessInfo],
    current_process_id: u32,
    current_session_id: u32,
    session_id: impl FnMut(u32) -> Option<u32>,
    executable_path: impl FnMut(&ProcessInfo) -> Option<PathBuf>,
) -> ByRunningAppPreview {
    let mut matcher = ProcessMatcher::new(
        process_guard,
        current_process_id,
        current_session_id,
        session_id,
        executable_path,
    );
    let mut winner = None;
    let rules = settings
        .rules
        .iter()
        .enumerate()
        .map(|(rule_index, rule)| {
            let Some(target) = RuleExecutable::new(&rule.selector) else {
                return Vec::new();
            };
            let mut rows: Vec<_> = processes
                .iter()
                .filter_map(|process| {
                    let (kind, path) = matcher.classify(process, target)?;
                    Some(ByRunningAppPreviewRow {
                        pid: process.id,
                        path: path.map(Path::to_path_buf),
                        kind,
                    })
                })
                .collect();
            if winner.is_none()
                && rule.configured_plan().is_some()
                && rows
                    .iter()
                    .any(|row| row.kind == ByRunningAppPreviewMatch::Match)
            {
                winner = Some(rule_index);
            }
            rows.sort_unstable_by_key(|row| row.pid);
            rows
        })
        .collect();
    ByRunningAppPreview { rules, winner }
}

fn matching_rule_process<'a>(
    settings: &'a ByRunningAppSettings,
    process_guard: &ProcessGuardSettings,
    processes: &'a [ProcessInfo],
    current_process_id: u32,
    current_session_id: u32,
    session_id: impl FnMut(u32) -> Option<u32>,
    executable_path: impl FnMut(&ProcessInfo) -> Option<PathBuf>,
) -> (Option<ActiveByRunningApp<&'a str>>, RunningAppSelection) {
    let mut matcher = ProcessMatcher::new(
        process_guard,
        current_process_id,
        current_session_id,
        session_id,
        executable_path,
    );
    let mut unresolved = Vec::new();
    let mut unidentified = false;
    for (rule_index, rule) in settings.rules.iter().enumerate() {
        let Some(target_guid) = rule.configured_plan() else {
            continue;
        };
        let Some(target) = RuleExecutable::new(&rule.selector) else {
            continue;
        };

        for process in processes {
            match matcher.classify(process, target) {
                Some((ByRunningAppPreviewMatch::Match, path)) => {
                    let selection = match (process.creation_time, path) {
                        (Some(creation_time), Some(path))
                            if path.is_absolute() && !unidentified =>
                        {
                            RunningAppSelection::Selected {
                                id: process.id,
                                creation_time,
                                path: path.to_owned(),
                                unresolved,
                            }
                        }
                        _ => RunningAppSelection::Unknown,
                    };
                    return (
                        Some(ActiveByRunningApp {
                            rule_index,
                            rule_name: rule_name(rule),
                            process_id: process.id,
                            process_name: &process.name,
                            target_guid,
                        }),
                        selection,
                    );
                }
                Some((ByRunningAppPreviewMatch::Unavailable, _)) => {
                    if let Some(time) = process.creation_time {
                        unresolved.push((process.id, time));
                    } else {
                        unidentified = true;
                    }
                }
                Some((ByRunningAppPreviewMatch::SameNameDifferentPath, _)) | None => {}
            }
        }
    }

    let selection = if unidentified || !unresolved.is_empty() {
        RunningAppSelection::Unknown
    } else {
        RunningAppSelection::NoMatch
    };
    (None, selection)
}

#[derive(Clone, Copy)]
struct RuleExecutable<'a> {
    selector: &'a ExecutableSelector,
    name: &'a str,
    path: Option<&'a Path>,
}

impl<'a> RuleExecutable<'a> {
    fn new(selector: &'a ExecutableSelector) -> Option<Self> {
        let path = selector
            .exact_path()
            .map(|path| Path::new(path.trim_start()));
        let name = match path {
            Some(path) => path.file_name()?.to_str()?,
            None => selector.value().trim(),
        };
        (!name.is_empty()).then_some(Self {
            selector,
            name,
            path,
        })
    }
}

pub(crate) fn same_exclusion_selectors(
    left: &ByRunningAppSettings,
    right: &ByRunningAppSettings,
) -> bool {
    let mut right = exclusion_selectors(right);
    exclusion_selectors(left).all(|left| {
        right.next().is_some_and(|right| {
            left.path.map(Path::as_os_str) == right.path.map(Path::as_os_str)
                && ExecutableObservations.same_name(left.name, right.name)
        })
    }) && right.next().is_none()
}

fn exclusion_selectors(
    settings: &ByRunningAppSettings,
) -> impl Iterator<Item = RuleExecutable<'_>> {
    settings.rules.iter().filter_map(move |rule| {
        if !settings.enabled || rule.configured_plan().is_none() {
            return None;
        }
        let target = RuleExecutable::new(&rule.selector)?;
        target.path.is_none_or(Path::is_absolute).then_some(target)
    })
}

struct ProcessMatcher<'a, SessionId, ExecutablePath> {
    process_guard: &'a ProcessGuardSettings,
    current_process_id: u32,
    current_session_id: u32,
    session_id: SessionId,
    executable_path: ExecutablePath,
    candidates: HashMap<(u32, Option<u64>), CandidateObservation>,
}

enum CandidateObservation {
    OutsideSession,
    Eligible {
        session_known: bool,
        path: Option<PathBuf>,
    },
}

impl<'a, SessionId, ExecutablePath> ProcessMatcher<'a, SessionId, ExecutablePath>
where
    SessionId: FnMut(u32) -> Option<u32>,
    ExecutablePath: FnMut(&ProcessInfo) -> Option<PathBuf>,
{
    fn new(
        process_guard: &'a ProcessGuardSettings,
        current_process_id: u32,
        current_session_id: u32,
        session_id: SessionId,
        executable_path: ExecutablePath,
    ) -> Self {
        Self {
            process_guard,
            current_process_id,
            current_session_id,
            session_id,
            executable_path,
            candidates: HashMap::new(),
        }
    }

    fn classify(
        &mut self,
        process: &ProcessInfo,
        target: RuleExecutable<'_>,
    ) -> Option<(ByRunningAppPreviewMatch, Option<&Path>)> {
        self.classify_with_identity(process, target, &ExecutableObservations)
    }

    fn classify_with_identity(
        &mut self,
        process: &ProcessInfo,
        target: RuleExecutable<'_>,
        identity: &impl ExecutableIdentity,
    ) -> Option<(ByRunningAppPreviewMatch, Option<&Path>)> {
        if process.id == 0
            || process.id == self.current_process_id
            || process.is_critical == Some(true)
        {
            return None;
        }
        let name_matches = if target.path.is_some() {
            try_executable_basename_match(&process.name, target.name, identity)
        } else {
            target.selector.try_matches_name(&process.name, identity)
        };
        if name_matches == Some(false) || self.process_guard.excludes(&process.name) {
            return None;
        }
        if name_matches.is_none() {
            return Some((ByRunningAppPreviewMatch::Unavailable, None));
        }
        let observation = self
            .candidates
            .entry((process.id, process.creation_time))
            .or_insert_with(|| {
                let session = (self.session_id)(process.id);
                if session.is_some_and(|session| session != self.current_session_id) {
                    CandidateObservation::OutsideSession
                } else {
                    CandidateObservation::Eligible {
                        session_known: session.is_some(),
                        path: process
                            .creation_time
                            .and_then(|_| (self.executable_path)(process)),
                    }
                }
            });
        let CandidateObservation::Eligible {
            session_known,
            path,
        } = observation
        else {
            return None;
        };
        let path = path.as_deref();
        let verified = process.is_critical == Some(false) && *session_known;
        let kind = match (path, target.path) {
            (Some(path), Some(expected)) => match identity.try_same_path(path, expected) {
                Some(false) => ByRunningAppPreviewMatch::SameNameDifferentPath,
                Some(true) if verified => ByRunningAppPreviewMatch::Match,
                _ => ByRunningAppPreviewMatch::Unavailable,
            },
            (Some(path), None)
                if verified && path_has_executable_name(path, &process.name, identity) =>
            {
                ByRunningAppPreviewMatch::Match
            }
            _ => ByRunningAppPreviewMatch::Unavailable,
        };
        Some((kind, path))
    }
}

pub(crate) fn rule_name(rule: &ByRunningAppRule) -> &str {
    let name = rule.name.trim();
    if name.is_empty() {
        rule.selector.value().trim_start()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn observed_process(
        id: u32,
        name: &str,
        path: Option<&str>,
        is_critical: Option<bool>,
    ) -> ProcessInfo {
        ProcessInfo {
            id,
            creation_time: Some(1),
            parent_id: None,
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical,
            can_set_information: true,
            name: name.into(),
            image_path: path.map(PathBuf::from),
        }
    }

    fn match_processes<'a>(
        settings: &'a ByRunningAppSettings,
        processes: &'a [ProcessInfo],
    ) -> (Option<ActiveByRunningApp<&'a str>>, RunningAppSelection) {
        matching_rule_process(
            settings,
            &ProcessGuardSettings::default(),
            processes,
            u32::MAX,
            1,
            |_| Some(1),
            |process| process.image_path.clone(),
        )
    }

    #[test]
    fn matching_rule_uses_selected_plan() {
        let settings = ByRunningAppSettings {
            enabled: true,
            rules: vec![ByRunningAppRule {
                enabled: true,
                name: "Game".to_owned(),
                selector: ExecutableSelector::ExactPath {
                    executable_path: "Game.EXE".to_owned(),
                },
                power_plan_guid: Some("custom-guid".to_owned()),
            }],
        };
        let processes = [ProcessInfo {
            id: 42,
            creation_time: Some(1),
            parent_id: None,
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: Some(false),
            can_set_information: true,
            name: "game.exe".to_owned(),
            image_path: Some(PathBuf::from("game.exe".to_owned())),
        }];
        let matched = match_processes(&settings, &processes).0.unwrap();

        assert_eq!(matched.rule_name, "Game");
        assert_eq!(matched.target_guid, "custom-guid");
    }

    #[test]
    fn matching_rule_ignores_disabled_and_missing_plan_rules() {
        let settings = ByRunningAppSettings {
            enabled: true,
            rules: vec![
                ByRunningAppRule {
                    enabled: false,
                    name: "Disabled".to_owned(),
                    selector: ExecutableSelector::ExactPath {
                        executable_path: "game.exe".to_owned(),
                    },
                    power_plan_guid: Some("disabled-guid".to_owned()),
                },
                ByRunningAppRule {
                    enabled: true,
                    name: "Missing plan".to_owned(),
                    selector: ExecutableSelector::ExactPath {
                        executable_path: "game.exe".to_owned(),
                    },
                    power_plan_guid: None,
                },
            ],
        };
        let processes = [ProcessInfo {
            id: 42,
            creation_time: Some(1),
            parent_id: None,
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: Some(false),
            can_set_information: true,
            name: "game.exe".to_owned(),
            image_path: Some(PathBuf::from("game.exe".to_owned())),
        }];
        assert!(match_processes(&settings, &processes).0.is_none());
    }

    #[test]
    fn matching_rule_continues_past_unmatched_rules() {
        let settings = ByRunningAppSettings {
            enabled: true,
            rules: vec![
                ByRunningAppRule {
                    enabled: true,
                    name: "Missing process".to_owned(),
                    selector: ExecutableSelector::ExactPath {
                        executable_path: "missing.exe".to_owned(),
                    },
                    power_plan_guid: Some("missing-guid".to_owned()),
                },
                ByRunningAppRule {
                    enabled: true,
                    name: "Game".to_owned(),
                    selector: ExecutableSelector::ExactPath {
                        executable_path: "game.exe".to_owned(),
                    },
                    power_plan_guid: Some("game-guid".to_owned()),
                },
            ],
        };
        let processes = [ProcessInfo {
            id: 42,
            creation_time: Some(1),
            parent_id: None,
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: Some(false),
            can_set_information: true,
            name: "game.exe".to_owned(),
            image_path: Some(PathBuf::from("game.exe".to_owned())),
        }];
        let matched = match_processes(&settings, &processes).0.unwrap();

        assert_eq!(matched.rule_name, "Game");
        assert_eq!(matched.target_guid, "game-guid");
    }

    #[test]
    fn active_match_includes_rule_name() {
        let active = ActiveByRunningApp {
            rule_index: 0,
            rule_name: "Old name",
            process_id: 42,
            process_name: "game.exe",
            target_guid: "gaming-guid",
        };
        let manager = ByRunningAppManager {
            active: Some(active.into_owned()),
            ..Default::default()
        };
        assert_eq!(manager.active_process_name(), Some("game.exe"));
        let reordered = ActiveByRunningApp {
            rule_index: 1,
            ..active
        };
        assert!(!manager.active_matches(&reordered));
        assert_eq!(manager.active_decision().unwrap().0, 0);
        let renamed = ActiveByRunningApp {
            rule_name: "New name",
            ..active
        };

        assert!(!manager.active_matches(&renamed));
    }

    #[test]
    fn matching_observation_distinguishes_unknown_candidates_from_confirmed_nonmatches() {
        let settings = ByRunningAppSettings {
            enabled: true,
            rules: vec![ByRunningAppRule {
                enabled: true,
                name: "Game".into(),
                selector: ExecutableSelector::ExactPath {
                    executable_path: r"C:\Games\Éditeur.exe".into(),
                },
                power_plan_guid: Some("game-plan".into()),
            }],
        };
        for (name, critical, session, path, known, matched) in [
            (
                "éditeur.exe",
                Some(false),
                Some(1),
                Some(r"C:\Games\Éditeur.exe"),
                true,
                true,
            ),
            (
                "éditeur.exe",
                None,
                Some(1),
                Some(r"C:\Games\Éditeur.exe"),
                false,
                false,
            ),
            (
                "éditeur.exe",
                Some(false),
                None,
                Some(r"C:\Games\Éditeur.exe"),
                false,
                false,
            ),
            ("éditeur.exe", Some(false), Some(1), None, false, false),
            ("éditeur.exe", Some(true), None, None, true, false),
            ("éditeur.exe", Some(false), Some(2), None, true, false),
            ("other.exe", None, None, None, true, false),
            (
                "éditeur.exe",
                None,
                None,
                Some(r"C:\Other\Éditeur.exe"),
                true,
                false,
            ),
        ] {
            let process = ProcessInfo {
                id: 42,
                creation_time: Some(1),
                parent_id: None,
                session_id: session,
                user_name: None,
                is_service_account: None,
                is_critical: critical,
                can_set_information: true,
                name: name.into(),
                image_path: path.map(PathBuf::from),
            };
            let (selected, selection) = matching_rule_process(
                &settings,
                &ProcessGuardSettings::default(),
                std::slice::from_ref(&process),
                99,
                1,
                |_| session,
                |process| process.image_path.clone(),
            );
            assert_eq!(
                !selection.is_unknown(),
                known,
                "{name}, {critical:?}, {session:?}, {path:?}"
            );
            assert_eq!(selected.is_some(), matched);
        }
        let (selected, selection) = match_processes(&settings, &[]);
        assert!(selected.is_none());
        assert_eq!(selection, RunningAppSelection::NoMatch);
    }

    #[test]
    fn preview_reports_processes_and_selects_the_first_eligible_rule() {
        use ByRunningAppPreviewMatch::{Match, SameNameDifferentPath, Unavailable};

        let game_path = r"C:\Games\game.exe";
        let other_path = r"C:\Other\game.exe";
        let excluded_path = r"C:\Windows\System32\csrss.exe";
        let rule = |enabled, path: &str, plan: Option<&str>| ByRunningAppRule {
            enabled,
            name: String::new(),
            selector: ExecutableSelector::ExactPath {
                executable_path: path.into(),
            },
            power_plan_guid: plan.map(str::to_owned),
        };
        let settings = ByRunningAppSettings {
            enabled: true,
            rules: vec![
                rule(false, game_path, Some("disabled-plan")),
                rule(true, game_path, None),
                rule(true, r"C:\Games\missing.exe", Some("unmatched-plan")),
                rule(true, game_path, Some("game-plan")),
                rule(true, other_path, Some("other-plan")),
                rule(true, excluded_path, Some("excluded-plan")),
            ],
        };
        let processes = [
            observed_process(0, "game.exe", Some(game_path), Some(false)),
            observed_process(1, "game.exe", Some(game_path), Some(false)),
            observed_process(2, "game.exe", Some(game_path), Some(true)),
            observed_process(3, "game.exe", Some(game_path), Some(false)),
            observed_process(4, "GAME.exe", Some(other_path), Some(false)),
            observed_process(5, "game.exe", None, Some(false)),
            observed_process(6, "game.exe", Some(game_path), Some(false)),
            observed_process(8, "game.exe", Some(game_path), Some(false)),
            observed_process(7, "game.exe", Some(game_path), Some(false)),
            observed_process(9, "csrss.exe", Some(excluded_path), Some(false)),
        ];
        let session_id = |pid| match pid {
            3 => Some(2),
            6 => None,
            _ => Some(1),
        };
        let preview = preview_rule_processes(
            &settings,
            &ProcessGuardSettings::default(),
            &processes,
            1,
            1,
            session_id,
            |process| process.image_path.clone(),
        );
        assert_eq!(preview.rules.len(), settings.rules.len());
        assert_eq!(preview.winner, Some(3));
        assert!(preview.rules[2].is_empty());
        assert!(preview.rules[5].is_empty());

        for index in [0, 1, 3] {
            let rows: Vec<_> = preview.rules[index]
                .iter()
                .map(|row| (row.pid, row.kind, row.path.as_deref()))
                .collect();
            assert_eq!(
                rows,
                [
                    (4, SameNameDifferentPath, Some(Path::new(other_path))),
                    (5, Unavailable, None),
                    (6, Unavailable, Some(Path::new(game_path))),
                    (7, Match, Some(Path::new(game_path))),
                    (8, Match, Some(Path::new(game_path))),
                ]
            );
        }
        assert_eq!(preview.rules[4][0].kind, Match);

        let mut queried_paths = Vec::new();
        let (selected, selection) = matching_rule_process(
            &settings,
            &ProcessGuardSettings::default(),
            &processes,
            1,
            1,
            session_id,
            |process| {
                queried_paths.push(process.id);
                process.image_path.clone()
            },
        );
        let selected = selected.unwrap();
        assert_eq!(preview.winner, Some(selected.rule_index));
        assert_eq!(selected.process_id, 8);
        assert!(selection.needs_retry());
        assert_eq!(queried_paths, [4, 5, 6, 8]);
    }

    #[test]
    fn name_rule_requires_a_verified_executable_at_any_path() {
        use ByRunningAppPreviewMatch::{Match, Unavailable};

        let first_path = r"C:\Games\game.exe";
        let second_path = r"C:\Other\game.exe";
        let rule = |selector, plan: &str| ByRunningAppRule {
            enabled: true,
            name: String::new(),
            selector,
            power_plan_guid: Some(plan.into()),
        };
        let settings = ByRunningAppSettings {
            enabled: true,
            rules: vec![
                rule(
                    ExecutableSelector::ExactPath {
                        executable_path: r"C:\Absent\game.exe".into(),
                    },
                    "absent-plan",
                ),
                rule(
                    ExecutableSelector::ExactName {
                        executable_name: "GAME.exe".into(),
                    },
                    "name-plan",
                ),
                rule(
                    ExecutableSelector::ExactPath {
                        executable_path: first_path.into(),
                    },
                    "path-plan",
                ),
            ],
        };
        let processes = [
            observed_process(2, "game.exe", None, Some(false)),
            observed_process(3, "game.exe", Some(first_path), Some(false)),
            observed_process(4, "game.exe", Some(first_path), Some(false)),
            observed_process(5, "game.exe", Some(first_path), None),
            observed_process(6, "game.exe", Some("game.exe"), Some(false)),
            observed_process(7, "game.exe", Some(r"C:\Games\other.exe"), Some(false)),
            observed_process(9, "game.exe", Some(second_path), Some(false)),
            observed_process(8, "game.exe", Some(first_path), Some(false)),
            observed_process(10, "other.exe", Some(first_path), Some(false)),
        ];
        let mut queried_sessions = Vec::new();
        let mut session_id = |pid| {
            queried_sessions.push(pid);
            match pid {
                3 => None,
                4 => Some(2),
                _ => Some(1),
            }
        };
        let mut queried_paths = Vec::new();
        let mut executable_path = |process: &ProcessInfo| {
            queried_paths.push(process.id);
            process.image_path.clone()
        };
        let preview = preview_rule_processes(
            &settings,
            &ProcessGuardSettings::default(),
            &processes,
            1,
            1,
            &mut session_id,
            &mut executable_path,
        );
        let (selected, selection) = matching_rule_process(
            &settings,
            &ProcessGuardSettings::default(),
            &processes,
            1,
            1,
            session_id,
            executable_path,
        );
        let selected = selected.unwrap();

        let expected_sessions = [2, 3, 4, 5, 6, 7, 9, 8];
        let expected_paths = [2, 3, 5, 6, 7, 9, 8];
        assert_eq!(
            queried_sessions,
            [expected_sessions, expected_sessions].concat()
        );
        assert_eq!(queried_paths, [expected_paths, expected_paths].concat());
        let name_matches: Vec<_> = preview.rules[1]
            .iter()
            .map(|row| (row.pid, row.kind))
            .collect();
        assert_eq!(
            name_matches,
            [
                (2, Unavailable),
                (3, Unavailable),
                (5, Unavailable),
                (6, Unavailable),
                (7, Unavailable),
                (8, Match),
                (9, Match),
            ]
        );

        assert_eq!(preview.winner, Some(1));
        assert_eq!(preview.winner, Some(selected.rule_index));
        assert_eq!(selected.target_guid, "name-plan");
        assert_eq!(selected.process_id, 9);
        assert!(selection.needs_retry());
    }

    #[test]
    fn wildcard_preview_and_runtime_verify_each_matching_path() {
        use ByRunningAppPreviewMatch::{Match, Unavailable};

        let settings = ByRunningAppSettings {
            enabled: true,
            rules: vec![ByRunningAppRule {
                enabled: true,
                name: String::new(),
                selector: ExecutableSelector::from_name("game-?.EXE").unwrap(),
                power_plan_guid: Some("pattern-plan".into()),
            }],
        };
        let processes = [
            observed_process(2, "game-a.exe", Some(r"C:\Games\game-z.exe"), Some(false)),
            observed_process(3, "game-a.exe", Some(r"C:\Games\GAME-A.EXE"), Some(false)),
            observed_process(4, "game-b.exe", Some(r"D:\Tools\game-b.exe"), Some(false)),
            observed_process(5, "game-ab.exe", Some(r"C:\Games\game-ab.exe"), Some(false)),
        ];
        let preview = preview_rule_processes(
            &settings,
            &ProcessGuardSettings::default(),
            &processes,
            1,
            1,
            |_| Some(1),
            |process| process.image_path.clone(),
        );
        assert_eq!(
            preview.rules[0]
                .iter()
                .map(|row| (row.pid, row.kind))
                .collect::<Vec<_>>(),
            [(2, Unavailable), (3, Match), (4, Match)]
        );
        let (selected, selection) = match_processes(&settings, &processes);
        let selected = selected.unwrap();
        assert!(selection.needs_retry());
        assert_eq!(preview.winner, Some(selected.rule_index));
        assert_eq!(selected.process_id, 3);
        assert_eq!(selected.target_guid, "pattern-plan");
    }

    #[test]
    fn uncertain_exact_path_is_unavailable_until_the_comparison_recovers() {
        use crate::config::executable_identity::ComparisonFixture;
        use ByRunningAppPreviewMatch::{Match, SameNameDifferentPath, Unavailable};

        let selector = ExecutableSelector::from(r"C:\Games\Game.exe");
        let target = RuleExecutable::new(&selector).unwrap();
        let process = observed_process(42, "game.exe", Some(r"C:\Games\game.exe"), Some(false));
        let guard = ProcessGuardSettings::default();
        let mut matcher = ProcessMatcher::new(
            &guard,
            1,
            1,
            |_| Some(1),
            |process: &ProcessInfo| process.image_path.clone(),
        );
        for (path, expected) in [
            (None, Unavailable),
            (Some(false), SameNameDifferentPath),
            (Some(true), Match),
        ] {
            let identity = ComparisonFixture {
                name: Some(true),
                path,
            };
            let (kind, _) = matcher
                .classify_with_identity(&process, target, &identity)
                .unwrap();
            assert_eq!(kind, expected);
        }
    }

    #[test]
    fn process_matcher_keeps_observations_with_their_process_generation() {
        use ByRunningAppPreviewMatch::{Match, Unavailable};

        let game_path = r"C:\Games\game.exe";
        let selector = ExecutableSelector::from_name("game.exe").unwrap();
        let target = RuleExecutable::new(&selector).unwrap();
        let mut process = observed_process(42, "game.exe", Some(game_path), Some(false));
        let process_guard = ProcessGuardSettings::default();
        let mut matcher = ProcessMatcher::new(
            &process_guard,
            1,
            1,
            |_| Some(1),
            |process: &ProcessInfo| process.image_path.clone(),
        );

        process.creation_time = None;
        assert_eq!(
            matcher.classify(&process, target),
            Some((Unavailable, None))
        );
        process.creation_time = Some(1);
        assert_eq!(
            matcher.classify(&process, target),
            Some((Match, Some(Path::new(game_path))))
        );
        process.creation_time = Some(2);
        process.image_path = None;
        assert_eq!(
            matcher.classify(&process, target),
            Some((Unavailable, None))
        );
    }

    #[test]
    fn name_rule_matches_unicode_case_and_preserves_observed_basename_whitespace() {
        use ByRunningAppPreviewMatch::{Match, Unavailable};

        let settings = ByRunningAppSettings {
            enabled: true,
            rules: vec![ByRunningAppRule {
                enabled: true,
                name: String::new(),
                selector: ExecutableSelector::ExactName {
                    executable_name: "éclair.exe".into(),
                },
                power_plan_guid: Some("name-plan".into()),
            }],
        };
        let spaced_path = "C:\\Games\\\u{3000}éclair.exe";
        let processes = [
            observed_process(2, "\u{3000}éclair.exe", Some(spaced_path), Some(false)),
            observed_process(3, "éclair.exe", Some(spaced_path), Some(false)),
            observed_process(4, "Éclair.exe", Some(r"C:\Games\Éclair.exe"), Some(false)),
        ];
        let preview = preview_rule_processes(
            &settings,
            &ProcessGuardSettings::default(),
            &processes,
            1,
            1,
            |_| Some(1),
            |process| process.image_path.clone(),
        );
        let rows: Vec<_> = preview.rules[0]
            .iter()
            .map(|row| (row.pid, row.kind))
            .collect();
        let (selected, selection) = match_processes(&settings, &processes);
        let selected = selected.expect("verified Unicode case match should select the rule");

        assert_eq!(rows, [(3, Unavailable), (4, Match)]);
        assert_eq!(preview.winner, Some(selected.rule_index));
        assert_eq!(selected.process_id, 4);
        assert!(selection.needs_retry());
    }

    #[test]
    fn earlier_uncertainty_defers_only_identifiable_candidates_and_preserves_the_power_winner() {
        let rule = |name: &str| ByRunningAppRule {
            enabled: true,
            name: name.into(),
            selector: ExecutableSelector::from_name(name).unwrap(),
            power_plan_guid: Some(name.into()),
        };
        let mut settings = ByRunningAppSettings {
            enabled: true,
            rules: vec![rule("first.exe"), rule("later.exe")],
        };
        let mut first = observed_process(41, "first.exe", None, Some(false));
        let mut later = observed_process(43, "later.exe", Some(r"C:\Apps\later.exe"), Some(false));
        first.session_id = Some(1);
        later.session_id = Some(1);
        let mut manager = ByRunningAppManager {
            use_catalog_for_candidate_reads: true,
            ..Default::default()
        };
        assert!(manager.selection().is_unknown());
        let update = |manager: &mut ByRunningAppManager, settings: &ByRunningAppSettings, rows| {
            let mut pass = CycleObservations::with_processes(rows).with_session_source(|| Some(1));
            manager.update(settings, &ProcessGuardSettings::default(), true, &mut pass)
        };
        let rows = vec![later.clone(), first.clone()];
        let status = update(&mut manager, &settings, rows).unwrap();
        assert_eq!(status.target_guid.as_deref(), Some("later.exe"));
        assert!(manager.observation_known());
        let selection = manager.selection();
        assert_eq!(selection.winner(), Some((43, 1)));
        assert!(selection.needs_retry());
        assert!(selection.excludes(41, Some(1), None));
        assert!(!selection.excludes(41, Some(2), None));
        assert!(selection.excludes(43, Some(1), Some(Path::new(r"c:\APPS\Later.exe"))));
        assert!(selection.excludes(43, None, None));
        assert!(!selection.excludes(43, Some(1), Some(Path::new(r"C:\Other\later.exe"))));
        assert!(!selection.excludes(45, Some(1), None));

        first.creation_time = None;
        assert!(update(&mut manager, &settings, vec![later.clone(), first.clone()]).is_none());
        assert!(manager.observation_known());
        assert!(manager.selection().is_unknown());
        first.creation_time = Some(2);
        first.image_path = Some(r"C:\Apps\first.exe".into());
        let rows = vec![later, first];
        assert_eq!(
            update(&mut manager, &settings, rows.clone())
                .unwrap()
                .target_guid
                .as_deref(),
            Some("first.exe")
        );
        assert_eq!(manager.selection().winner(), Some((41, 2)));
        assert!(!manager.selection().needs_retry());
        assert!(!manager.selection().excludes(43, Some(1), None));

        settings.rules.reverse();
        update(&mut manager, &settings, rows);
        assert_eq!(manager.selection().winner(), Some((43, 1)));
        update(&mut manager, &settings, vec![]);
        assert_eq!(manager.selection(), &RunningAppSelection::NoMatch);
    }

    #[test]
    fn manager_reads_fresh_candidate_evidence_only_until_the_first_verified_match() {
        use crate::runtime::observations::ObservationSources;

        let settings = ByRunningAppSettings {
            enabled: true,
            rules: vec![ByRunningAppRule {
                enabled: true,
                name: "Game".into(),
                selector: ExecutableSelector::from_name("game.exe").unwrap(),
                power_plan_guid: Some("game-plan".into()),
            }],
        };
        let mut pass = CycleObservations::with_sources(ObservationSources {
            current_process_id: || 1,
            current_session_id: || Some(7),
            process_entries: || {
                Ok((1..=5)
                    .map(|id| {
                        observed_process(id, "game.exe", Some(r"C:\Cached\game.exe"), Some(false))
                    })
                    .collect())
            },
            process_metadata: |row, _| row.session_id = Some(7),
            process_session_id: |id| match id {
                2 => Some(8),
                3 | 4 => Some(7),
                _ => panic!("unexpected session read for {id}"),
            },
            observed_process_executable_path: |row| match row.id {
                3 => None,
                4 => Some(r"C:\Fresh\game.exe".into()),
                id => panic!("unexpected image read for {id}"),
            },
            ..ObservationSources::default()
        });
        let mut manager = ByRunningAppManager::default();
        manager.update(&settings, &ProcessGuardSettings::default(), true, &mut pass);
        assert_eq!(
            manager.selection(),
            &RunningAppSelection::Selected {
                id: 4,
                creation_time: 1,
                path: r"C:\Fresh\game.exe".into(),
                unresolved: vec![(3, 1)],
            }
        );
    }

    #[test]
    fn matching_labels_do_not_preserve_a_replaced_process_or_an_old_session() {
        let mut settings = ByRunningAppSettings {
            enabled: true,
            rules: vec![ByRunningAppRule {
                enabled: true,
                name: "Game".into(),
                selector: ExecutableSelector::from_name("game.exe").unwrap(),
                power_plan_guid: Some("game-plan".into()),
            }],
        };
        let mut manager = ByRunningAppManager {
            use_catalog_for_candidate_reads: true,
            ..Default::default()
        };
        let mut observe = |settings: &ByRunningAppSettings, id, time, path: &str, session| {
            let mut row = observed_process(id, "game.exe", Some(path), Some(false));
            row.creation_time = Some(time);
            row.session_id = Some(session);
            let mut pass =
                CycleObservations::with_processes(vec![row]).with_session_source(|| Some(1));
            let status =
                manager.update(settings, &ProcessGuardSettings::default(), true, &mut pass);
            (status, manager.selection().winner())
        };
        let old = r"C:\Before\game.exe";
        let new = r"C:\After\game.exe";
        assert!(observe(&settings, 43, 1, old, 1).0.is_some());
        assert_eq!(observe(&settings, 43, 2, new, 1), (None, Some((43, 2))));
        assert_eq!(observe(&settings, 47, 3, new, 1), (None, Some((47, 3))));
        assert_eq!(observe(&settings, 47, 3, new, 2).1, None);
        assert_eq!(observe(&settings, 47, 3, new, 1).1, Some((47, 3)));
        settings.enabled = false;
        assert_eq!(observe(&settings, 47, 3, new, 1).1, None);
        assert_eq!(manager.selection(), &RunningAppSelection::NoMatch);
    }

    #[test]
    fn disabled_or_unconfigured_matching_is_known_without_windows_observations() {
        let mut manager = ByRunningAppManager::default();
        let mut observations = CycleObservations::default();
        for (enabled, expected) in [
            (
                false,
                Some(ByRunningAppSnapshot {
                    observation_known: true,
                    ..ByRunningAppSnapshot::default()
                }),
            ),
            (true, None),
        ] {
            let settings = ByRunningAppSettings {
                enabled,
                ..ByRunningAppSettings::default()
            };
            assert_eq!(
                manager.update(
                    &settings,
                    &ProcessGuardSettings::default(),
                    true,
                    &mut observations
                ),
                expected
            );
            assert!(manager.observation_known());
        }
    }

    #[test]
    fn only_confirmed_absence_or_earlier_match_rules_out_selection() {
        let mut manager = ByRunningAppManager::default();
        assert!(!manager.rules_out_selection(1));

        manager.selection = Some(RunningAppSelection::NoMatch);
        assert!(manager.rules_out_selection(1));
        manager.active = Some(ActiveByRunningApp {
            rule_index: 1,
            rule_name: "Rule".into(),
            process_id: 2,
            process_name: "game.exe".into(),
            target_guid: "plan".into(),
        });
        assert!(!manager.rules_out_selection(0));
        assert!(!manager.rules_out_selection(1));
        assert!(manager.rules_out_selection(2));
    }

    #[test]
    fn disabled_guard_allows_selectors_with_verified_matching_paths() {
        let path = Path::new(r"C:\Windows\System32\audiodg.exe");
        let exact = ExecutableSelector::ExactPath {
            executable_path: r"C:\Windows\System32\audiodg.exe".into(),
        };
        let other = ExecutableSelector::ExactPath {
            executable_path: r"C:\Other\audiodg.exe".into(),
        };
        let name = ExecutableSelector::from_name("audiodg.exe").unwrap();
        let pattern = ExecutableSelector::from_name("audio*.exe").unwrap();
        let exact = RuleExecutable::new(&exact).unwrap();
        let other = RuleExecutable::new(&other).unwrap();
        let mut process = observed_process(42, "audiodg.exe", path.to_str(), Some(false));
        let mut process_guard = ProcessGuardSettings::default();
        process_guard.set_enabled("audiodg.exe", false);
        let mut matcher = ProcessMatcher::new(
            &process_guard,
            1,
            1,
            |_| Some(1),
            |process: &ProcessInfo| process.image_path.clone(),
        );
        for selector in [name, pattern] {
            assert_eq!(
                matcher.classify(&process, RuleExecutable::new(&selector).unwrap()),
                Some((ByRunningAppPreviewMatch::Match, Some(path)))
            );
        }
        assert_eq!(
            matcher.classify(&process, other),
            Some((ByRunningAppPreviewMatch::SameNameDifferentPath, Some(path))),
        );
        assert_eq!(
            matcher.classify(&process, exact),
            Some((ByRunningAppPreviewMatch::Match, Some(path))),
        );
        process.is_critical = Some(true);
        assert_eq!(matcher.classify(&process, exact), None);
    }

    #[test]
    fn builtin_exclusions_cover_sensitive_windows_processes() {
        assert!(is_builtin_process_excluded("csrss.exe"));
        assert!(is_builtin_process_excluded("winlogon.exe"));
        assert!(!is_builtin_process_excluded("game.exe"));
    }
}

//! Picker suggestions include installed guard exceptions. A preview uses a fresh live catalog.
use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
};

use super::executable_identity;
use crate::{
    config::{
        builtin_process_name, ExecutableIdentity, ExecutableSelector, ExecutableValidation,
        ProcessGuardSettings,
    },
    foreground::process_list::{list_process_candidates, verified_process_executable_path},
    process_values::ProcessCandidateInfo,
    runtime::observations::CycleObservations,
};

pub(crate) fn at_launch_targets_winderust(path: &str) -> bool {
    static EXECUTABLE: LazyLock<Option<PathBuf>> =
        LazyLock::new(|| executable_identity().own_executable().ok());
    EXECUTABLE
        .as_ref()
        .is_some_and(|own_path| executable_identity().same_path(Path::new(path), own_path))
}

pub(crate) fn candidates(
    guard: &ProcessGuardSettings,
    exclusion: bool,
) -> Result<Vec<ProcessCandidateInfo>, String> {
    let mut candidates = list_process_candidates(|name| {
        (exclusion && builtin_process_name(name).is_some()) || !guard.is_enabled(name)
    })?;
    candidates.sort_by_cached_key(|candidate| {
        (candidate.name.to_lowercase(), candidate.image_path.clone())
    });
    Ok(candidates)
}

pub(crate) fn find_candidate<'a>(
    path: &str,
    mut candidates: impl Iterator<Item = &'a ProcessCandidateInfo>,
) -> Option<&'a ProcessCandidateInfo> {
    candidates.find(|info| executable_identity().same_path(&info.image_path, Path::new(path)))
}

pub(crate) struct PreviewMatch {
    pub(crate) pid: u32,
    pub(crate) name: String,
    pub(crate) path: PathBuf,
}

/// Send only display values so the picker can populate its icon rows in one pass.
pub(crate) fn visit_matches(
    selector: &ExecutableSelector,
    visit: impl FnMut(PreviewMatch),
) -> Result<(), String> {
    visit_observed_matches(selector, &mut CycleObservations::default(), visit)
}

fn visit_observed_matches(
    selector: &ExecutableSelector,
    observations: &mut CycleObservations,
    mut visit: impl FnMut(PreviewMatch),
) -> Result<(), String> {
    let identity = executable_identity();
    let processes = observations.processes_for_path_matching(|process| {
        selector.basename_may_match(&process.name, &identity)
    })?;
    let current_pid = std::process::id();
    for process in processes.iter() {
        if process.id == current_pid || process.is_critical != Some(false) {
            continue;
        }
        let Some(path) = verified_process_executable_path(process) else {
            continue;
        };
        if selector.matches_observed_path(&path, &process.name, &identity) {
            visit(PreviewMatch {
                pid: process.id,
                name: process.name.clone(),
                path: path.into_owned(),
            });
        }
    }
    Ok(())
}

#[test]
fn preview_verifies_only_candidate_names_and_skips_unknown_or_replaced_generations() {
    use crate::process_values::ProcessInfo;

    let pid = std::process::id();
    let path = Path::new(r"C:\Apps\worker.exe");
    let worker = |offset| {
        let mut p = ProcessInfo::from_entry(pid.wrapping_add(offset), 0, "worker.exe".into());
        p.image_path = Some(path.to_owned());
        p.creation_time = Some(10);
        p.is_critical = Some(false);
        p
    };
    let mut missing = worker(2);
    missing.creation_time = None;
    let mut uncertain = worker(3);
    uncertain.is_critical = None;
    let mut another = worker(4);
    another.name = "other.exe".into();
    let mut observations = CycleObservations::with_processes(vec![
        worker(0),
        worker(1),
        missing,
        uncertain,
        another,
        worker(5),
    ])
    .with_process_path_source(|p| {
        assert_eq!(p.name, "worker.exe", "noncandidate path read");
        if p.id == std::process::id().wrapping_add(5) {
            p.creation_time = Some(11);
        }
    });
    let selector = ExecutableSelector::from(r"C:\Apps\worker.exe");
    let mut matches = Vec::new();
    visit_observed_matches(&selector, &mut observations, |row| matches.push(row)).unwrap();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].pid, pid.wrapping_add(1));
    assert_eq!(matches[0].path, path);
}

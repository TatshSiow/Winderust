//! Window owner snapshots retain verified paths for this observation pass.
use super::{CycleObservations, ExecutableObservations};
use crate::{
    config::ExecutableIdentity,
    process_values::{same_process_name, ProcessInfo},
};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

impl CycleObservations {
    /// Copy the verifier before a caller borrows the process catalog from this pass.
    pub(crate) fn window_owner_reader(
        &self,
    ) -> impl FnOnce(&[ProcessInfo], Arc<BTreeSet<u32>>) -> Arc<ProtectedProcesses> + use<> {
        let verify_path = self.sources.verified_path;
        move |processes, owners| {
            ProtectedProcesses::capture(processes, None, owners, None, None, verify_path)
        }
    }

    /// Capture independent owners without consulting or populating priority history.
    pub(crate) fn protected_processes(
        &self,
        processes: &[ProcessInfo],
        owners: Arc<BTreeSet<u32>>,
    ) -> Arc<ProtectedProcesses> {
        self.window_owner_reader()(processes, owners)
    }
}

pub(crate) fn is_foreground_process(
    process_id: u32,
    executable_path: &Path,
    foreground_process_id: Option<u32>,
    foreground_executable_path: Option<&Path>,
) -> bool {
    Some(process_id) == foreground_process_id
        || foreground_executable_path
            .is_some_and(|foreground| ExecutableObservations.same_path(foreground, executable_path))
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ProtectedProcesses {
    process_ids: Arc<BTreeSet<u32>>,
    foreground_process_id: Option<u32>,
    executable_paths: Vec<PathBuf>,
    unresolved_rows: BTreeSet<usize>,
    pub(crate) window_paths_complete: bool,
}

impl ProtectedProcesses {
    pub(crate) fn capture(
        processes: &[ProcessInfo],
        foreground_process_id: Option<u32>,
        visible_window_process_ids: impl Into<Arc<BTreeSet<u32>>>,
        previous: Option<&Arc<Self>>,
        mut early_paths: Option<&mut BTreeMap<(usize, u32, u64), PathBuf>>,
        verify_path: fn(&ProcessInfo) -> Option<Cow<'_, Path>>,
    ) -> Arc<Self> {
        let process_ids = visible_window_process_ids.into();
        if let Some(previous) = previous {
            // Only the shared, enriched snapshot has a prior classification.
            debug_assert!(Arc::ptr_eq(&process_ids, &previous.process_ids));
            let mut visible = Arc::clone(previous);
            for &row in &previous.unresolved_rows {
                if let Some(path) = verify_path(&processes[row]) {
                    let updated = Arc::make_mut(&mut visible);
                    updated.unresolved_rows.remove(&row);
                    updated.executable_paths.push(path.into_owned());
                    updated.window_paths_complete =
                        updated.executable_paths.len() == process_ids.len();
                }
            }
            return visible;
        }
        let mut executable_paths = Vec::new();
        let mut unresolved_rows = BTreeSet::new();
        for (index, process) in processes.iter().enumerate() {
            if !process_ids.contains(&process.id) && foreground_process_id != Some(process.id) {
                continue;
            }
            let Some(generation) = process.creation_time else {
                continue;
            };
            let key = (index, process.id, generation);
            if let Some(paths) = &mut early_paths {
                if let Some(saved) = paths.get(&key).filter(|_| process.image_path.is_none()) {
                    executable_paths.push(saved.clone());
                    continue;
                }
            }
            if let Some(path) = verify_path(process) {
                if let Some(paths) = &mut early_paths {
                    paths.entry(key).or_insert_with(|| path.to_path_buf());
                }
                executable_paths.push(path.into_owned());
            } else {
                unresolved_rows.insert(index);
            }
        }
        Arc::new(Self {
            window_paths_complete: foreground_process_id.is_none()
                && executable_paths.len() == process_ids.len(),
            process_ids,
            foreground_process_id,
            executable_paths,
            unresolved_rows,
        })
    }

    pub(crate) fn contains(&self, process_id: u32, executable_path: &Path) -> bool {
        self.contains_with(process_id, executable_path, |left, right| {
            ExecutableObservations.same_path(left, right)
        })
    }

    pub(super) fn contains_with(
        &self,
        process_id: u32,
        path: &Path,
        same: impl Fn(&Path, &Path) -> bool,
    ) -> bool {
        self.process_ids.contains(&process_id)
            || self.foreground_process_id == Some(process_id)
            || self.executable_paths.iter().any(|owner| same(owner, path))
    }

    pub(crate) fn window_owner_ids(&self) -> &BTreeSet<u32> {
        &self.process_ids
    }

    /// Indices belong to this snapshot. A different owner of the same raw path
    /// does not change path membership.
    pub(crate) fn added_window_paths(&self, previous: &Self) -> (Vec<usize>, bool) {
        let paths = self.executable_paths.iter().map(|p| p.as_os_str());
        let old = previous.executable_paths.iter().map(|p| p.as_os_str());
        if paths.clone().eq(old.clone()) {
            return (Vec::new(), false);
        }
        let old: BTreeSet<_> = old.collect();
        let mut current = BTreeSet::new();
        let mut added = Vec::new();
        for (index, path) in paths.enumerate() {
            if current.insert(path) && !old.contains(path) {
                added.push(index);
            }
        }
        (added, !old.is_subset(&current))
    }

    /// Return path membership and whether it can be carried to the next pass.
    pub(crate) fn window_path_match(
        &self,
        path: &Path,
        subset: Option<&[usize]>,
        match_path: fn(&Path, &Path) -> (bool, bool),
    ) -> (bool, bool) {
        let mut stable = true;
        let check = |candidate: &PathBuf| {
            let (same, reusable) = match_path(candidate, path);
            stable &= reusable;
            same.then_some(reusable)
        };
        let matched = match subset {
            Some(indices) => indices
                .iter()
                .map(|&i| &self.executable_paths[i])
                .find_map(check),
            None => self.executable_paths.iter().find_map(check),
        };
        (matched.is_some(), matched.unwrap_or(stable))
    }

    /// A name match only permits a path lookup; it never establishes membership.
    pub(crate) fn may_contain(&self, process: &ProcessInfo) -> bool {
        self.process_ids.contains(&process.id)
            || self.foreground_process_id == Some(process.id)
            || process.image_path.is_some()
            || self.executable_paths.iter().any(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_none_or(|name| same_process_name(&process.name, name))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_path_changes_ignore_order_and_duplicate_owners_but_keep_raw_spelling() {
        let exact = |a: &Path, b: &Path| (a.as_os_str() == b.as_os_str(), true);
        let snapshot = |paths: &[&str]| ProtectedProcesses {
            executable_paths: paths.iter().map(PathBuf::from).collect(),
            ..Default::default()
        };
        let a = r"C:\Apps\a.exe";
        let b = r"C:\Apps\b.exe";
        let old = snapshot(&[a, b, a]);
        assert_eq!(old.added_window_paths(&old), (vec![], false));
        assert_eq!(snapshot(&[b, a]).added_window_paths(&old), (vec![], false));
        assert_eq!(snapshot(&[a]).added_window_paths(&old), (vec![], true));

        let c = r"C:\Apps\c.exe";
        let next = snapshot(&[b, c, c, a]);
        let (added, removed) = next.added_window_paths(&old);
        assert!(!removed);
        assert_eq!(added, [1]);
        assert_eq!(
            next.window_path_match(Path::new(a), Some(&added), exact),
            (false, true)
        );
        assert_eq!(
            next.window_path_match(Path::new(c), Some(&added), exact),
            (true, true)
        );
        let respelled = snapshot(&["C:/Apps/a.exe", r"C:\Apps\B.exe"]);
        assert_eq!(respelled.added_window_paths(&old), (vec![0, 1], true));
    }
}

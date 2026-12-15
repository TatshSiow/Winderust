//! Only executable-path membership can survive a focus change. Window owners,
//! process eligibility, foreground and protected children are always observed anew.
use super::{CycleObservations, Observation, ProcessInfo, ProtectedProcesses};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, LazyLock},
};

#[derive(Default)]
pub(super) struct PriorityWindows {
    previous: Option<PriorityVisibility>,
    current: Option<PriorityVisibility>,
    added: Vec<usize>,
    removed: bool,
}

pub(in crate::runtime) struct PriorityVisibility {
    visible: Arc<ProtectedProcesses>,
    catalog: Arc<[ProcessInfo]>,
    matches: Box<[Option<WindowMatch>]>,
}

#[derive(Clone, Copy)]
struct WindowMatch {
    visible: bool,
    stable: bool,
}

impl PriorityVisibility {
    fn stable_match(&self, index: usize, process: &ProcessInfo, path: &Path) -> Option<bool> {
        let result = self.matches.get(index).copied().flatten()?;
        let old = &self.catalog[index];
        (result.stable
            && old.id == process.id
            && old.creation_time.is_some()
            && old.creation_time == process.creation_time
            && old.image_path.as_deref().map(Path::as_os_str) == Some(path.as_os_str()))
        .then_some(result.visible)
    }
}

impl PriorityWindows {
    #[cfg(test)]
    pub(super) fn cached(&self, index: usize) -> Option<bool> {
        self.current.as_ref()?.matches[index].map(|result| result.visible)
    }

    fn capture(&mut self, catalog: &Arc<[ProcessInfo]>, visible: &Arc<ProtectedProcesses>) {
        if let Some(previous) = &self.previous {
            (self.added, self.removed) = visible.added_window_paths(&previous.visible);
        }
        self.current = Some(PriorityVisibility {
            visible: Arc::clone(visible),
            catalog: Arc::clone(catalog),
            matches: vec![None; catalog.len()].into_boxed_slice(),
        });
    }
}

impl CycleObservations {
    pub(in crate::runtime) fn begin_priority_visibility(
        &mut self,
        previous: Option<PriorityVisibility>,
    ) {
        self.priority_windows.previous = previous;
    }

    pub(in crate::runtime) fn take_priority_visibility(&mut self) -> Option<PriorityVisibility> {
        self.priority_windows.previous = None;
        self.priority_windows.current.take()
    }

    pub(crate) fn priority_visible_processes(
        &mut self,
        processes: &Arc<[ProcessInfo]>,
        enabled: bool,
    ) -> Result<Arc<ProtectedProcesses>, String> {
        if !enabled {
            static DISABLED: LazyLock<Arc<ProtectedProcesses>> = LazyLock::new(Arc::default);
            return Ok(Arc::clone(&DISABLED));
        }
        let owners = self.visible_window_process_ids()?;
        Ok(self.visible_apps_for_owners(processes, owners))
    }

    /// Only the complete catalog and this pass's observed owners can share path matches.
    pub(crate) fn visible_apps_for_owners(
        &mut self,
        processes: &Arc<[ProcessInfo]>,
        owners: Arc<BTreeSet<u32>>,
    ) -> Arc<ProtectedProcesses> {
        let shared_catalog = self.process_paths_enriched
            && matches!(&self.visible_window_process_ids, Observation::Available(current) if Arc::ptr_eq(current, &owners))
            && matches!(&self.processes, Observation::Available(current) if Arc::ptr_eq(current, processes));
        if let Some(cache) = self
            .priority_windows
            .current
            .as_ref()
            .filter(|_| shared_catalog)
        {
            return Arc::clone(&cache.visible);
        }
        let visible = Arc::new(ProtectedProcesses::capture(processes, false, None, owners));
        if shared_catalog {
            self.priority_windows.capture(processes, &visible);
        }
        visible
    }

    pub(crate) fn process_window_flags(
        &mut self,
        index: usize,
        process: &ProcessInfo,
        path: &Path,
        foreground_id: Option<u32>,
        foreground_path: Option<&Path>,
        visible: Option<&ProtectedProcesses>,
    ) -> (bool, bool) {
        let focused =
            self.priority_foreground_match(foreground_id, foreground_path, index, process, path);
        let windowed = !focused
            && visible
                .is_some_and(|windows| self.priority_visible_match(windows, index, process, path));
        (focused, windowed)
    }

    pub(crate) fn priority_visible_match(
        &mut self,
        visible: &ProtectedProcesses,
        index: usize,
        process: &ProcessInfo,
        path: &Path,
    ) -> bool {
        let windows = &mut self.priority_windows;
        let Some(cache) = &mut windows.current else {
            return visible.contains(process.id, path);
        };
        if !std::ptr::eq(cache.visible.as_ref(), visible)
            || !Self::same_catalog_row(&cache.catalog, index, process, path)
        {
            return visible.contains(process.id, path);
        }
        cache.matches[index]
            .get_or_insert_with(|| {
                if visible.window_owner_ids().contains(&process.id) {
                    return WindowMatch {
                        visible: true,
                        stable: false,
                    };
                }
                let previous = windows
                    .previous
                    .as_ref()
                    .and_then(|old| old.stable_match(index, process, path));
                // A negative can only change on an addition. A positive needs
                // another search if a path that supported it could have left.
                let subset = match previous {
                    Some(true) if !windows.removed => {
                        return WindowMatch {
                            visible: true,
                            stable: true,
                        }
                    }
                    Some(false) => Some(windows.added.as_slice()),
                    _ => None,
                };
                let (visible, stable) = visible.window_path_match(path, subset);
                WindowMatch { visible, stable }
            })
            .visible
    }
}

#[cfg(test)]
mod tests;

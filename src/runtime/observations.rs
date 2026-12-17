use std::{
    borrow::Cow,
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    config::PriorityChildProtectionSettings,
    process_values::{ForegroundProcess, ProcessCpuSample, ProcessInfo},
};

pub(crate) mod activity;
mod catalog_facts;
mod cpu_history;
pub(crate) mod cpu_samples;
pub(crate) mod dashboard_samples;
pub(crate) mod tcp_activity;
mod window_owners;

use cpu_history::sample_workload;
pub(crate) use cpu_history::{
    process_cpu_demand_percent, process_cpu_time_percent, ForegroundCpuHistory,
};
pub(crate) use window_owners::{is_foreground_process, ProtectedProcesses};

pub(crate) type AdaptiveWorkload = Arc<BTreeMap<u32, u64>>;

/// Read-only executable comparisons for a policy decision. No launch or self lookup.
pub(crate) struct ExecutableObservations;

mod priority_windows;
pub(crate) mod process_list;
use priority_windows::PriorityWindows;

struct PriorityFocus {
    process_id: u32,
    path: PathBuf,
    matches: Box<[Option<bool>]>,
}

pub(crate) struct PriorityChildProcesses {
    focused: Option<Arc<BTreeSet<u32>>>,
    visible: Option<Arc<BTreeSet<u32>>>,
}

impl PriorityChildProcesses {
    pub(crate) fn contains(&self, process_id: u32) -> bool {
        self.focused
            .iter()
            .chain(&self.visible)
            .any(|ids| ids.contains(&process_id))
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ObservationAvailability {
    NotRequested,
    Available,
    Unavailable,
}

#[derive(Debug)]
enum Observation<T> {
    NotRequested,
    Available(T),
    Unavailable(String),
}

#[cfg(test)]
impl<T> Observation<T> {
    fn availability(&self) -> ObservationAvailability {
        match self {
            Self::NotRequested => ObservationAvailability::NotRequested,
            Self::Available(_) => ObservationAvailability::Available,
            Self::Unavailable(_) => ObservationAvailability::Unavailable,
        }
    }
}

/// Copy only these read functions before the classifier borrows the pass.
#[derive(Clone, Copy)]
pub(crate) struct PriorityTargetReads {
    pub(crate) session: fn(u32) -> Option<u32>,
    pub(crate) helper: fn(u32) -> bool,
    pub(crate) path: fn(&ProcessInfo) -> Option<Cow<'_, Path>>,
}

impl ObservationSources {
    pub(crate) fn priority_target_reads(&self) -> PriorityTargetReads {
        PriorityTargetReads {
            session: self.process_session_id,
            helper: self.is_helper_process,
            path: self.verified_path,
        }
    }
}

/// The pass requests only the facts its consumers need. Providers own OS access.
#[derive(Clone, Copy)]
pub(crate) struct ObservationSources {
    pub(crate) process_entries: fn() -> Result<Vec<ProcessInfo>, String>,
    pub(crate) process_metadata: fn(&mut ProcessInfo, bool),
    pub(crate) enrich_process_path: fn(&mut ProcessInfo),
    pub(crate) process_ancestry: fn(u32) -> Result<Vec<ProcessInfo>, String>,
    pub(crate) verified_path: fn(&ProcessInfo) -> Option<Cow<'_, Path>>,
    pub(crate) observed_process_executable_path: fn(&ProcessInfo) -> Option<PathBuf>,
    pub(crate) priority_path_match: fn(&Path, &Path) -> (bool, bool),
    pub(crate) process_cpu_times: fn(u32) -> Option<(u64, u64)>,
    pub(crate) logical_processor_count: fn() -> usize,
    pub(crate) foreground_process_id: fn() -> Option<u32>,
    pub(crate) process_from_id: fn(u32) -> Option<ForegroundProcess>,
    pub(crate) visible_window_process_ids: fn() -> Option<BTreeSet<u32>>,
    pub(crate) top_level_window_process_ids: fn() -> BTreeSet<u32>,
    pub(crate) cpu_topology: fn() -> Result<crate::cpu_topology::CpuTopology, String>,
    pub(crate) service_process_ids: fn() -> Result<BTreeSet<u32>, String>,
    pub(crate) active_audio_process_ids: fn() -> Result<BTreeSet<u32>, String>,
    pub(crate) current_process_id: fn() -> u32,
    pub(crate) process_session_id: fn(u32) -> Option<u32>,
    pub(crate) is_helper_process: fn(u32) -> bool,
    pub(crate) current_session_id: fn() -> Option<u32>,
}

/// Read-side Windows observations shared only within one runtime reconciliation pass.
///
/// Cached observations select policy targets but never authorize a mutation. Feature managers
/// still reopen and revalidate each process immediately before applying a Windows change.
pub(crate) struct CycleObservations {
    sources: ObservationSources,
    processes: Observation<Arc<[ProcessInfo]>>,
    // Remember the first metadata attempt per PID until the full catalog is filled.
    partial_process_metadata: Option<BTreeSet<u32>>,
    // Keep scoped path results separate from the metadata-only catalog until full enrichment.
    sparse_process_paths: BTreeMap<usize, ProcessInfo>,
    process_paths_enriched: bool,
    foreground_ancestry: Observation<Arc<[ProcessInfo]>>,
    adaptive_workload: Option<AdaptiveWorkload>,
    adaptive_cpu_sample: Option<Option<ProcessCpuSample>>,
    foreground_process_id: Observation<Option<u32>>,
    foreground_process: Observation<Option<ForegroundProcess>>,
    visible_window_process_ids: Observation<Arc<BTreeSet<u32>>>,
    priority_focus: Option<PriorityFocus>,
    foreground_row: Option<usize>,
    priority_windows: PriorityWindows,
    catalog_facts: catalog_facts::CatalogFacts,
    reuse_priority_checks: bool,
    priority_check_reused: bool,
    top_level_window_process_ids: Observation<Arc<BTreeSet<u32>>>,
    active_audio_process_ids: OnceCell<Option<BTreeSet<u32>>>,
    current_session_id: OnceCell<Option<u32>>,
    priority_focused_children: Option<Arc<BTreeSet<u32>>>,
    priority_visible_children: Option<Arc<BTreeSet<u32>>>,
    cpu_topology: Observation<Arc<crate::cpu_topology::CpuTopology>>,
    service_process_ids: Observation<Arc<BTreeSet<u32>>>,
}

fn enrich_observed_path(
    process: &mut ProcessInfo,
    enrich: fn(&mut ProcessInfo),
    index: usize,
    priority_windows: &mut PriorityWindows,
) {
    let captured = process.creation_time;
    enrich(process);
    if process.creation_time != captured {
        // A confirmed replacement invalidates early evidence before we restore
        // the catalog identity. An unreadable creation time proves no such change.
        if let (Some(old), Some(_)) = (captured, process.creation_time) {
            priority_windows.discard_early_path(index, process.id, old);
        }
        // Defer the new identity until the next cycle, including after a failed first read.
        process.creation_time = captured;
        process.image_path = None;
        process.user_name = None;
        process.is_service_account = None;
        process.is_critical = None;
        process.can_set_information = false;
    }
}

impl CycleObservations {
    pub(crate) fn service_process_ids(&mut self) -> Result<Arc<BTreeSet<u32>>, String> {
        if matches!(self.service_process_ids, Observation::NotRequested) {
            self.service_process_ids = match (self.sources.service_process_ids)() {
                Ok(ids) => Observation::Available(Arc::new(ids)),
                Err(error) => Observation::Unavailable(error),
            };
        }
        match &self.service_process_ids {
            Observation::Available(ids) => Ok(Arc::clone(ids)),
            Observation::Unavailable(error) => Err(error.clone()),
            Observation::NotRequested => unreachable!("service processes were just observed"),
        }
    }

    pub(crate) fn active_audio_process_ids(&self) -> Option<&BTreeSet<u32>> {
        self.active_audio_process_ids
            .get_or_init(|| (self.sources.active_audio_process_ids)().ok())
            .as_ref()
    }

    pub(crate) fn priority_target_reads(&self) -> PriorityTargetReads {
        self.sources.priority_target_reads()
    }

    pub(crate) fn current_process_id(&self) -> u32 {
        (self.sources.current_process_id)()
    }

    pub(crate) fn process_session_id(&self, id: u32) -> Option<u32> {
        (self.sources.process_session_id)(id)
    }

    /// Recheck the observed generation even when the catalog already contains an image path.
    pub(crate) fn observed_process_executable_path(
        &self,
        process: &ProcessInfo,
    ) -> Option<PathBuf> {
        (self.sources.observed_process_executable_path)(process)
    }

    pub(crate) fn current_session_id(&self) -> Option<u32> {
        *self
            .current_session_id
            .get_or_init(self.sources.current_session_id)
    }

    /// Only use evidence already captured this pass. A missing generation is inconclusive.
    pub(crate) fn process_generation_lost(&self, (pid, creation_time): (u32, u64)) -> Option<bool> {
        let Observation::Available(rows) = &self.processes else {
            return None;
        };
        match rows.iter().find(|row| row.id == pid) {
            Some(row) => row.creation_time.map(|observed| observed != creation_time),
            None => Some(true),
        }
    }

    pub(crate) fn session_read_failed(&self) -> bool {
        self.current_session_id.get() == Some(&None)
    }

    pub(crate) fn with_sources(sources: ObservationSources) -> Self {
        Self {
            sources,
            processes: Observation::NotRequested,
            partial_process_metadata: Some(BTreeSet::new()),
            sparse_process_paths: BTreeMap::new(),
            process_paths_enriched: false,
            foreground_ancestry: Observation::NotRequested,
            adaptive_workload: None,
            adaptive_cpu_sample: None,
            foreground_process_id: Observation::NotRequested,
            foreground_process: Observation::NotRequested,
            visible_window_process_ids: Observation::NotRequested,
            priority_focus: None,
            foreground_row: None,
            priority_windows: PriorityWindows::default(),
            catalog_facts: Default::default(),
            reuse_priority_checks: false,
            priority_check_reused: false,
            top_level_window_process_ids: Observation::NotRequested,
            active_audio_process_ids: OnceCell::new(),
            current_session_id: OnceCell::new(),
            priority_focused_children: None,
            priority_visible_children: None,
            cpu_topology: Observation::NotRequested,
            service_process_ids: Observation::NotRequested,
        }
    }

    /// Capture the window facts before selection. An unavailable window set stays
    /// unavailable so each policy can apply its existing pause or release rules.
    pub(crate) fn capture_priority_windows(&mut self, visible: bool) {
        self.foreground_process_id();
        if visible {
            self.capture_visible_window_process_ids();
        }
    }

    pub(crate) fn set_reuse_priority_checks(&mut self, enabled: bool) {
        self.reuse_priority_checks = enabled;
    }

    pub(crate) fn reuse_priority_checks(&self) -> bool {
        self.reuse_priority_checks && self.priority_observations_known()
    }

    pub(crate) fn note_priority_check_reused(&mut self) {
        self.priority_check_reused = true;
    }

    pub(crate) fn priority_check_reused(&self) -> bool {
        self.priority_check_reused
    }

    pub(crate) fn priority_observations_known(&self) -> bool {
        matches!(self.foreground_process_id, Observation::Available(Some(_)))
            && !matches!(self.visible_window_process_ids, Observation::Unavailable(_))
            && !matches!(self.service_process_ids, Observation::Unavailable(_))
    }

    /// Reuse only the row position. Always verify the image from the supplied snapshot.
    pub(crate) fn foreground_path_in<'a>(
        &mut self,
        processes: &'a [ProcessInfo],
        id: u32,
    ) -> Option<Cow<'a, Path>> {
        let row = self
            .foreground_row
            .filter(|&index| processes.get(index).is_some_and(|process| process.id == id))
            .or_else(|| processes.iter().position(|process| process.id == id));
        self.foreground_row = row;
        (self.sources.verified_path)(&processes[row?])
    }

    /// A single focus group can span many PIDs. Compare its path once per row,
    /// even if several policies need the group in the same pass.
    pub(crate) fn priority_foreground_match(
        &mut self,
        foreground_id: Option<u32>,
        foreground_path: Option<&Path>,
        index: usize,
        process: &ProcessInfo,
        path: &Path,
    ) -> bool {
        let check = || is_foreground_process(process.id, path, foreground_id, foreground_path);
        let (Some(id), Some(focused), Observation::Available(catalog)) =
            (foreground_id, foreground_path, &self.processes)
        else {
            return check();
        };
        if !self.process_paths_enriched || !Self::same_catalog_row(catalog, index, process, path) {
            return check();
        }
        let cache = self.priority_focus.get_or_insert_with(|| PriorityFocus {
            process_id: id,
            path: focused.to_owned(),
            matches: vec![None; catalog.len()].into_boxed_slice(),
        });
        if cache.process_id != id || cache.path.as_os_str() != focused.as_os_str() {
            return check();
        }
        *cache.matches[index].get_or_insert_with(check)
    }

    fn is_priority_catalog_row(&self, index: usize, process: &ProcessInfo) -> bool {
        self.process_paths_enriched
            && matches!(&self.processes, Observation::Available(catalog)
                if catalog.get(index).is_some_and(|row| std::ptr::eq(row, process)))
    }

    fn same_catalog_row(
        catalog: &[ProcessInfo],
        index: usize,
        process: &ProcessInfo,
        path: &Path,
    ) -> bool {
        catalog
            .get(index)
            .is_some_and(|row| std::ptr::eq(row, process))
            && process.image_path.as_deref().map(Path::as_os_str) == Some(path.as_os_str())
    }

    pub(crate) fn priority_child_protection(
        &mut self,
        settings: PriorityChildProtectionSettings,
        processes: &[ProcessInfo],
        foreground_process_id: Option<u32>,
        visible_processes: &ProtectedProcesses,
    ) -> PriorityChildProcesses {
        let focused = foreground_process_id
            .filter(|_| settings.focused_app_children)
            .map(|id| {
                Arc::clone(self.priority_focused_children.get_or_insert_with(|| {
                    let mut group = foreground_process_group_ids(processes, Some(id));
                    group.remove(&id);
                    Arc::new(group)
                }))
            });
        let window_owners = visible_processes.window_owner_ids();
        let visible =
            (settings.visible_window_app_children && !window_owners.is_empty()).then(|| {
                Arc::clone(self.priority_visible_children.get_or_insert_with(|| {
                    if window_owners.len() == 1
                        && window_owners.first().copied() == foreground_process_id
                    {
                        if let Some(children) = &focused {
                            return Arc::clone(children);
                        }
                    }
                    Arc::new(visible_window_descendants(processes, window_owners))
                }))
            });
        PriorityChildProcesses { focused, visible }
    }

    #[cfg(test)]
    pub(crate) fn with_processes(processes: Vec<ProcessInfo>) -> Self {
        Self {
            sources: ObservationSources {
                enrich_process_path: |_| {},
                service_process_ids: || Ok(BTreeSet::new()),
                ..ObservationSources::default()
            },
            processes: Observation::Available(Arc::from(processes)),
            partial_process_metadata: None,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn set_service_process_ids_source(
        &mut self,
        source: fn() -> Result<BTreeSet<u32>, String>,
    ) {
        self.sources.service_process_ids = source;
    }

    #[cfg(test)]
    pub(crate) fn with_service_process_ids(mut self, ids: BTreeSet<u32>) -> Self {
        self.service_process_ids = Observation::Available(Arc::new(ids));
        self
    }

    #[cfg(test)]
    pub(crate) fn with_foreground_source(mut self, source: fn() -> Option<u32>) -> Self {
        self.sources.foreground_process_id = source;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_session_source(mut self, source: fn() -> Option<u32>) -> Self {
        self.sources.current_session_id = source;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_process_session_source(mut self, source: fn(u32) -> Option<u32>) -> Self {
        self.sources.process_session_id = source;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_audio_source(
        mut self,
        source: fn() -> Result<BTreeSet<u32>, String>,
    ) -> Self {
        self.sources.active_audio_process_ids = source;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_process_path_source(mut self, source: fn(&mut ProcessInfo)) -> Self {
        self.sources.enrich_process_path = source;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_adaptive_cpu_sample(
        processes: Vec<ProcessInfo>,
        foreground_id: Option<u32>,
        sample: Option<ProcessCpuSample>,
    ) -> Self {
        Self {
            foreground_process_id: Observation::Available(foreground_id),
            adaptive_cpu_sample: Some(sample),
            ..Self::with_processes(processes)
        }
    }

    #[cfg(test)]
    pub(crate) fn with_visible_windows(mut self, process_ids: BTreeSet<u32>) -> Self {
        self.visible_window_process_ids = Observation::Available(Arc::new(process_ids));
        self.priority_windows = PriorityWindows::default();
        self.priority_visible_children = None;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_visible_window_source(
        mut self,
        source: fn() -> Option<BTreeSet<u32>>,
    ) -> Self {
        self.sources.visible_window_process_ids = source;
        self
    }

    pub(crate) fn cpu_topology(&mut self) -> Result<Arc<crate::cpu_topology::CpuTopology>, String> {
        if matches!(self.cpu_topology, Observation::NotRequested) {
            self.cpu_topology = match (self.sources.cpu_topology)() {
                Ok(topology) => Observation::Available(Arc::new(topology)),
                Err(error) => Observation::Unavailable(error),
            };
        }
        match &self.cpu_topology {
            Observation::Available(topology) => Ok(Arc::clone(topology)),
            Observation::Unavailable(error) => Err(error.clone()),
            Observation::NotRequested => unreachable!("CPU topology observation was initialized"),
        }
    }

    pub(crate) fn adaptive_workload(&mut self, processes: &[ProcessInfo]) -> AdaptiveWorkload {
        let root = self.foreground_process_id();
        Arc::clone(self.adaptive_workload.get_or_insert_with(|| {
            let ids = foreground_process_group_ids(processes, root);
            Arc::new(
                processes
                    .iter()
                    .filter(|p| ids.contains(&p.id))
                    .filter_map(|p| p.creation_time.map(|creation| (p.id, creation)))
                    .collect(),
            )
        }))
    }

    pub(crate) fn foreground_cpu_usage(
        &mut self,
        history: &mut ForegroundCpuHistory,
        workload: AdaptiveWorkload,
    ) -> Option<f32> {
        let sample = self.adaptive_cpu_sample(&workload);
        history.update(workload, sample, self.sources.logical_processor_count)
    }

    pub(crate) fn adaptive_cpu_sample(
        &mut self,
        workload: &BTreeMap<u32, u64>,
    ) -> Option<ProcessCpuSample> {
        *self
            .adaptive_cpu_sample
            .get_or_insert_with(|| sample_workload(workload, self.sources.process_cpu_times))
    }

    pub(crate) fn foreground_process_ancestry(
        &mut self,
        foreground_id: u32,
    ) -> Result<Arc<[ProcessInfo]>, String> {
        if !matches!(self.processes, Observation::NotRequested) {
            return self.processes();
        }
        if matches!(self.foreground_ancestry, Observation::NotRequested) {
            self.foreground_ancestry = match (self.sources.process_ancestry)(foreground_id) {
                Ok(processes) => Observation::Available(Arc::from(processes)),
                Err(error) => Observation::Unavailable(error),
            };
        }
        match &self.foreground_ancestry {
            Observation::Available(processes) => Ok(Arc::clone(processes)),
            Observation::Unavailable(error) => Err(error.clone()),
            Observation::NotRequested => unreachable!("foreground ancestry was just observed"),
        }
    }

    fn ensure_process_entries(&mut self) -> Result<(), String> {
        if matches!(self.processes, Observation::NotRequested) {
            self.processes = match (self.sources.process_entries)() {
                Ok(processes) => Observation::Available(Arc::from(processes)),
                Err(error) => Observation::Unavailable(error),
            };
        }

        match &self.processes {
            Observation::Available(_) => Ok(()),
            Observation::Unavailable(error) => Err(error.clone()),
            Observation::NotRequested => unreachable!("process observation was just requested"),
        }
    }

    pub(crate) fn processes(&mut self) -> Result<Arc<[ProcessInfo]>, String> {
        self.complete_processes(false)
    }

    pub(crate) fn processes_with_paths(&mut self) -> Result<Arc<[ProcessInfo]>, String> {
        self.complete_processes(true)
    }

    fn complete_processes(&mut self, with_paths: bool) -> Result<Arc<[ProcessInfo]>, String> {
        self.ensure_process_entries()?;
        let Observation::Available(processes) = &mut self.processes else {
            unreachable!("process observation just succeeded")
        };
        let observed = self.partial_process_metadata.take();
        let read_paths = with_paths && !self.process_paths_enriched;
        if observed.is_some() || read_paths {
            for (index, process) in Arc::make_mut(processes).iter_mut().enumerate() {
                if observed
                    .as_ref()
                    .is_some_and(|rows| !rows.contains(&process.id))
                {
                    (self.sources.process_metadata)(process, read_paths);
                } else if read_paths {
                    if let Some(cached) = self.sparse_process_paths.remove(&index) {
                        *process = cached;
                    } else {
                        enrich_observed_path(
                            process,
                            self.sources.enrich_process_path,
                            index,
                            &mut self.priority_windows,
                        );
                    }
                }
            }
        }
        self.process_paths_enriched |= read_paths;
        Ok(Arc::clone(processes))
    }

    /// Selects candidates using snapshot names and PIDs before reading metadata and paths.
    pub(crate) fn processes_for_path_matching(
        &mut self,
        mut is_candidate: impl FnMut(&ProcessInfo) -> bool,
    ) -> Result<Cow<'_, [ProcessInfo]>, String> {
        self.ensure_process_entries()?;
        let Observation::Available(processes) = &mut self.processes else {
            unreachable!("process observation just succeeded")
        };
        if self.process_paths_enriched {
            return Ok(Cow::Borrowed(processes));
        }

        let mut candidate_with_path = |index, process: &ProcessInfo| {
            self.sparse_process_paths
                .entry(index)
                .or_insert_with(|| {
                    let mut candidate = process.clone();
                    enrich_observed_path(
                        &mut candidate,
                        self.sources.enrich_process_path,
                        index,
                        &mut self.priority_windows,
                    );
                    candidate
                })
                .clone()
        };
        let candidates = if let Some(observed) = &mut self.partial_process_metadata {
            let mut candidates = Vec::new();
            for (index, process) in Arc::make_mut(processes).iter_mut().enumerate() {
                if is_candidate(process) {
                    if observed.insert(process.id) {
                        (self.sources.process_metadata)(process, false);
                    }
                    candidates.push(candidate_with_path(index, process));
                }
            }
            candidates
        } else {
            processes
                .iter()
                .enumerate()
                .filter(|(_, process)| is_candidate(process))
                .map(|(index, process)| candidate_with_path(index, process))
                .collect()
        };
        Ok(Cow::Owned(candidates))
    }

    pub(crate) fn foreground_process_id(&mut self) -> Option<u32> {
        if matches!(self.foreground_process_id, Observation::NotRequested) {
            self.foreground_process_id =
                Observation::Available((self.sources.foreground_process_id)());
        }

        match self.foreground_process_id {
            Observation::Available(process_id) => process_id,
            Observation::Unavailable(_) | Observation::NotRequested => {
                unreachable!("foreground process ID collection cannot report an error")
            }
        }
    }

    pub(crate) fn foreground_process(&mut self) -> Option<ForegroundProcess> {
        if matches!(self.foreground_process, Observation::NotRequested) {
            let process = self
                .foreground_process_id()
                .and_then(self.sources.process_from_id);
            self.foreground_process = Observation::Available(process);
        }

        match &self.foreground_process {
            Observation::Available(process) => process.clone(),
            Observation::Unavailable(_) | Observation::NotRequested => {
                unreachable!("foreground process collection cannot report an error")
            }
        }
    }

    pub(crate) fn noncritical_foreground_process(&mut self) -> Option<ForegroundProcess> {
        self.foreground_process()
            .filter(|process| process.is_critical == Some(false))
    }

    pub(crate) fn cached_foreground_executable_path(&self) -> Option<&Path> {
        match &self.foreground_process {
            Observation::Available(Some(process)) if process.executable_path.is_absolute() => {
                Some(&process.executable_path)
            }
            _ => None,
        }
    }

    fn capture_visible_window_process_ids(&mut self) {
        if matches!(self.visible_window_process_ids, Observation::NotRequested) {
            self.visible_window_process_ids = match (self.sources.visible_window_process_ids)() {
                Some(process_ids) => Observation::Available(Arc::new(process_ids)),
                None => Observation::Unavailable("Visible windows are unavailable.".to_owned()),
            };
        }
    }

    pub(crate) fn visible_window_process_ids(&mut self) -> Result<Arc<BTreeSet<u32>>, String> {
        self.capture_visible_window_process_ids();
        match &self.visible_window_process_ids {
            Observation::Available(process_ids) => Ok(Arc::clone(process_ids)),
            Observation::Unavailable(error) => Err(error.clone()),
            Observation::NotRequested => {
                unreachable!("visible-window observation was just requested")
            }
        }
    }

    pub(crate) fn top_level_window_process_ids(&mut self) -> Arc<BTreeSet<u32>> {
        if matches!(self.top_level_window_process_ids, Observation::NotRequested) {
            self.top_level_window_process_ids =
                Observation::Available(Arc::new((self.sources.top_level_window_process_ids)()));
        }

        match &self.top_level_window_process_ids {
            Observation::Available(process_ids) => Arc::clone(process_ids),
            Observation::Unavailable(_) | Observation::NotRequested => {
                unreachable!("top-level window collection cannot report an error")
            }
        }
    }

    #[cfg(test)]
    fn availability(&self) -> ObservationAvailabilitySnapshot {
        ObservationAvailabilitySnapshot {
            processes: self.processes.availability(),
            foreground_process_id: self.foreground_process_id.availability(),
            foreground_process: self.foreground_process.availability(),
            visible_window_process_ids: self.visible_window_process_ids.availability(),
            top_level_window_process_ids: self.top_level_window_process_ids.availability(),
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ObservationAvailabilitySnapshot {
    processes: ObservationAvailability,
    foreground_process_id: ObservationAvailability,
    foreground_process: ObservationAvailability,
    visible_window_process_ids: ObservationAvailability,
    top_level_window_process_ids: ObservationAvailability,
}

/// Unknown or stale ancestry does not establish membership in the current workload.
pub(crate) fn foreground_process_group_ids(
    processes: &[ProcessInfo],
    root: Option<u32>,
) -> BTreeSet<u32> {
    let Some(root) = root else {
        return BTreeSet::new();
    };
    let Some(root_created) = processes
        .iter()
        .rev()
        .find(|process| process.id == root)
        .and_then(|process| process.creation_time)
    else {
        return BTreeSet::new();
    };
    if !processes.iter().any(|child| {
        child.parent_id == Some(root)
            && child.id != root
            && child
                .creation_time
                .is_some_and(|created| created >= root_created)
    }) {
        return BTreeSet::from([root]);
    }
    let by_id = processes
        .iter()
        .map(|process| (process.id, process))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut group = BTreeSet::from([root]);
    let mut pending = vec![root];
    // Scanning small families costs less than building the complete ancestry index.
    for _ in 0..16 {
        let Some(parent) = pending.pop() else {
            return group;
        };
        let parent_created = by_id[&parent].creation_time;
        for child in processes {
            if child.parent_id == Some(parent)
                && valid_child_generation(child, parent_created)
                && group.insert(child.id)
            {
                pending.push(child.id);
            }
        }
    }
    if pending.is_empty() {
        return group;
    }
    extend_process_group_from_index(processes, &by_id, pending, &mut group);
    group
}

fn visible_window_descendants(
    processes: &[ProcessInfo],
    window_owners: &BTreeSet<u32>,
) -> BTreeSet<u32> {
    if window_owners.len() == 1 {
        let root = window_owners.first().copied();
        let mut group = foreground_process_group_ids(processes, root);
        group.retain(|id| !window_owners.contains(id));
        return group;
    }
    let by_id = processes
        .iter()
        .map(|process| (process.id, process))
        .collect::<BTreeMap<_, _>>();
    let pending: Vec<_> = window_owners
        .iter()
        .copied()
        .filter(|id| {
            by_id
                .get(id)
                .is_some_and(|process| process.creation_time.is_some())
        })
        .collect();
    let mut group = pending.iter().copied().collect();
    extend_process_group_from_index(processes, &by_id, pending, &mut group);
    group.retain(|id| !window_owners.contains(id));
    group
}

fn valid_child_generation(child: &ProcessInfo, parent_created: Option<u64>) -> bool {
    child
        .creation_time
        .zip(parent_created)
        .is_some_and(|(child, parent)| child >= parent)
}

fn extend_process_group_from_index(
    processes: &[ProcessInfo],
    by_id: &BTreeMap<u32, &ProcessInfo>,
    mut pending: Vec<u32>,
    group: &mut BTreeSet<u32>,
) {
    let mut children = processes
        .iter()
        .filter_map(|process| process.parent_id.map(|parent| (parent, process)))
        .collect::<Vec<_>>();
    children.sort_by_key(|(parent, _)| *parent);
    while let Some(parent) = pending.pop() {
        let parent_created = by_id[&parent].creation_time;
        let first = children.partition_point(|(parent_id, _)| *parent_id < parent);
        for (_, child) in children[first..]
            .iter()
            .take_while(|(parent_id, _)| *parent_id == parent)
        {
            if valid_child_generation(child, parent_created) && group.insert(child.id) {
                pending.push(child.id);
            }
        }
    }
}

#[cfg(test)]
impl CycleObservations {
    pub(super) fn with_ancestry(mut self, result: Result<Arc<[ProcessInfo]>, &str>) -> Self {
        self.foreground_ancestry = match result {
            Ok(rows) => Observation::Available(rows),
            Err(error) => Observation::Unavailable(error.to_owned()),
        };
        self
    }

    pub(super) fn with_foreground_sample(
        mut self,
        id: u32,
        sample: Option<ProcessCpuSample>,
    ) -> Self {
        self.foreground_process_id = Observation::Available(Some(id));
        self.adaptive_cpu_sample = Some(sample);
        self
    }

    pub(super) fn with_placement_catalog(rows: Vec<ProcessInfo>, foreground: u32) -> Self {
        let mut pass = Self::with_processes(rows);
        pass.foreground_process_id = Observation::Available(Some(foreground));
        pass.sources.visible_window_process_ids = || Some(BTreeSet::new());
        pass.sources.cpu_topology = || Ok(crate::cpu_topology::test_topology());
        pass
    }

    pub(super) fn catalog_availability(&self) -> ObservationAvailability {
        self.processes.availability()
    }

    pub(super) fn adaptive_workload_requested(&self) -> bool {
        self.adaptive_workload.is_some()
    }

    pub(super) fn adaptive_sample_requested(&self) -> bool {
        self.adaptive_cpu_sample.is_some()
    }

    pub(super) fn paths_enriched(&self) -> bool {
        self.process_paths_enriched
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::{
        path::PathBuf,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Mutex,
        },
    };

    use super::*;

    pub(in crate::runtime) static TEST_LOCK: Mutex<()> = Mutex::new(());
    static PROCESS_CALLS: AtomicUsize = AtomicUsize::new(0);
    static PROCESS_PATH_CALLS: AtomicUsize = AtomicUsize::new(0);
    static FOREGROUND_ID_CALLS: AtomicUsize = AtomicUsize::new(0);
    static FOREGROUND_PROCESS_CALLS: AtomicUsize = AtomicUsize::new(0);
    static VISIBLE_WINDOW_CALLS: AtomicUsize = AtomicUsize::new(0);
    static TOP_LEVEL_WINDOW_CALLS: AtomicUsize = AtomicUsize::new(0);
    static TOPOLOGY_CALLS: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn group_samples_require_every_exact_member() {
        let group = BTreeMap::from([(1, 10), (2, 20)]);
        assert!(sample_workload(&group, |id| (id == 1).then_some((10, 100))).is_none());
        assert!(sample_workload(&group, |id| Some((u64::from(id) * 10 + 1, 100))).is_none());
        assert_eq!(
            sample_workload(&group, |id| Some((u64::from(id) * 10, u64::from(id) * 100)))
                .unwrap()
                .cpu_time_100ns,
            300
        );
    }

    #[test]
    fn service_inventory_reuses_the_first_result_until_the_next_pass() {
        for source in [(|| Ok(BTreeSet::from([101]))) as fn() -> _, || {
            Err("Service enumeration failed in test".to_owned())
        }] {
            let mut observations = CycleObservations::default();
            observations.set_service_process_ids_source(source);
            let first = observations.service_process_ids();
            observations.set_service_process_ids_source(|| panic!("inventory already read"));
            assert_eq!(observations.service_process_ids(), first);
        }
    }

    fn topology() -> Result<crate::cpu_topology::CpuTopology, String> {
        use crate::cpu_topology::{CpuTopology, LogicalProcessor, ProcessorGroup, ProcessorId};
        TOPOLOGY_CALLS.fetch_add(1, Ordering::Relaxed);
        let id = ProcessorId {
            group: 0,
            number: 0,
        };
        CpuTopology::new(
            vec![LogicalProcessor {
                id,
                core: id,
                efficiency_class: 0,
            }],
            vec![ProcessorGroup {
                number: 0,
                active_mask: 1,
            }],
            Vec::new(),
            Vec::new(),
        )
        .map_err(|error| error.to_string())
    }

    #[test]
    fn topology_success_and_failure_are_shared_only_within_a_cycle() {
        let _guard = TEST_LOCK.lock().unwrap();
        TOPOLOGY_CALLS.store(0, Ordering::Relaxed);
        let mut observations = CycleObservations::with_sources(ObservationSources {
            cpu_topology: topology,
            ..ObservationSources::default()
        });
        let first = observations.cpu_topology().unwrap();
        assert!(Arc::ptr_eq(&first, &observations.cpu_topology().unwrap()));
        assert_eq!(TOPOLOGY_CALLS.load(Ordering::Relaxed), 1);

        fn unavailable() -> Result<crate::cpu_topology::CpuTopology, String> {
            TOPOLOGY_CALLS.fetch_add(1, Ordering::Relaxed);
            Err("topology unavailable".to_owned())
        }
        let mut failed = CycleObservations::with_sources(ObservationSources {
            cpu_topology: unavailable,
            ..ObservationSources::default()
        });
        assert_eq!(failed.cpu_topology().unwrap_err(), "topology unavailable");
        assert_eq!(failed.cpu_topology().unwrap_err(), "topology unavailable");
        assert_eq!(TOPOLOGY_CALLS.load(Ordering::Relaxed), 2);
        let mut next = CycleObservations::with_sources(ObservationSources {
            cpu_topology: topology,
            ..ObservationSources::default()
        });
        assert!(next.cpu_topology().is_ok());
        assert_eq!(TOPOLOGY_CALLS.load(Ordering::Relaxed), 3);
    }

    pub(in crate::runtime) fn processes() -> Result<Vec<ProcessInfo>, String> {
        PROCESS_CALLS.fetch_add(1, Ordering::Relaxed);
        Ok(vec![ProcessInfo {
            id: 42,
            creation_time: Some(1),
            parent_id: None,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
            name: "test.exe".to_owned(),
            image_path: Some(PathBuf::from(r"C:\Apps\test.exe")),
        }])
    }

    #[test]
    fn sparse_paths_defer_unrelated_metadata_and_reuse_first_attempts() {
        let _guard = TEST_LOCK.lock().unwrap();
        static METADATA_CALLS: AtomicUsize = AtomicUsize::new(0);
        static PATH_ONLY_CALLS: AtomicUsize = AtomicUsize::new(0);

        PROCESS_CALLS.store(0, Ordering::Relaxed);
        METADATA_CALLS.store(0, Ordering::Relaxed);
        PATH_ONLY_CALLS.store(0, Ordering::Relaxed);
        let sources = ObservationSources {
            process_entries: || {
                let row = processes()?.remove(0);
                Ok((1..=4)
                    .map(|id| ProcessInfo {
                        id,
                        creation_time: None,
                        image_path: None,
                        ..row.clone()
                    })
                    .collect())
            },
            process_metadata: |process, with_path| {
                METADATA_CALLS.fetch_add(1, Ordering::Relaxed);
                process.creation_time = (process.id != 2).then_some(u64::from(process.id));
                if with_path {
                    assert_eq!(process.id, 3);
                    process.image_path = Some(PathBuf::from(r"C:\Apps\test.exe"));
                }
            },
            enrich_process_path: |process| {
                PATH_ONLY_CALLS.fetch_add(1, Ordering::Relaxed);
                assert_ne!(process.id, 3);
                if process.id != 4 {
                    process.creation_time = Some(u64::from(process.id));
                    process.image_path = Some(PathBuf::from(r"C:\Apps\test.exe"));
                }
            },
            ..ObservationSources::default()
        };

        let mut observations = CycleObservations::with_sources(sources);
        for _ in 0..2 {
            let selected = observations
                .processes_for_path_matching(|process| process.id != 3)
                .unwrap();
            assert_eq!(selected.len(), 3);
            assert_eq!(selected[0].creation_time, Some(1));
            assert!(selected[0].image_path.is_some());
            assert!(selected[1].creation_time.is_none());
            assert!(selected[1].image_path.is_none());
            assert_eq!(selected[2].creation_time, Some(4));
            assert!(selected[2].image_path.is_none());
            assert_eq!(METADATA_CALLS.load(Ordering::Relaxed), 3);
            assert_eq!(PATH_ONLY_CALLS.load(Ordering::Relaxed), 3);
        }

        let full = observations.processes_with_paths().unwrap();
        assert!(full[0].image_path.is_some());
        assert_eq!(full[2].creation_time, Some(3));
        assert!(full[2].image_path.is_some());
        assert!(full[1].creation_time.is_none());
        assert!(full[1].image_path.is_none());
        assert!(full[3].image_path.is_none());
        assert!(Arc::ptr_eq(
            &full,
            &observations.foreground_process_ancestry(1).unwrap()
        ));
        assert!(Arc::ptr_eq(&full, &observations.processes().unwrap()));
        assert!(Arc::ptr_eq(
            &full,
            &observations.processes_with_paths().unwrap()
        ));
        assert_eq!(METADATA_CALLS.load(Ordering::Relaxed), 4);
        assert_eq!(PATH_ONLY_CALLS.load(Ordering::Relaxed), 3);
        assert_eq!(PROCESS_CALLS.load(Ordering::Relaxed), 1);

        let mut next = CycleObservations::with_sources(sources);
        assert_eq!(
            next.processes_for_path_matching(|process| process.id != 3)
                .unwrap()
                .len(),
            3
        );
        assert_eq!(METADATA_CALLS.load(Ordering::Relaxed), 7);
        assert_eq!(PATH_ONLY_CALLS.load(Ordering::Relaxed), 6);
        assert_eq!(PROCESS_CALLS.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn priority_visible_paths_are_shared_only_within_the_same_catalog_in_one_pass() {
        let _guard = TEST_LOCK.lock().unwrap();
        VISIBLE_WINDOW_CALLS.store(0, Ordering::Relaxed);
        let mut observations = CycleObservations::with_processes(processes().unwrap())
            .with_visible_window_source(visible_windows)
            .with_process_path_source(|entry| {
                entry.image_path = Some(PathBuf::from(r"C:\Apps\updated.exe"));
            });
        let early = observations.processes().unwrap();
        assert_eq!(VISIBLE_WINDOW_CALLS.load(Ordering::Relaxed), 0);
        let initial = observations
            .priority_visible_processes(&early, true)
            .unwrap();
        let enriched = observations.processes_with_paths().unwrap();
        let first = observations
            .priority_visible_processes(&enriched, true)
            .unwrap();
        let old = Path::new(r"C:\Apps\test.exe");
        let updated = Path::new(r"C:\Apps\updated.exe");
        assert!(initial.contains(43, old));
        assert!(first.contains(43, updated));
        assert!(!first.contains(43, old));
        assert!(observations
            .priority_visible_processes(&early, true)
            .unwrap()
            .contains(43, old));
        let owners = observations.visible_window_process_ids().unwrap();
        let second = observations.visible_apps_for_owners(&enriched, owners);
        assert!(Arc::ptr_eq(&first, &second));
        let unrelated = observations.visible_apps_for_owners(&enriched, Arc::default());
        assert!(!unrelated.contains(43, updated));
        assert!(Arc::ptr_eq(
            &first,
            &observations
                .priority_visible_processes(&enriched, true)
                .unwrap()
        ));
        assert_eq!(VISIBLE_WINDOW_CALLS.load(Ordering::Relaxed), 1);

        let mut next = CycleObservations::with_processes(processes().unwrap())
            .with_visible_windows(BTreeSet::new());
        let catalog = next.processes_with_paths().unwrap();
        let empty = next.priority_visible_processes(&catalog, true).unwrap();
        assert!(!empty.contains(42, updated));
        assert!(!empty.contains(43, old));
    }

    #[test]
    fn priority_window_capture_is_lazy_and_fails_closed_for_reuse() {
        let _guard = TEST_LOCK.lock().unwrap();
        FOREGROUND_ID_CALLS.store(0, Ordering::Relaxed);
        VISIBLE_WINDOW_CALLS.store(0, Ordering::Relaxed);
        PROCESS_CALLS.store(0, Ordering::Relaxed);
        let mut pass = CycleObservations::with_sources(ObservationSources {
            process_entries: processes,
            foreground_process_id: foreground_id,
            visible_window_process_ids: visible_windows,
            ..ObservationSources::default()
        });
        assert!(!pass.reuse_priority_checks());
        pass.capture_priority_windows(false);
        assert_eq!(VISIBLE_WINDOW_CALLS.load(Ordering::Relaxed), 0);
        pass.capture_priority_windows(true);
        pass.capture_priority_windows(true);
        assert_eq!(FOREGROUND_ID_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(VISIBLE_WINDOW_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(PROCESS_CALLS.load(Ordering::Relaxed), 0);
        assert!(!pass.reuse_priority_checks());
        pass.set_reuse_priority_checks(true);
        assert!(pass.reuse_priority_checks());
        pass.service_process_ids = Observation::Unavailable("unavailable".into());
        assert!(!pass.reuse_priority_checks());
        pass.service_process_ids = Observation::NotRequested;
        pass.visible_window_process_ids = Observation::Unavailable("unavailable".into());
        assert!(!pass.reuse_priority_checks());
        pass.visible_window_process_ids = Observation::NotRequested;
        pass.foreground_process_id = Observation::Available(None);
        assert!(!pass.reuse_priority_checks());
    }

    #[test]
    fn priority_focus_matches_are_scoped_to_the_group_and_exact_catalog_row() {
        let _guard = TEST_LOCK.lock().unwrap();
        let mut rows = processes().unwrap();
        let mut sibling = rows[0].clone();
        sibling.id = 43;
        rows.push(sibling);
        let mut pass = CycleObservations::with_processes(rows);
        let catalog = pass.processes_with_paths().unwrap();
        let row = &catalog[1];
        let path = row.image_path.as_deref().unwrap();
        let other = Path::new(r"C:\Other\test.exe");
        assert_eq!(pass.foreground_path_in(&catalog, 42).as_deref(), Some(path));
        let mut changed = catalog.to_vec();
        changed.swap(0, 1);
        changed[1].image_path = Some(other.to_owned());
        assert_eq!(
            pass.foreground_path_in(&changed, 42).as_deref(),
            Some(other)
        );
        changed[1].creation_time = None;
        assert_eq!(pass.foreground_path_in(&changed, 42), None);
        assert!(pass.priority_foreground_match(Some(42), Some(path), 1, row, path));
        assert_eq!(
            &*pass.priority_focus.as_ref().unwrap().matches,
            &[None, Some(true)]
        );
        assert!(!pass.priority_foreground_match(None, None, 1, row, path));
        assert!(!pass.priority_foreground_match(Some(42), Some(other), 1, row, path));
        assert!(!pass.priority_foreground_match(Some(42), Some(path), 1, row, other));
        assert!(pass.priority_foreground_match(Some(42), Some(path), 1, row, path));
    }

    #[test]
    fn priority_visibility_matches_require_the_original_window_set_row_and_path() {
        let _guard = TEST_LOCK.lock().unwrap();
        let mut rows = processes().unwrap();
        let mut sibling = rows[0].clone();
        sibling.id = 43;
        rows.push(sibling);
        let mut observations =
            CycleObservations::with_processes(rows).with_visible_windows(BTreeSet::from([42]));
        let catalog = observations.processes_with_paths().unwrap();
        let visible = observations
            .priority_visible_processes(&catalog, true)
            .unwrap();
        let sibling = &catalog[1];
        let path = sibling.image_path.as_deref().unwrap();
        let other = Path::new(r"C:\Other\test.exe");
        assert!(observations.priority_visible_match(&visible, 1, sibling, path));
        assert_eq!(observations.priority_windows.cached(1), Some(true));
        assert!(!observations.priority_visible_match(&visible, 1, sibling, other));
        assert!(!observations.priority_visible_match(
            &visible,
            1,
            &ProcessInfo {
                image_path: Some(other.to_owned()),
                ..sibling.clone()
            },
            other
        ));
        let disabled = observations
            .priority_visible_processes(&catalog, false)
            .unwrap();
        assert!(!observations.priority_visible_match(&disabled, 1, sibling, path));
        assert!(observations.priority_visible_match(&visible, 1, sibling, path));

        let mut changed = observations.with_visible_windows(BTreeSet::new());
        let empty = changed.priority_visible_processes(&catalog, true).unwrap();
        assert!(!changed.priority_visible_match(&empty, 1, sibling, path));
    }

    #[test]
    fn unavailable_priority_windows_stay_unavailable_for_the_pass() {
        let _guard = TEST_LOCK.lock().unwrap();
        VISIBLE_WINDOW_CALLS.store(0, Ordering::Relaxed);
        let mut observations = CycleObservations::with_processes(processes().unwrap())
            .with_visible_window_source(unavailable_visible_windows);
        let catalog = observations.processes_with_paths().unwrap();
        let disabled = observations
            .priority_visible_processes(&catalog, false)
            .unwrap();
        assert!(disabled.window_owner_ids().is_empty());
        assert_eq!(VISIBLE_WINDOW_CALLS.load(Ordering::Relaxed), 0);
        for _ in 0..2 {
            assert_eq!(
                observations
                    .priority_visible_processes(&catalog, true)
                    .unwrap_err(),
                "Visible windows are unavailable."
            );
        }
        assert_eq!(VISIBLE_WINDOW_CALLS.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn priority_child_protection_uses_verified_descendants_of_each_enabled_group() {
        let _guard = TEST_LOCK.lock().unwrap();
        let template = processes().unwrap().remove(0);
        let entry = |id, parent_id, creation_time| ProcessInfo {
            id,
            parent_id,
            creation_time,
            ..template.clone()
        };
        let processes = [
            entry(1, None, Some(100)),
            entry(2, Some(1), Some(110)),
            entry(3, Some(2), Some(120)),
            entry(4, Some(1), Some(90)),
            entry(5, Some(1), None),
            entry(6, None, Some(100)),
            entry(7, Some(6), Some(110)),
            entry(8, Some(7), Some(120)),
            entry(9, None, Some(120)),
            entry(10, Some(9), Some(130)),
            entry(11, None, None),
            entry(12, Some(11), Some(130)),
        ];
        let verified_path = ObservationSources::default().verified_path;
        let visible_owners = ProtectedProcesses::capture(
            &processes,
            None,
            BTreeSet::from([6, 9, 11]),
            None,
            None,
            verified_path,
        );
        let single = ProtectedProcesses::capture(
            &processes,
            None,
            BTreeSet::from([1]),
            None,
            None,
            verified_path,
        );
        let shared = CycleObservations::default().priority_child_protection(
            PriorityChildProtectionSettings {
                focused_app_children: true,
                visible_window_app_children: true,
            },
            &processes,
            Some(1),
            &single,
        );
        assert!(Arc::ptr_eq(
            &shared.focused.unwrap(),
            &shared.visible.unwrap()
        ));
        let mut observations = CycleObservations::default();
        for (focused, visible, expected) in [
            (true, true, &[2, 3, 7, 8, 10][..]),
            (false, false, &[][..]),
            (true, false, &[2, 3][..]),
            (false, true, &[7, 8, 10][..]),
        ] {
            let settings = PriorityChildProtectionSettings {
                focused_app_children: focused,
                visible_window_app_children: visible,
            };
            let protected = observations.priority_child_protection(
                settings,
                &processes,
                Some(1),
                &visible_owners,
            );
            let protected_again = observations.priority_child_protection(
                settings,
                &processes,
                Some(1),
                &visible_owners,
            );
            for process in &processes {
                assert_eq!(
                    protected.contains(process.id),
                    expected.contains(&process.id)
                );
            }
            if let (Some(first), Some(second)) = (protected.focused, protected_again.focused) {
                assert!(Arc::ptr_eq(&first, &second));
            }
            if let (Some(first), Some(second)) = (protected.visible, protected_again.visible) {
                assert!(Arc::ptr_eq(&first, &second));
            }
        }
    }

    #[test]
    fn adaptive_workload_rejects_reused_ancestry_and_preserves_standalone_matching() {
        let _guard = TEST_LOCK.lock().unwrap();
        let root = processes().unwrap().remove(0);
        let make = |id, parent, creation, name: &str| ProcessInfo {
            id,
            parent_id: parent,
            creation_time: creation,
            name: name.into(),
            image_path: Some(PathBuf::from(format!(r"C:\Apps\{name}"))),
            ..root.clone()
        };
        let entries = vec![
            make(42, None, Some(100), "root.exe"),
            make(99, Some(42), Some(20), "stale.exe"),
            make(101, Some(42), Some(110), "child.exe"),
            make(102, Some(101), None, "unknown.exe"),
            make(103, None, Some(120), "root.exe"),
        ];
        assert_eq!(
            foreground_process_group_ids(&entries, Some(42)),
            BTreeSet::from([42, 101])
        );
        assert!(foreground_process_group_ids(&entries, Some(999)).is_empty());
        for (index, matches) in [(0, true), (2, false), (4, true)] {
            let process = &entries[index];
            assert_eq!(
                is_foreground_process(
                    process.id,
                    process.image_path.as_deref().unwrap(),
                    Some(42),
                    entries[0].image_path.as_deref(),
                ),
                matches,
            );
        }
    }

    #[test]
    fn foreground_group_index_preserves_scan_results_across_forests_and_cycles() {
        fn reference(processes: &[ProcessInfo], root: Option<u32>) -> BTreeSet<u32> {
            let by_id = processes
                .iter()
                .map(|process| (process.id, process))
                .collect::<std::collections::BTreeMap<_, _>>();
            let Some(root) = root.filter(|id| {
                by_id
                    .get(id)
                    .is_some_and(|process| process.creation_time.is_some())
            }) else {
                return BTreeSet::new();
            };
            let mut group = BTreeSet::from([root]);
            let mut pending = vec![root];
            while let Some(parent) = pending.pop() {
                for child in processes {
                    if child.parent_id == Some(parent)
                        && child
                            .creation_time
                            .zip(by_id[&parent].creation_time)
                            .is_some_and(|(child, parent)| child >= parent)
                        && group.insert(child.id)
                    {
                        pending.push(child.id);
                    }
                }
            }
            group
        }

        let make = |id, parent_id, creation_time| ProcessInfo {
            id,
            parent_id,
            creation_time,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: false,
            name: format!("{id}.exe"),
            image_path: None,
        };
        let deep = (1..=512)
            .map(|id| make(id, (id > 1).then_some(id - 1), Some(u64::from(id))))
            .collect::<Vec<_>>();
        let leaf = (1..=512)
            .map(|id| make(id, None, Some(u64::from(id))))
            .collect::<Vec<_>>();
        let mut wide = (1..=512)
            .map(|id| make(id, (id > 1).then_some(1), Some(u64::from(id))))
            .collect::<Vec<_>>();
        wide.extend((513..=1024).map(|id| make(id, None, Some(u64::from(id)))));
        let mut unknown_root = deep.clone();
        unknown_root[0].creation_time = None;
        let mut interrupted = deep.clone();
        interrupted[100].creation_time = None;
        interrupted[200].creation_time = Some(1);
        let cyclic = vec![
            make(1, Some(3), Some(10)),
            make(2, Some(1), Some(10)),
            make(3, Some(2), Some(10)),
            make(4, Some(5), Some(10)),
            make(5, Some(4), Some(10)),
            make(6, Some(6), Some(10)),
            make(7, Some(999), Some(10)),
        ];
        let duplicate_ids = vec![
            make(1, None, Some(10)),
            make(2, Some(1), Some(11)),
            make(3, Some(2), Some(12)),
            make(1, None, Some(100)),
        ];
        let mut forests = vec![
            Vec::new(),
            leaf,
            deep,
            wide,
            unknown_root,
            interrupted,
            cyclic,
            duplicate_ids,
        ];
        for family_size in [15, 16, 17] {
            let mut entries = (1..=family_size)
                .map(|id| make(id, (id > 1).then_some(id - 1), Some(u64::from(id))))
                .collect::<Vec<_>>();
            entries.extend((513..=1024).map(|id| make(id, None, Some(u64::from(id)))));
            forests.push(entries);
        }
        for mut entries in forests {
            for _ in 0..2 {
                for root in [None, Some(1), Some(2), Some(6), Some(9999)] {
                    assert_eq!(
                        foreground_process_group_ids(&entries, root),
                        reference(&entries, root),
                        "root {root:?} in {} process records",
                        entries.len()
                    );
                }
                entries.reverse();
            }
        }
    }

    fn foreground_id() -> Option<u32> {
        FOREGROUND_ID_CALLS.fetch_add(1, Ordering::Relaxed);
        Some(42)
    }

    pub(in crate::runtime) fn enrich_path(process: &mut ProcessInfo) {
        PROCESS_PATH_CALLS.fetch_add(1, Ordering::Relaxed);
        process.image_path = Some(PathBuf::from(r"C:\Apps\test.exe"));
        process.is_service_account = Some(false);
        process.is_critical = Some(false);
    }

    fn foreground_process(process_id: u32) -> Option<ForegroundProcess> {
        FOREGROUND_PROCESS_CALLS.fetch_add(1, Ordering::Relaxed);
        Some(ForegroundProcess {
            id: process_id,
            name: "test.exe".to_owned(),
            executable_path: PathBuf::from(r"C:\Apps\test.exe"),
            is_critical: Some(false),
        })
    }

    fn visible_windows() -> Option<BTreeSet<u32>> {
        VISIBLE_WINDOW_CALLS.fetch_add(1, Ordering::Relaxed);
        Some(BTreeSet::from([42]))
    }

    fn top_level_windows() -> BTreeSet<u32> {
        TOP_LEVEL_WINDOW_CALLS.fetch_add(1, Ordering::Relaxed);
        BTreeSet::from([42])
    }

    #[test]
    fn policy_foreground_requires_confirmed_noncritical_state() {
        let mut observations = CycleObservations::default();
        for (is_critical, accepted) in [(Some(false), true), (Some(true), false), (None, false)] {
            observations.foreground_process = Observation::Available(Some(ForegroundProcess {
                id: 42,
                name: "test.exe".to_owned(),
                executable_path: PathBuf::from(r"C:\Apps\test.exe"),
                is_critical,
            }));
            assert_eq!(
                observations.noncritical_foreground_process().is_some(),
                accepted
            );
        }
        observations.foreground_process = Observation::Available(None);
        assert!(observations.noncritical_foreground_process().is_none());
    }

    #[test]
    fn current_session_is_read_once_per_pass_even_if_unknown() {
        static READS: AtomicUsize = AtomicUsize::new(0);
        let sources = ObservationSources {
            current_session_id: || (READS.fetch_add(1, Ordering::Relaxed) != 0).then_some(7),
            ..ObservationSources::default()
        };
        for expected in [None, Some(7)] {
            let pass = CycleObservations::with_sources(sources);
            assert_eq!(pass.current_session_id(), expected);
            assert_eq!(pass.current_session_id(), expected);
        }
        assert_eq!(READS.load(Ordering::Relaxed), 2);
    }

    impl ObservationSources {
        pub(in crate::runtime) fn counted_catalog() -> Self {
            Self {
                process_entries: processes,
                process_metadata: |_, _| {},
                enrich_process_path: enrich_path,
                foreground_process_id: foreground_id,
                process_from_id: foreground_process,
                visible_window_process_ids: visible_windows,
                top_level_window_process_ids: top_level_windows,
                cpu_topology: topology,
                ..ObservationSources::default()
            }
        }
    }

    #[test]
    fn requested_domains_are_collected_once_and_a_new_cycle_starts_dormant() {
        let _guard = TEST_LOCK.lock().unwrap();
        for counter in [
            &PROCESS_CALLS,
            &PROCESS_PATH_CALLS,
            &FOREGROUND_ID_CALLS,
            &FOREGROUND_PROCESS_CALLS,
            &VISIBLE_WINDOW_CALLS,
            &TOP_LEVEL_WINDOW_CALLS,
        ] {
            counter.store(0, Ordering::Relaxed);
        }

        let mut observations =
            CycleObservations::with_sources(ObservationSources::counted_catalog());
        assert_eq!(
            observations.availability(),
            ObservationAvailabilitySnapshot {
                processes: ObservationAvailability::NotRequested,
                foreground_process_id: ObservationAvailability::NotRequested,
                foreground_process: ObservationAvailability::NotRequested,
                visible_window_process_ids: ObservationAvailability::NotRequested,
                top_level_window_process_ids: ObservationAvailability::NotRequested,
            }
        );

        assert_eq!(observations.cached_foreground_executable_path(), None);
        assert_eq!(observations.foreground_process_id(), Some(42));
        assert_eq!(observations.foreground_process_id(), Some(42));
        assert_eq!(observations.cached_foreground_executable_path(), None);
        assert_eq!(
            observations.foreground_process().map(|process| process.id),
            Some(42)
        );
        assert_eq!(
            observations.cached_foreground_executable_path(),
            Some(Path::new(r"C:\Apps\test.exe"))
        );
        assert_eq!(
            observations
                .noncritical_foreground_process()
                .map(|process| process.id),
            Some(42)
        );
        assert_eq!(observations.processes().unwrap().len(), 1);
        assert_eq!(observations.processes().unwrap().len(), 1);
        assert!(observations.processes_with_paths().unwrap()[0]
            .image_path
            .is_some());
        assert!(observations.processes_with_paths().unwrap()[0]
            .image_path
            .is_some());
        assert!(observations
            .visible_window_process_ids()
            .unwrap()
            .contains(&42));
        assert!(observations.top_level_window_process_ids().contains(&42));
        assert!(observations.top_level_window_process_ids().contains(&42));
        assert!(observations
            .visible_window_process_ids()
            .unwrap()
            .contains(&42));

        assert_eq!(PROCESS_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(PROCESS_PATH_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(FOREGROUND_ID_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(FOREGROUND_PROCESS_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(VISIBLE_WINDOW_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(TOP_LEVEL_WINDOW_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(
            observations.availability(),
            ObservationAvailabilitySnapshot {
                processes: ObservationAvailability::Available,
                foreground_process_id: ObservationAvailability::Available,
                foreground_process: ObservationAvailability::Available,
                visible_window_process_ids: ObservationAvailability::Available,
                top_level_window_process_ids: ObservationAvailability::Available,
            }
        );
    }

    fn unavailable_processes() -> Result<Vec<ProcessInfo>, String> {
        PROCESS_CALLS.fetch_add(1, Ordering::Relaxed);
        Err("process snapshot failed".to_owned())
    }

    fn unavailable_visible_windows() -> Option<BTreeSet<u32>> {
        VISIBLE_WINDOW_CALLS.fetch_add(1, Ordering::Relaxed);
        None
    }

    #[test]
    fn unavailable_domains_are_cached_without_retrying_inside_the_pass() {
        let _guard = TEST_LOCK.lock().unwrap();
        PROCESS_CALLS.store(0, Ordering::Relaxed);
        VISIBLE_WINDOW_CALLS.store(0, Ordering::Relaxed);
        let mut observations = CycleObservations::with_sources(ObservationSources {
            process_entries: unavailable_processes,
            process_metadata: |_, _| {},
            enrich_process_path: enrich_path,
            foreground_process_id: foreground_id,
            process_from_id: foreground_process,
            visible_window_process_ids: unavailable_visible_windows,
            top_level_window_process_ids: top_level_windows,
            cpu_topology: topology,
            ..ObservationSources::default()
        });

        assert_eq!(
            observations.processes().unwrap_err(),
            "process snapshot failed"
        );
        assert_eq!(
            observations.processes().unwrap_err(),
            "process snapshot failed"
        );
        assert!(observations.visible_window_process_ids().is_err());
        assert!(observations.visible_window_process_ids().is_err());
        assert_eq!(PROCESS_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(VISIBLE_WINDOW_CALLS.load(Ordering::Relaxed), 1);
        assert_eq!(
            observations.availability().processes,
            ObservationAvailability::Unavailable
        );
        assert_eq!(
            observations.availability().visible_window_process_ids,
            ObservationAvailability::Unavailable
        );
    }
}

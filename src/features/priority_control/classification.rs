//! Apply the same foreground, window, child and service rules after each
//! manager has verified the access and identity it needs for this process.

use std::{collections::BTreeSet, path::Path, sync::Arc};

use crate::{
    config::PriorityChildProtectionSettings,
    foreground::ProtectedProcesses,
    process_values::ProcessInfo,
    runtime::observations::{CycleObservations, PriorityChildProcesses},
};

use super::PriorityProcessTier;

pub(super) struct PriorityClassifier<'a> {
    observations: &'a mut CycleObservations,
    foreground_id: Option<u32>,
    foreground_path: Option<&'a Path>,
    visible: Option<&'a ProtectedProcesses>,
    children: PriorityChildProcesses,
    services: Option<Arc<BTreeSet<u32>>>,
}

impl<'a> PriorityClassifier<'a> {
    pub fn new(
        observations: &'a mut CycleObservations,
        processes: &[ProcessInfo],
        foreground_id: Option<u32>,
        foreground_path: Option<&'a Path>,
        visible: &'a ProtectedProcesses,
        detect_windows: bool,
        child_protection: PriorityChildProtectionSettings,
    ) -> Self {
        let children = observations.priority_child_protection(
            child_protection,
            processes,
            foreground_id,
            visible,
        );
        let services = observations.service_process_ids().ok();
        Self {
            observations,
            foreground_id,
            foreground_path,
            visible: detect_windows.then_some(visible),
            children,
            services,
        }
    }

    pub fn builtin_name(&mut self, index: usize, process: &ProcessInfo) -> Option<&'static str> {
        self.observations.catalog_builtin_name(index, process)
    }

    /// Protected children only yield in the background. Unknown service
    /// membership disables defaults while leaving explicit path rules available.
    pub fn classify(
        &mut self,
        index: usize,
        process: &ProcessInfo,
        path: &Path,
    ) -> Option<(PriorityProcessTier, bool)> {
        let (foreground, visible) = self.observations.process_window_flags(
            index,
            process,
            path,
            self.foreground_id,
            self.foreground_path,
            self.visible,
        );
        let tier = PriorityProcessTier::from_flags(foreground, visible);
        if tier == PriorityProcessTier::Background && self.children.contains(process.id) {
            return None;
        }
        let allow_default = self.services.as_deref().is_some_and(|ids| {
            self.observations
                .catalog_interactive_non_service(index, process, ids)
        });
        Some((tier, allow_default))
    }
}

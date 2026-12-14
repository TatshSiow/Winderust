//! Apply the same foreground, window, child and service rules after each
//! manager has verified the access and identity it needs for this process.

use std::{collections::BTreeSet, path::Path, sync::Arc};

use crate::{
    config::PriorityChildProtectionSettings,
    foreground::{builtin_process_name, ProcessInfo, ProtectedProcesses},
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
        let lookup = || builtin_process_name(&process.name);
        if self.observations.is_priority_catalog_row(index, process) {
            *self
                .observations
                .priority_eligibility
                .row(index)
                .builtin_name
                .get_or_insert_with(lookup)
        } else {
            lookup()
        }
    }

    /// Protected children only yield in the background. Unknown service
    /// membership disables defaults while leaving explicit path rules available.
    pub fn classify(
        &mut self,
        index: usize,
        process: &ProcessInfo,
        path: &Path,
    ) -> Option<(PriorityProcessTier, bool)> {
        let foreground = self.observations.priority_foreground_match(
            self.foreground_id,
            self.foreground_path,
            index,
            process,
            path,
        );
        let visible = !foreground
            && self.visible.is_some_and(|windows| {
                self.observations
                    .priority_visible_match(windows, index, process, path)
            });
        let tier = PriorityProcessTier::from_flags(foreground, visible);
        if tier == PriorityProcessTier::Background && self.children.contains(process.id) {
            return None;
        }
        let allow_default = self.services.as_deref().is_some_and(|ids| {
            let check = || process.is_interactive_non_service(ids);
            if self.observations.is_priority_catalog_row(index, process) {
                *self
                    .observations
                    .priority_eligibility
                    .row(index)
                    .allow_default
                    .get_or_insert_with(check)
            } else {
                check()
            }
        });
        Some((tier, allow_default))
    }
}

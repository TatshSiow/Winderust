//! Windows providers for independent, demand-driven observation passes.
//! Constructing a pass binds functions only. It never samples the system.

use crate::{
    audio_activity::active_audio_process_ids,
    foreground::{
        active_window::process_from_id,
        foreground_process_id,
        process_list::{
            enrich_policy_process_path, list_catalog_process_entries, list_process_ancestry,
            observe_policy_process_metadata, observed_process_executable_path, process_cpu_times,
            verified_process_executable_path,
        },
        process_session_id, top_level_window_process_ids, visible_window_process_ids,
    },
    runtime::observations::{CycleObservations, ObservationSources, PriorityTargetReads},
};

impl Default for CycleObservations {
    fn default() -> Self {
        Self::with_sources(ObservationSources::default())
    }
}

impl Default for PriorityTargetReads {
    fn default() -> Self {
        Self {
            session: process_session_id,
            helper: super::verified_process::is_helper_process,
            path: verified_process_executable_path,
        }
    }
}

impl Default for ObservationSources {
    fn default() -> Self {
        let priority = PriorityTargetReads::default();
        Self {
            process_entries: list_catalog_process_entries,
            process_metadata: observe_policy_process_metadata,
            enrich_process_path: enrich_policy_process_path,
            process_ancestry: list_process_ancestry,
            verified_path: priority.path,
            observed_process_executable_path,
            priority_path_match: super::executable_identity::executable_path_match,
            process_cpu_times,
            logical_processor_count: crate::cpu::logical_processor_count,
            foreground_process_id,
            process_from_id,
            visible_window_process_ids,
            top_level_window_process_ids,
            cpu_topology: || {
                super::cpu_allocation::topology::query()
                    .map_err(|error| format!("CPU topology discovery failed: {error:?}"))
            },
            service_process_ids: super::service_hosts::active_service_process_ids,
            active_audio_process_ids,
            current_process_id: std::process::id,
            is_helper_process: priority.helper,
            process_session_id: priority.session,
            current_session_id: || process_session_id(std::process::id()),
        }
    }
}

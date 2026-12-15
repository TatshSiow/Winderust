pub mod active_window;
pub mod process_list;

pub use active_window::{
    cursor_is_shell_window, cursor_process, cursor_process_id, foreground_process_id,
    shell_window_mouse_pressed, top_level_window_process_ids, visible_window_process_ids,
};
pub(crate) use process_list::{
    builtin_process_name, ensure_process_action_target_access_on_handle, executable_grouping_key,
    process_runs_as_service_account_from_handle, query_process_image_path, ProcessActionAccess,
};
pub use process_list::{
    executable_path_key, is_foreground_process, list_process_candidates, list_process_ids,
    list_processes_with_paths, open_process_location, open_process_properties, process_count_label,
    process_executable_path, process_failure_key, process_matches_executable_path,
    process_session_id, process_tree_action_targets, same_executable_path, same_process_name,
    sample_process_resources, ProcessActionTarget, ProcessActionTargetError, ProcessCandidateInfo,
    ProcessInfo, ProcessResourceSample, ProcessResourceSampling, ProtectedProcesses,
    BUILT_IN_PROCESS_EXCLUSIONS,
};

#[cfg(test)]
pub use process_list::{
    capture_process_action_target, is_builtin_process_excluded, ProcessCandidateInstance,
};

pub(crate) use process_list::is_process_guard_override_path;

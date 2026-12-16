use std::collections::BTreeSet;

use crate::{
    config::{normalize_path_slashes, ProcessGuardSettings},
    process_values::ProcessInfo,
    rules::ExecutionFailureTracker,
    runtime::observations::PriorityTargetReads,
};

mod classification;
pub(crate) mod dynamic_priority_boost;
pub(crate) mod efficiency_mode;
pub(crate) mod gpu_priority;
pub(crate) mod io_priority;
pub(crate) mod memory_priority;
pub(crate) mod process_priority;
mod reconciliation;
#[cfg(test)]
pub(crate) use reconciliation::tests::sibling_processes;
pub(crate) use reconciliation::{PriorityCheckCache, PriorityTarget, PriorityTargets};
pub(crate) mod thread_priority;

pub(crate) fn retain_active_paths<'a>(
    tracker: &mut ExecutionFailureTracker,
    paths: impl IntoIterator<Item = &'a str>,
) {
    if !tracker.is_empty() {
        let keys = paths
            .into_iter()
            .map(|path| normalize_path_slashes(path).into_owned())
            .collect::<BTreeSet<_>>();
        tracker.retain_keys(&keys);
    }
}

/// No effect may run until the entire observation pass has qualified.
pub(crate) enum Selection<T> {
    Disabled(&'static str),
    Paused(&'static str, Option<String>),
    Ready {
        targets: Vec<T>,
        scanned_processes: usize,
    },
}

/// Keep Winderust's own processes out of automatic claims and failure tracking.
/// The controller still rechecks helper identity when acquiring a live handle.
pub(crate) fn skip_priority_target(process_id: u32, current_process_id: u32) -> bool {
    skip_with_helper(
        process_id,
        current_process_id,
        PriorityTargetReads::default().helper,
    )
}

fn skip_with_helper(process_id: u32, current_process_id: u32, helper: fn(u32) -> bool) -> bool {
    process_id == 0 || process_id == current_process_id || helper(process_id)
}

/// The common preflight for automatic claims. The controller still validates
/// the exact target and access when it opens a live handle.
pub(super) struct PriorityTargetFilter<'a> {
    reads: PriorityTargetReads,
    current_process_id: u32,
    required_session_id: Option<u32>,
    process_guard: &'a ProcessGuardSettings,
}

impl<'a> PriorityTargetFilter<'a> {
    #[cfg(test)]
    pub(super) fn new(
        current_process_id: u32,
        required_session_id: Option<u32>,
        process_guard: &'a ProcessGuardSettings,
    ) -> Self {
        Self::with_reads(
            current_process_id,
            required_session_id,
            process_guard,
            PriorityTargetReads::default(),
        )
    }

    fn with_reads(
        current_process_id: u32,
        required_session_id: Option<u32>,
        process_guard: &'a ProcessGuardSettings,
        reads: PriorityTargetReads,
    ) -> Self {
        Self {
            reads,
            current_process_id,
            required_session_id,
            process_guard,
        }
    }

    fn allows_set_information(
        &self,
        process: &ProcessInfo,
        builtin_name: impl FnOnce() -> Option<&'static str>,
    ) -> bool {
        self.allows_with_live_session(process, process.can_set_information, builtin_name)
    }

    fn allows_with_live_session(
        &self,
        process: &ProcessInfo,
        has_required_access: bool,
        builtin_name: impl FnOnce() -> Option<&'static str>,
    ) -> bool {
        self.allows(process, has_required_access, builtin_name, || {
            (self.reads.session)(process.id)
        })
    }

    fn allows_thread_control(
        &self,
        process: &ProcessInfo,
        builtin_name: impl FnOnce() -> Option<&'static str>,
    ) -> bool {
        // Thread Priority uses the catalog session and obtains thread access separately.
        self.allows(process, true, builtin_name, || process.session_id)
    }

    fn allows(
        &self,
        process: &ProcessInfo,
        has_required_access: bool,
        builtin_name: impl FnOnce() -> Option<&'static str>,
        query_session_id: impl FnOnce() -> Option<u32>,
    ) -> bool {
        !skip_with_helper(process.id, self.current_process_id, self.reads.helper)
            && process.is_critical == Some(false)
            && has_required_access
            && !builtin_name().is_some_and(|name| self.process_guard.excludes_builtin_name(name))
            && self
                .required_session_id
                .is_none_or(|session_id| query_session_id() == Some(session_id))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PriorityProcessTier {
    Foreground,
    VisibleWindow,
    Background,
}

impl PriorityProcessTier {
    pub(crate) fn from_flags(foreground: bool, visible_window: bool) -> Self {
        if foreground {
            Self::Foreground
        } else if visible_window {
            Self::VisibleWindow
        } else {
            Self::Background
        }
    }

    pub(crate) fn select<T: Copy>(self, foreground: T, visible_window: T, background: T) -> T {
        match self {
            Self::Foreground => foreground,
            Self::VisibleWindow => visible_window,
            Self::Background => background,
        }
    }
}

#[cfg(test)]
mod tests;

use crate::{
    config::ProcessGuardSettings,
    foreground::{process_session_id, ProcessInfo},
};

mod classification;
pub(crate) mod dynamic_priority_boost;
pub(crate) mod efficiency_mode;
mod failures;
pub(crate) mod gpu_priority;
pub(crate) mod io_priority;
pub(crate) mod memory_priority;
pub(crate) mod process_priority;
mod reconciliation;
pub(crate) mod thread_priority;

/// Keep Winderust's own processes out of automatic claims and failure tracking.
/// The controller still rechecks helper identity when acquiring a live handle.
pub(crate) fn skip_priority_target(process_id: u32, current_process_id: u32) -> bool {
    process_id == 0
        || process_id == current_process_id
        || crate::backend::is_helper_process(process_id)
}

/// The common preflight for automatic claims. The controller still validates
/// the exact target and access when it opens a live handle.
pub(super) struct PriorityTargetFilter<'a> {
    current_process_id: u32,
    required_session_id: Option<u32>,
    process_guard: &'a ProcessGuardSettings,
}

impl<'a> PriorityTargetFilter<'a> {
    pub(super) fn new(
        current_process_id: u32,
        required_session_id: Option<u32>,
        process_guard: &'a ProcessGuardSettings,
    ) -> Self {
        Self {
            current_process_id,
            required_session_id,
            process_guard,
        }
    }

    pub(super) fn allows_set_information(&self, process: &ProcessInfo) -> bool {
        self.allows_with_live_session(process, process.can_set_information)
    }

    fn allows_with_live_session(&self, process: &ProcessInfo, has_required_access: bool) -> bool {
        self.allows(process, has_required_access, || {
            process_session_id(process.id)
        })
    }

    fn allows_thread_control(&self, process: &ProcessInfo) -> bool {
        // Thread Priority uses the catalog session and obtains thread access separately.
        self.allows(process, true, || process.session_id)
    }

    fn allows(
        &self,
        process: &ProcessInfo,
        has_required_access: bool,
        query_session_id: impl FnOnce() -> Option<u32>,
    ) -> bool {
        !skip_priority_target(process.id, self.current_process_id)
            && process.is_critical == Some(false)
            && has_required_access
            && !self.process_guard.excludes(&process.name)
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
mod tests {
    use super::*;

    fn priority_target() -> ProcessInfo {
        ProcessInfo {
            id: 100,
            creation_time: Some(200),
            parent_id: None,
            session_id: Some(3),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
            name: "app.exe".to_owned(),
            image_path: None,
        }
    }

    #[test]
    fn automatic_priority_filter_enforces_access_identity_and_process_guard() {
        let guard = ProcessGuardSettings::default();
        let filter = PriorityTargetFilter::new(200, None, &guard);
        let mut process = priority_target();

        assert!(filter.allows_set_information(&process));
        process.can_set_information = false;
        assert!(!filter.allows_set_information(&process));
        process.can_set_information = true;
        for critical in [Some(true), None] {
            process.is_critical = critical;
            assert!(!filter.allows_set_information(&process));
        }
        process.is_critical = Some(false);
        for id in [0, 200] {
            process.id = id;
            assert!(!filter.allows_set_information(&process));
        }

        process.id = 100;
        process.name = "winlogon.exe".to_owned();
        assert!(!filter.allows_set_information(&process));
    }

    #[test]
    fn thread_priority_uses_observed_session_without_process_set_access() {
        let guard = ProcessGuardSettings::default();
        let filter = PriorityTargetFilter::new(200, Some(3), &guard);
        let mut process = priority_target();
        process.can_set_information = false;

        assert!(filter.allows_thread_control(&process));
        for session in [Some(4), None] {
            process.session_id = session;
            assert!(!filter.allows_thread_control(&process));
        }
        assert!(PriorityTargetFilter::new(200, None, &guard).allows_thread_control(&process));
    }

    #[test]
    fn priority_filter_requires_same_session_only_when_configured() {
        let guard = ProcessGuardSettings::default();
        let process = priority_target();
        let local_session = PriorityTargetFilter::new(200, Some(3), &guard);
        assert!(local_session.allows(&process, true, || Some(3)));
        assert!(!local_session.allows(&process, true, || Some(4)));
        assert!(!local_session.allows(&process, true, || None));
        assert!(PriorityTargetFilter::new(200, None, &guard).allows(
            &process,
            true,
            || unreachable!()
        ));
    }

    #[test]
    fn priority_tier_prefers_foreground_then_visible_window_then_background() {
        assert_eq!(
            PriorityProcessTier::from_flags(true, true).select(3, 2, 1),
            3
        );
        assert_eq!(
            PriorityProcessTier::from_flags(false, true).select(3, 2, 1),
            2
        );
        assert_eq!(
            PriorityProcessTier::from_flags(false, false).select(3, 2, 1),
            1
        );
    }
}

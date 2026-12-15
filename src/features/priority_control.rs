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

#[derive(Default)]
struct PriorityEligibilityRow {
    builtin_name: Option<Option<&'static str>>,
    allow_default: Option<bool>,
}

/// Only facts derived from the current pass's exact catalog rows belong here.
/// Live session checks, Process Guard settings and access requirements stay at the caller.
#[derive(Default)]
pub(crate) struct PriorityEligibility(Vec<PriorityEligibilityRow>);

impl PriorityEligibility {
    fn row(&mut self, index: usize) -> &mut PriorityEligibilityRow {
        if self.0.len() <= index {
            self.0
                .resize_with(index + 1, PriorityEligibilityRow::default);
        }
        &mut self.0[index]
    }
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
            process_session_id(process.id)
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
        !skip_priority_target(process.id, self.current_process_id)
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
mod tests {
    use super::*;
    use crate::{
        config::builtin_process_name, foreground::ProtectedProcesses,
        runtime::observations::CycleObservations,
    };
    use std::{collections::BTreeSet, path::Path};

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
        let allows = |process: &ProcessInfo| {
            filter.allows_set_information(process, || builtin_process_name(&process.name))
        };

        assert!(allows(&process));
        process.can_set_information = false;
        assert!(!filter.allows_set_information(&process, || unreachable!()));
        process.can_set_information = true;
        for critical in [Some(true), None] {
            process.is_critical = critical;
            assert!(!allows(&process));
        }
        process.is_critical = Some(false);
        for id in [0, 200] {
            process.id = id;
            assert!(!allows(&process));
        }

        process.id = 100;
        process.name = "winlogon.exe".to_owned();
        assert!(!allows(&process));
        let mut guard = guard;
        guard.set_enabled(&process.name, false);
        let filter = PriorityTargetFilter::new(200, None, &guard);
        assert!(filter.allows_set_information(&process, || Some("winlogon.exe")));
    }

    #[test]
    fn thread_priority_uses_observed_session_without_process_set_access() {
        let guard = ProcessGuardSettings::default();
        let filter = PriorityTargetFilter::new(200, Some(3), &guard);
        let mut process = priority_target();
        process.can_set_information = false;
        let builtin_name = || None;

        assert!(filter.allows_thread_control(&process, builtin_name));
        for session in [Some(4), None] {
            process.session_id = session;
            assert!(!filter.allows_thread_control(&process, builtin_name));
        }
        assert!(PriorityTargetFilter::new(200, None, &guard)
            .allows_thread_control(&process, builtin_name));
    }

    #[test]
    fn priority_filter_requires_same_session_only_when_configured() {
        let guard = ProcessGuardSettings::default();
        let process = priority_target();
        let local_session = PriorityTargetFilter::new(200, Some(3), &guard);
        let builtin_name = || None;
        assert!(local_session.allows(&process, true, builtin_name, || Some(3)));
        assert!(!local_session.allows(&process, true, builtin_name, || Some(4)));
        assert!(!local_session.allows(&process, true, builtin_name, || None));
        assert!(PriorityTargetFilter::new(200, None, &guard).allows(
            &process,
            true,
            builtin_name,
            || unreachable!()
        ));
    }

    #[test]
    fn priority_eligibility_only_caches_exact_catalog_rows() {
        let guarded = ProcessInfo {
            name: "WiNLoGoN.ExE".to_owned(),
            ..priority_target()
        };
        let service = ProcessInfo {
            id: 101,
            ..priority_target()
        };
        let mut observations = CycleObservations::with_processes(vec![guarded, service])
            .with_service_process_ids(BTreeSet::from([101]));
        let catalog = observations.processes_with_paths().unwrap();
        let visible = ProtectedProcesses::default();
        let mut classifier = classification::PriorityClassifier::new(
            &mut observations,
            &catalog,
            None,
            None,
            &visible,
            false,
            Default::default(),
        );
        let path = Path::new(r"C:\Apps\app.exe");
        let background = PriorityProcessTier::Background;
        assert_eq!(
            classifier.builtin_name(0, &catalog[0]),
            Some("winlogon.exe")
        );
        assert_eq!(
            classifier.classify(0, &catalog[0], path),
            Some((background, true))
        );
        assert_eq!(classifier.builtin_name(1, &catalog[1]), None);
        assert_eq!(
            classifier.classify(1, &catalog[1], path),
            Some((background, false))
        );

        let unverified_row = ProcessInfo {
            name: "app.exe".to_owned(),
            is_service_account: Some(true),
            ..catalog[0].clone()
        };
        assert_eq!(classifier.builtin_name(0, &unverified_row), None);
        assert_eq!(
            classifier.classify(0, &unverified_row, path),
            Some((background, false))
        );
        let cached_rows = &observations.priority_eligibility.0;
        assert_eq!(cached_rows[0].builtin_name, Some(Some("winlogon.exe")));
        assert_eq!(cached_rows[0].allow_default, Some(true));
        assert_eq!(cached_rows[1].builtin_name, Some(None));
        assert_eq!(cached_rows[1].allow_default, Some(false));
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

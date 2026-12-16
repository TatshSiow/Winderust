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
    assert!(
        PriorityTargetFilter::new(200, None, &guard).allows_thread_control(&process, builtin_name)
    );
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
    assert_eq!(
        classifier.builtin_name(0, &catalog[0]),
        Some("winlogon.exe")
    );
    assert_eq!(
        classifier.classify(0, &catalog[0], path),
        Some((background, true))
    );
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

#[test]
fn priority_selection_uses_the_pass_readers_only_for_eligible_targets() {
    use crate::{
        config::{
            DynamicPriorityBoostSettings, EfficiencyModeSettings, MemoryPrioritySettings,
            ProcessDynamicPriorityBoostSetting, ProcessMemoryPrioritySetting,
            ProcessPrioritySetting, ProcessPrioritySettings,
        },
        runtime::observations::ObservationSources,
    };
    use std::borrow::Cow;

    const VERIFIED: &str = r"C:\Verified\app.exe";

    fn verified_path(process: &ProcessInfo) -> Option<Cow<'_, Path>> {
        match process.id {
            6 | 8 => Some(Cow::Borrowed(Path::new(VERIFIED))),
            7 => Some(Cow::Owned(VERIFIED.into())),
            9 => None,
            id => panic!("path requested for rejected PID {id}"),
        }
    }

    let guard = ProcessGuardSettings::default();
    let priority = ProcessPrioritySettings {
        enabled: true,
        foreground_detection_enabled: false,
        visible_window_detection_enabled: false,
        background_priority: ProcessPrioritySetting::BelowNormal,
        ..Default::default()
    };
    let efficiency = EfficiencyModeSettings {
        enabled: true,
        foreground_detection_enabled: false,
        visible_window_detection_enabled: false,
        background_efficiency_mode: true,
        ..Default::default()
    };

    let memory = MemoryPrioritySettings {
        enabled: true,
        foreground_detection_enabled: false,
        visible_window_detection_enabled: false,
        background_priority: ProcessMemoryPrioritySetting::Low,
        ..Default::default()
    };
    let boost = DynamicPriorityBoostSettings {
        enabled: true,
        foreground_detection_enabled: false,
        visible_window_detection_enabled: false,
        background_boost: ProcessDynamicPriorityBoostSetting::Disabled,
        ..Default::default()
    };

    for cross_session in [false, true] {
        let mut observations = CycleObservations::with_sources(ObservationSources {
            process_entries: || {
                let mut rows = (0..=9)
                    .map(|id| ProcessInfo {
                        id,
                        image_path: Some(r"C:\Catalog\app.exe".into()),
                        ..priority_target()
                    })
                    .collect::<Vec<_>>();
                rows[3].is_critical = Some(true);
                rows[4].can_set_information = false;
                rows[5].name = "winlogon.exe".into();
                Ok(rows)
            },
            process_metadata: |_, _| {},
            enrich_process_path: |_| {},
            current_process_id: || 1,
            is_helper_process: |id| {
                assert!(id > 1, "PID zero and self need no helper check");
                id == 2
            },
            current_session_id: || Some(3),
            process_session_id: if cross_session {
                |id| panic!("unexpected cross-session lookup for PID {id}")
            } else {
                |id| match id {
                    6 => None,
                    7 => Some(4),
                    8 | 9 => Some(3),
                    _ => panic!("session requested for rejected PID {id}"),
                }
            },
            verified_path: if cross_session {
                verified_path
            } else {
                |process| {
                    assert!(matches!(process.id, 8 | 9), "session must qualify first");
                    verified_path(process)
                }
            },
            service_process_ids: || Ok(BTreeSet::new()),
            visible_window_process_ids: || panic!("window detection disabled"),
            active_audio_process_ids: || panic!("selection must defer audio until application"),
            ..Default::default()
        });

        let Selection::Ready {
            targets: priorities,
            ..
        } = process_priority::select(
            &priority,
            &guard,
            true,
            cross_session,
            None,
            &mut observations,
        )
        else {
            panic!("unexpected Process Priority pause");
        };
        let Selection::Ready { targets: modes, .. } = efficiency_mode::select(
            &efficiency,
            &guard,
            true,
            cross_session,
            None,
            &mut observations,
        ) else {
            panic!("unexpected Efficiency Mode pause");
        };
        let Selection::Ready {
            targets: memory_targets,
            ..
        } = memory_priority::select(
            &memory,
            &guard,
            true,
            cross_session,
            None,
            &mut observations,
        )
        else {
            panic!("unexpected Memory Priority pause");
        };
        // I/O, GPU and Dynamic Priority Boost use this same selector.
        let scan =
            dynamic_priority_boost::scan(&boost, &guard, cross_session, None, &mut observations)
                .unwrap_or_else(|pause| panic!("{}", pause.reason));
        let common = scan
            .select(
                &mut observations,
                &PriorityCheckCache::default(),
                &ExecutionFailureTracker::default(),
                |path, tier, defaults| {
                    dynamic_priority_boost::priority_policy(&boost, path, tier, defaults)
                },
                |_| false,
            )
            .unwrap();
        let expected: &[u32] = if cross_session { &[6, 7, 8] } else { &[8] };
        assert_eq!(
            memory_targets
                .iter()
                .map(|p| p.process_id)
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(common.by_pid.keys().copied().collect::<Vec<_>>(), expected);
        assert!(memory_targets.iter().all(|p| p.executable_path == VERIFIED));
        assert!(common.by_pid.values().all(|p| p.path == VERIFIED));
        assert_eq!(
            priorities.iter().map(|p| p.process_id).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            modes.iter().map(|p| p.process_id).collect::<Vec<_>>(),
            expected
        );
        assert!(priorities.iter().all(|p| p.executable_path == VERIFIED));
        assert!(modes.iter().all(|p| p.executable_path == VERIFIED));
    }
}

#[test]
fn retention_skips_paths_until_a_failure_is_tracked() {
    let mut tracker = crate::rules::ExecutionFailureTracker::default();
    retain_active_paths(
        &mut tracker,
        std::iter::once_with(|| panic!("An empty tracker needs no paths")),
    );

    tracker.record_process_failure(r"C:\Tools\app.exe");
    tracker.record_process_failure(r"C:\Games\app.exe");
    retain_active_paths(&mut tracker, ["C:/Tools/app.exe"]);

    assert!(tracker.has_key_failure(r"C:\Tools\app.exe"));
    assert!(!tracker.has_key_failure(r"C:\Games\app.exe"));
}

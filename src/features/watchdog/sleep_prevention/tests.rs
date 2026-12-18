use super::*;
use crate::config::SleepPreventionRule;

impl SleepPreventionPolicy {
    pub(crate) fn observed_pid(&self, pid: u32) -> bool {
        self.matches.apps.keys().any(|key| key.0 == pid)
    }
    pub(crate) fn suppressed_pid(&self, pid: u32) -> bool {
        self.suppressed.keys().any(|key| key.0 == pid)
    }
}

fn context(current_session: Option<u32>, allow_cross_session: bool) -> ProcessContext {
    ProcessContext {
        own_pid: u32::MAX,
        current_session,
        allow_cross_session,
        is_helper: |_| false,
    }
}

pub(crate) fn process(id: u32, path: &str) -> ProcessInfo {
    ProcessInfo {
        id,
        creation_time: Some(u64::from(id)),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
        name: Path::new(path)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .into(),
        image_path: Some(path.into()),
    }
}

pub(crate) fn settings() -> SleepPreventionSettings {
    SleepPreventionSettings {
        enabled: true,
        rules: vec![
            SleepPreventionRule {
                enabled: true,
                selector: r"C:\Apps\worker.exe".into(),
                keep_display_on: false,
            },
            SleepPreventionRule {
                enabled: true,
                selector: r"C:\Apps\video.exe".into(),
                keep_display_on: true,
            },
        ],
    }
}

fn observe(
    policy: &mut SleepPreventionPolicy,
    settings: &SleepPreventionSettings,
    apps: &[ProcessInfo],
) {
    policy.observe(
        settings,
        &ProcessGuardSettings::default(),
        apps,
        context(Some(1), false),
    );
}

#[test]
fn overlapping_rules_combine_requests_until_the_last_matching_app_exits() {
    let settings = settings();
    let mut policy = SleepPreventionPolicy::default();
    let worker = process(7, r"C:\Apps\worker.exe");
    let video = process(8, r"c:\apps\VIDEO.exe");
    observe(&mut policy, &settings, &[worker.clone(), video.clone()]);
    assert_eq!(policy.matches.rules, 2);
    assert_eq!(policy.matches.apps.len(), 2);
    assert_eq!(policy.desired_mode(), SleepPreventionMode::SystemAndDisplay);
    observe(&mut policy, &settings, &[worker]);
    assert_eq!(policy.desired_mode(), SleepPreventionMode::System);
    observe(&mut policy, &settings, &[video]);
    assert_eq!(policy.desired_mode(), SleepPreventionMode::SystemAndDisplay);
    observe(&mut policy, &settings, &[]);
    assert_eq!(policy.desired_mode(), SleepPreventionMode::Off);
}

#[test]
fn name_pattern_matches_verified_copies_and_ignores_protected_or_mismatched_names() {
    let mut settings = settings();
    settings.rules.truncate(1);
    settings.rules[0].selector = ExecutableSelector::from_name("work*.exe").unwrap();
    let mut stale_name = process(9, r"C:\Apps\unrelated.exe");
    stale_name.name = "worker.exe".into();
    let mut critical = process(10, r"C:\Apps\worker-extra.exe");
    critical.is_critical = Some(true);
    let processes = [
        process(7, r"C:\Apps\worker.exe"),
        process(8, r"C:\Other\WORKER.exe"),
        stale_name,
        critical,
    ];
    let mut policy = SleepPreventionPolicy::default();
    observe(&mut policy, &settings, &processes);
    assert!(policy.matches.known);
    assert_eq!(policy.matches.rules, 1);
    assert_eq!(
        policy.matches.apps.keys().copied().collect::<Vec<_>>(),
        [(7, 7), (8, 8)]
    );
}

#[test]
fn app_suspension_withdraws_only_exact_frozen_instances() {
    let settings = settings();
    let worker = settings.rules[0].selector.value();
    let video = settings.rules[1].selector.value();
    let mut apps = [process(7, worker), process(8, video), process(9, video)];
    let mut policy = SleepPreventionPolicy::default();
    observe(&mut policy, &settings, &apps);

    for (frozen, mode) in [
        (&[(8, 8)][..], SleepPreventionMode::SystemAndDisplay),
        (&[(8, 8), (9, 9)], SleepPreventionMode::System),
        (&[(7, 7), (8, 8), (9, 9)], SleepPreventionMode::Off),
        (&[(7, 7), (8, 8)], SleepPreventionMode::SystemAndDisplay),
    ] {
        policy.update_app_suspension(frozen);
        assert_eq!(policy.desired_mode(), mode);
        assert_eq!(policy.matches.apps.len(), 3);
        assert!(policy.suppressed.is_empty());
    }

    apps[1].creation_time = Some(10);
    observe(&mut policy, &settings, &apps);
    policy.update_app_suspension(&[(7, 7), (8, 8), (9, 9)]);
    assert_eq!(policy.desired_mode(), SleepPreventionMode::SystemAndDisplay);
}

#[test]
fn guard_disabled_allows_verified_selectors_and_reenabling_withdraws_the_claim() {
    let path = r"C:\Windows\SystemApps\Package\searchhost.exe";
    let mut settings = settings();
    for selector in [
        path.into(),
        ExecutableSelector::from_name("searchhost.exe").unwrap(),
        ExecutableSelector::from_name("search*.exe").unwrap(),
    ] {
        settings.rules[0].selector = selector;
        let mut process_guard = ProcessGuardSettings::default();
        let worker = process(7, path);
        let mut policy = SleepPreventionPolicy::default();
        let mut observe = |guard: &ProcessGuardSettings, worker| {
            policy.observe(&settings, guard, &[worker], context(Some(1), false));
            policy.desired_mode()
        };
        assert_eq!(
            observe(&process_guard, worker.clone()),
            SleepPreventionMode::Off
        );
        process_guard.set_enabled("searchhost.exe", false);
        let denied = ProcessInfo {
            can_set_information: false,
            ..worker.clone()
        };
        assert_eq!(observe(&process_guard, denied), SleepPreventionMode::Off);
        assert_eq!(observe(&process_guard, worker), SleepPreventionMode::System);
        process_guard.set_enabled("searchhost.exe", true);
        policy.matches.known = false;
        policy.retain_enabled_claims(&settings, &process_guard, false);
        assert_eq!(policy.desired_mode(), SleepPreventionMode::Off);
    }
}

#[test]
fn matching_accepts_a_unicode_basename_candidate_with_the_exact_image_path() {
    let mut settings = settings();
    let path = r"C:\Apps\Éditeur.exe";
    settings.rules[0].selector = path.into();
    let mut worker = process(7, path);
    worker.name = "éditeur.exe".into();

    let matches = match_rules(
        &settings,
        &ProcessGuardSettings::default(),
        &[worker],
        &context(Some(1), false),
    );
    assert!(matches.known);
    assert!(matches.apps.contains_key(&(7, 7)));
}

#[test]
fn literal_filename_whitespace_keeps_sleep_requests_and_rearms_separate() {
    let worker = r"C:\Apps\worker.exe";
    let other = "C:\\Apps\\worker.exe\u{3000}";
    let mut configured = Settings {
        sleep_prevention: settings(),
        ..Settings::default()
    };
    configured.sleep_prevention.rules[1].selector = format!(" {other}").into();
    let apps = [process(7, worker), process(8, other)];
    let mut policy = SleepPreventionPolicy::default();
    policy.note_configuration(&configured);
    observe(&mut policy, &configured.sleep_prevention, &apps[..1]);
    assert_eq!(policy.desired_mode(), SleepPreventionMode::System);
    observe(&mut policy, &configured.sleep_prevention, &apps);
    assert_eq!(policy.matches.apps.len(), 2);
    policy.suppress_current();

    configured.sleep_prevention.rules[0].enabled = false;
    policy.note_configuration(&configured);
    configured.sleep_prevention.rules[0].enabled = true;
    policy.note_configuration(&configured);
    observe(&mut policy, &configured.sleep_prevention, &apps);
    assert_eq!(policy.desired_mode(), SleepPreventionMode::System);
    assert!(policy.suppressed.contains_key(&(8, 8)));
}

#[test]
fn matching_rejects_wrong_paths_protected_apps_and_disallowed_sessions() {
    let settings = settings();
    let mut worker = process(7, r"C:\Apps\worker.exe");
    let baseline = worker.clone();
    assert!(
        match_rules(
            &settings,
            &ProcessGuardSettings::default(),
            &[],
            &context(None, false)
        )
        .known
    );
    for modified in 0..7 {
        worker = baseline.clone();
        match modified {
            0 => worker.image_path = Some(r"C:\Other\worker.exe".into()),
            1 => worker.is_critical = Some(true),
            2 => worker.is_service_account = Some(true),
            3 => worker.session_id = Some(0),
            4 => worker.session_id = Some(2),
            5 => worker.can_set_information = false,
            _ => worker.id = u32::MAX,
        }
        assert!(match_rules(
            &settings,
            &ProcessGuardSettings::default(),
            &[worker],
            &context(Some(1), false)
        )
        .apps
        .is_empty());
    }
    let mut other_session = baseline.clone();
    other_session.session_id = Some(2);
    assert_eq!(
        match_rules(
            &settings,
            &ProcessGuardSettings::default(),
            &[other_session],
            &context(Some(1), true)
        )
        .apps
        .len(),
        1
    );
    for modified in 0..4 {
        worker = baseline.clone();
        match modified {
            0 => worker.image_path = None,
            1 => worker.creation_time = None,
            2 => worker.is_service_account = None,
            _ => worker.session_id = None,
        }
        let matches = match_rules(
            &settings,
            &ProcessGuardSettings::default(),
            &[worker],
            &context(Some(1), false),
        );
        assert!(matches.apps.is_empty());
        assert!(!matches.known);
    }
}

#[test]
fn path_observation_keeps_prior_apps_and_suppression_when_creation_is_unknown() {
    let settings = settings();
    let mut policy = SleepPreventionPolicy::default();
    let mut worker = process(7, r"C:\Apps\worker.exe");
    observe(&mut policy, &settings, std::slice::from_ref(&worker));

    worker.name = "unrelated.exe".into();
    worker.image_path = None;
    assert!(policy.needs_path_observation(&worker, &settings, &ProcessGuardSettings::default()));
    worker.creation_time = None;
    assert!(policy.needs_path_observation(&worker, &settings, &ProcessGuardSettings::default()));

    policy.suppress_current();
    policy.matches = Matches::default();
    assert!(policy.needs_path_observation(&worker, &settings, &ProcessGuardSettings::default()));
    worker.creation_time = Some(99);
    assert!(!policy.needs_path_observation(&worker, &settings, &ProcessGuardSettings::default()));
}

#[test]
fn sleep_suppression_survives_unknown_observations_and_pid_reuse_cannot_inherit_it() {
    let settings = settings();
    let mut policy = SleepPreventionPolicy::default();
    let mut worker = process(7, r"C:\Apps\worker.exe");
    observe(&mut policy, &settings, std::slice::from_ref(&worker));
    policy.suppress_current();
    observe(&mut policy, &settings, std::slice::from_ref(&worker));
    assert_eq!(policy.desired_mode(), SleepPreventionMode::Off);
    worker.creation_time = None;
    worker.image_path = None;
    observe(&mut policy, &settings, &[worker]);
    assert_eq!(policy.suppressed.len(), 1);
    worker = process(7, r"C:\Apps\worker.exe");
    observe(&mut policy, &settings, std::slice::from_ref(&worker));
    assert_eq!(policy.desired_mode(), SleepPreventionMode::Off);
    worker.creation_time = Some(99);
    observe(&mut policy, &settings, &[worker]);
    assert!(policy.suppressed.is_empty());
    assert_eq!(policy.desired_mode(), SleepPreventionMode::System);
}

#[test]
fn unknown_observations_retain_counts_without_adding_requests_and_rule_withdrawal_still_applies() {
    let mut settings = settings();
    let mut policy = SleepPreventionPolicy::default();
    let mut video = process(8, r"C:\Apps\video.exe");
    observe(&mut policy, &settings, std::slice::from_ref(&video));
    let both = SleepPreventionRequests {
        system: true,
        display: true,
    };
    policy.observe(
        &settings,
        &ProcessGuardSettings::default(),
        std::slice::from_ref(&video),
        context(None, false),
    );
    assert!(!policy.matches.known);
    assert_eq!(
        policy.permitted_mode(both),
        SleepPreventionMode::SystemAndDisplay
    );

    video.image_path = None;
    video.creation_time = None;
    observe(&mut policy, &settings, &[video]);
    assert!(!policy.matches.known);
    let system = SleepPreventionRequests {
        system: true,
        display: false,
    };
    assert_eq!(
        policy.permitted_mode(both),
        SleepPreventionMode::SystemAndDisplay
    );
    assert_eq!(policy.permitted_mode(system), SleepPreventionMode::System);
    assert_eq!(
        policy.permitted_mode(SleepPreventionRequests::default()),
        SleepPreventionMode::Off
    );

    settings.rules[1].keep_display_on = false;
    policy.retain_enabled_claims(&settings, &ProcessGuardSettings::default(), false);
    assert_eq!(policy.permitted_mode(both), SleepPreventionMode::System);
    settings.rules[1].enabled = false;
    policy.retain_enabled_claims(&settings, &ProcessGuardSettings::default(), false);
    assert_eq!(policy.permitted_mode(both), SleepPreventionMode::Off);
    assert!(policy.matches.apps.is_empty());
}

#[test]
fn cross_session_opt_out_releases_old_claims_even_when_observations_are_unavailable() {
    let settings = settings();
    let mut policy = SleepPreventionPolicy::default();
    let mut worker = process(7, r"C:\Apps\worker.exe");
    worker.session_id = Some(2);
    policy.observe(
        &settings,
        &ProcessGuardSettings::default(),
        &[worker],
        context(Some(1), true),
    );
    assert_eq!(policy.desired_mode(), SleepPreventionMode::System);
    policy.matches.known = false;
    policy.retain_enabled_claims(&settings, &ProcessGuardSettings::default(), false);
    assert_eq!(
        policy.permitted_mode(SleepPreventionRequests {
            system: true,
            display: false
        }),
        SleepPreventionMode::Off
    );
}

#[test]
fn fresh_rule_opt_ins_do_not_inherit_pending_sleep_suppression() {
    let rules = settings();
    for previous in [
        SleepPreventionSettings::default(),
        SleepPreventionSettings {
            enabled: true,
            ..Default::default()
        },
        SleepPreventionSettings {
            enabled: true,
            rules: rules.rules[..1].to_vec(),
        },
    ] {
        let previously_configured = previous.rules.len();
        let mut configured = Settings {
            sleep_prevention: previous,
            ..Settings::default()
        };
        let mut policy = SleepPreventionPolicy::default();
        policy.note_configuration(&configured);
        policy.suppress_current();
        configured.sleep_prevention = rules.clone();
        policy.note_configuration(&configured);
        observe(
            &mut policy,
            &configured.sleep_prevention,
            &[
                process(7, r"C:\Apps\worker.exe"),
                process(8, r"C:\Apps\video.exe"),
            ],
        );
        assert_eq!(policy.suppressed.len(), previously_configured);
        assert_eq!(policy.desired_mode(), SleepPreventionMode::SystemAndDisplay);
    }
}

#[test]
fn helper_check_runs_only_for_matching_names_and_excludes_the_helper() {
    let ctx = ProcessContext {
        is_helper: |pid| {
            assert_eq!(pid, 7);
            true
        },
        ..context(Some(1), false)
    };
    let matches = match_rules(
        &settings(),
        &ProcessGuardSettings::default(),
        &[
            process(8, r"C:\Apps\other.exe"),
            process(7, r"C:\Apps\worker.exe"),
        ],
        &ctx,
    );
    assert!(matches.known);
    assert_eq!(matches.rules, 0);
    assert!(matches.apps.is_empty());
}

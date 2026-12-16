use super::*;

#[test]
fn builtin_exclusions_cover_sensitive_windows_processes() {
    let guard = ProcessGuardSettings::default();
    assert!(guard.excludes("csrss.exe"));
    assert!(guard.excludes("winlogon.exe"));
    assert!(!guard.excludes("worker.exe"));
}

#[test]
fn trim_eligibility_rearms_only_after_process_activity() {
    let now = Instant::now();
    let mut process = IdleQualification::default();
    let idle_duration = Duration::from_secs(300);

    assert!(!process.ready_to_trim(0.0, idle_duration, now));
    assert!(process.ready_to_trim(0.0, idle_duration, now + idle_duration));

    process.trimmed_while_idle = true;
    assert!(!process.ready_to_trim(0.0, idle_duration, now + idle_duration));
    assert!(!process.ready_to_trim(2.0, idle_duration, now + idle_duration));
    assert!(!process.trimmed_while_idle);
}

#[test]
fn exact_idle_and_cooldown_boundaries_use_the_observation_clock() {
    let now = Instant::now();
    let mut idle = IdleQualification::default();
    assert!(idle.ready_to_trim(1.0, Duration::ZERO, now));
    let mut attempts = 1;
    assert_eq!(idle.reserve_attempt(now, &mut attempts), Attempt::Trim);
    assert_eq!(attempts, 0);
    let deadline = now + Duration::from_secs(60);
    assert_eq!(
        idle.reserve_attempt(deadline - Duration::from_nanos(1), &mut attempts),
        Attempt::CoolingDown
    );
    assert_eq!(
        idle.reserve_attempt(deadline, &mut attempts),
        Attempt::Deferred
    );
    let mut next = 1;
    assert_eq!(idle.reserve_attempt(deadline, &mut next), Attempt::Trim);
    assert_eq!(next, 0);
}

#[test]
fn catalog_requires_a_verified_interactive_generation() {
    let guard = ProcessGuardSettings::default();
    let mut process = ProcessInfo::from_entry(42, 1, "worker.exe".into());
    process.creation_time = Some(73);
    process.session_id = Some(1);
    process.is_service_account = Some(false);
    let generation = |row: &ProcessInfo| eligible_generation(row, 9, &guard, &BTreeSet::new());
    assert_eq!(generation(&process), None);
    process.is_critical = Some(false);
    assert_eq!(generation(&process), Some(73));
    assert_eq!(
        eligible_generation(&process, 42, &guard, &BTreeSet::new()),
        None
    );
    assert_eq!(
        eligible_generation(&process, 9, &guard, &BTreeSet::from([42])),
        None
    );
    process.creation_time = None;
    assert_eq!(generation(&process), None);
}

#[test]
fn uncertain_saved_exclusions_defer_trimming_without_losing_failures() {
    assert!(!eligible_executable(SavedExclusionMatch::Unavailable));
    assert!(retain_failure_history(SavedExclusionMatch::Unavailable));
    assert!(!retain_failure_history(SavedExclusionMatch::Matched));
    assert!(!eligible_executable(SavedExclusionMatch::Matched));
    assert!(eligible_executable(SavedExclusionMatch::Unmatched));
    assert!(eligible_executable(SavedExclusionMatch::Unrepresentable));
}

#[test]
fn only_requested_window_matches_block_trimming() {
    let mut settings = MemoryTrimSettings::default();
    let focused = WindowExclusions::from_settings(&settings);
    assert!(!focused.allows(true, false));
    assert!(focused.allows(false, true));

    settings.exclude_foreground = false;
    settings.exclude_visible_windows = true;
    let visible = WindowExclusions::from_settings(&settings);
    assert!(visible.allows(true, false));
    assert!(!visible.allows(false, true));
    assert!(!visible.allows(true, true));
}

#[test]
fn manual_skips_cpu_but_both_modes_require_the_working_set_floor() {
    let settings = MemoryTrimSettings {
        process_working_set_threshold_mb: 1,
        ..Default::default()
    };
    let manual = TrimPass::new(MemoryTrimMode::Manual, &settings);
    let automatic = TrimPass::new(MemoryTrimMode::Automatic, &settings);
    let mut sample = MemoryTrimProcessSample {
        working_set_bytes: MB - 1,
        cpu: None,
    };
    assert!(!manual.needs_cpu() && automatic.needs_cpu());
    for pass in [&manual, &automatic] {
        assert_eq!(pass.assess(sample), SampleDecision::BelowMinimum);
    }
    sample.working_set_bytes = MB;
    assert_eq!(manual.assess(sample), SampleDecision::Manual);
    assert_eq!(automatic.assess(sample), SampleDecision::MissingCpu);
    let cpu = ProcessCpuSample {
        cpu_time_100ns: 1,
        sampled_at: Instant::now(),
    };
    sample.cpu = Some(cpu);
    assert_eq!(automatic.assess(sample), SampleDecision::CheckIdle(cpu));
}

use super::*;
use crate::{
    config::{
        ExecutableNamePattern, ResourceThresholdsAction, ResourceThresholdsMemoryUnit,
        ResourceThresholdsRule, TestIdentity,
    },
    runtime::observations::process_cpu_time_percent,
};

const CPUS: usize = 4;

fn executables() -> Executables<TestIdentity> {
    Executables {
        identity: TestIdentity,
        verified_match: |process, selected| {
            let path = Path::new(selected);
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    executable_basename_may_match(&process.name, name, &TestIdentity)
                })
                && process
                    .image_path
                    .as_deref()
                    .is_some_and(|image| image.is_absolute() && TestIdentity.same_path(image, path))
        },
    }
}

fn cpu_usage(previous: ProcessCpuSample, current: ProcessCpuSample) -> Option<f32> {
    process_cpu_time_percent(previous, current, CPUS)
}

impl ResourceThresholdsPolicy {
    pub(crate) fn evaluate(
        &mut self,
        settings: &ResourceThresholdsSettings,
        processes: &[ProcessInfo],
        samples: &BTreeMap<u32, ProcessResourceSample>,
        total_memory: Option<u64>,
        now: Instant,
    ) -> (ResourceThresholdsSnapshot, Vec<ResourceThresholdsEvent>) {
        self.evaluate_catalog(
            settings,
            Candidates {
                matched: processes.iter().collect(),
                gaps: BTreeMap::new(),
            },
            Readings {
                samples,
                total_memory,
                now,
                own_pid: 0,
            },
            &executables(),
            cpu_usage,
        )
    }
}

pub(crate) fn process() -> ProcessInfo {
    ProcessInfo {
        id: 987654,
        creation_time: Some(10),
        parent_id: None,
        session_id: Some(1),
        user_name: None,
        is_service_account: Some(false),
        is_critical: Some(false),
        can_set_information: true,
        name: "test.exe".into(),
        image_path: Some(r"C:\Apps\test.exe".into()),
    }
}

pub(crate) fn settings() -> ResourceThresholdsSettings {
    let mut rule = ResourceThresholdsRule::new(r"C:\Apps\test.exe".into());
    rule.cpu.enabled = false;
    rule.memory.enabled = true;
    ResourceThresholdsSettings {
        enabled: true,
        sustained_seconds: 2,
        rules: vec![rule],
        ..Default::default()
    }
}

#[test]
fn only_known_exact_candidates_can_request_fallback_and_a_stale_sample_cannot_qualify() {
    let mut settings = settings();
    let guard = ProcessGuardSettings::default();
    let mut policy = ResourceThresholdsPolicy::default();
    let plan = policy.prepare(&settings, &guard, true).unwrap();
    let reads = Executables {
        identity: TestIdentity,
        verified_match: |row, path| {
            assert_eq!((row.id, row.creation_time), (1, Some(10)));
            assert!(row.image_path.is_none());
            assert_eq!(path, r"C:\Apps\test.exe");
            true
        },
    };
    let rows = [
        ProcessInfo {
            id: 1,
            image_path: None,
            ..process()
        },
        ProcessInfo {
            id: 2,
            creation_time: None,
            image_path: None,
            ..process()
        },
        ProcessInfo { id: 3, ..process() },
    ];
    let selected = plan.select(&rows, |id| id == 3, &reads);
    assert!(selected.processes().map(|row| row.id).eq([1]));
    let now = Instant::now();
    let mut samples = sample(&rows[0], now, Some(950));
    samples.get_mut(&1).unwrap().creation_time += 1;
    let (status, events) = policy.evaluate_catalog(
        &settings,
        selected,
        Readings {
            samples: &samples,
            total_memory: Some(1000),
            now,
            own_pid: 0,
        },
        &reads,
        |_, _| panic!("no CPU interval"),
    );
    assert_eq!(
        (status.monitored_processes, status.skipped_processes),
        (0, 1)
    );
    assert!(events.is_empty());

    settings.rules[0].selector = ResourceThresholdsSelector::ExactName {
        executable_name: "test.exe".into(),
    };
    let plan = policy.prepare(&settings, &guard, true).unwrap();
    let cached_only = Executables {
        identity: TestIdentity,
        verified_match: |_, _| panic!("name rules must use the observed image"),
    };
    let selected = plan.select(&rows, |_| false, &cached_only);
    assert!(selected.processes().map(|row| row.id).eq([3]));
}

#[test]
fn path_observation_keeps_selector_candidates_and_possible_prior_members() {
    let mut disabled = ResourceThresholdsRule::new(r"C:\Apps\disabled.exe".into());
    disabled.enabled = false;
    let settings = ResourceThresholdsSettings {
        rules: vec![
            ResourceThresholdsRule::new(r"C:\Apps\Éditor.exe".into()),
            ResourceThresholdsRule::with_selector(ResourceThresholdsSelector::ExactName {
                executable_name: "Player.exe".into(),
            }),
            disabled,
        ],
        ..settings()
    };
    let mut process = process();
    process.image_path = None;
    let prior_members = BTreeSet::from([(process.id, 11)]);

    for (name, expected) in [
        ("  éditor.EXE  ", true),
        ("PLAYER.exe", true),
        (" PLAYER.exe", false),
        ("disabled.exe", false),
        ("unrelated.exe", false),
    ] {
        process.name = name.into();
        assert_eq!(
            needs_path_observation(&process, &settings, &prior_members, &TestIdentity),
            expected
        );
    }
    process.creation_time = None;
    assert!(needs_path_observation(
        &process,
        &settings,
        &prior_members,
        &TestIdentity
    ));
    process.creation_time = Some(11);
    assert!(needs_path_observation(
        &process,
        &settings,
        &prior_members,
        &TestIdentity
    ));
}

#[test]
fn sampling_reads_memory_only_when_an_enabled_rule_monitors_it() {
    let mut settings = settings();
    let mut memory_rule = settings.rules.pop().unwrap();
    memory_rule.enabled = false;
    settings
        .rules
        .push(ResourceThresholdsRule::new(r"C:\Apps\cpu.exe".into()));
    assert!(!needs_working_sets(&settings));

    settings.rules.push(memory_rule);
    assert!(!needs_working_sets(&settings));

    settings.rules[1].enabled = true;
    assert!(needs_working_sets(&settings));
    settings.rules[0].enabled = false;
    assert!(needs_working_sets(&settings));
}

fn sample(
    process: &ProcessInfo,
    now: Instant,
    memory: Option<u64>,
) -> BTreeMap<u32, ProcessResourceSample> {
    BTreeMap::from([(
        process.id,
        ProcessResourceSample {
            cpu: ProcessCpuSample {
                cpu_time_100ns: 1,
                sampled_at: now,
            },
            creation_time: process.creation_time.unwrap(),
            working_set_bytes: memory,
            private_commit_bytes: None,
            efficiency_mode: None,
        },
    )])
}

pub(crate) fn tick(
    manager: &mut ResourceThresholdsPolicy,
    settings: &ResourceThresholdsSettings,
    process: &ProcessInfo,
    start: Instant,
    seconds: u64,
    memory: Option<u64>,
) -> Vec<ResourceThresholdsEvent> {
    let now = start + Duration::from_secs(seconds);
    manager
        .evaluate(
            settings,
            std::slice::from_ref(process),
            &sample(process, now, memory),
            Some(1000),
            now,
        )
        .1
}

#[test]
fn restart_without_notifications_waits_for_sustained_usage_and_a_fresh_app_incident() {
    let mut manager = ResourceThresholdsPolicy::default();
    let mut settings = settings();
    settings.notify = false;
    settings.rules[0].memory.critical.action = ResourceThresholdsAction::Restart;
    let mut process = process();
    let start = Instant::now();
    for second in 0..2 {
        assert!(tick(&mut manager, &settings, &process, start, second, Some(950)).is_empty());
    }
    let events = tick(&mut manager, &settings, &process, start, 2, Some(950));
    assert_eq!(events.len(), 1);
    assert!(events[0].critical);
    assert!(!events[0].notify);
    assert_eq!(events[0].response.action, ResourceThresholdsAction::Restart);
    assert!(tick(&mut manager, &settings, &process, start, 3, Some(950)).is_empty());
    process.creation_time = Some(20);
    for second in 4..6 {
        assert!(tick(&mut manager, &settings, &process, start, second, Some(950)).is_empty());
    }
    let events = tick(&mut manager, &settings, &process, start, 6, Some(950));
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].targets[0].creation_time, 20);
    assert_eq!(events[0].response.action, ResourceThresholdsAction::Restart);
}

#[test]
fn sustained_memory_trim_captures_only_instances_of_the_selected_path() {
    let mut manager = ResourceThresholdsPolicy::default();
    let mut settings = settings();
    settings.rules[0].memory.warning.action = ResourceThresholdsAction::TrimMemory;
    let first = process();
    let second = ProcessInfo {
        id: first.id + 1,
        creation_time: Some(20),
        ..first.clone()
    };
    let other = ProcessInfo {
        id: first.id + 2,
        image_path: Some(r"C:\Other\test.exe".into()),
        ..first.clone()
    };
    let expected_path = first.image_path.clone().unwrap();
    let expected_identities = [(first.id, 10), (second.id, 20)];
    let processes = [first, second, other];
    let start = Instant::now();
    let mut evaluate = |seconds, bytes| {
        let now = start + Duration::from_secs(seconds);
        let samples = processes
            .iter()
            .flat_map(|process| sample(process, now, Some(bytes)))
            .collect();
        manager
            .evaluate(&settings, &processes, &samples, Some(1000), now)
            .1
    };

    assert!(evaluate(0, 350).is_empty());
    assert!(evaluate(1, 350).is_empty());
    let events = evaluate(2, 350);
    assert!(matches!(&events[..], [event] if !event.critical
        && event.response.action == ResourceThresholdsAction::TrimMemory
        && event.value == 70.0));
    let [event] = events.as_slice() else {
        panic!("expected one trim event");
    };
    assert_eq!(
        event
            .targets
            .iter()
            .map(|target| (target.id, target.creation_time))
            .collect::<Vec<_>>(),
        expected_identities,
    );
    assert!(event
        .targets
        .iter()
        .all(|target| target.executable_path == expected_path));
    assert!(evaluate(3, 350).is_empty());
}

#[test]
fn notification_edits_preserve_qualification_actions_and_incidents() {
    let mut manager = ResourceThresholdsPolicy::default();
    let mut settings = settings();
    settings.rules[0].memory.critical.action = ResourceThresholdsAction::Restart;
    let process = process();
    let start = Instant::now();

    assert!(tick(&mut manager, &settings, &process, start, 0, Some(750)).is_empty());
    settings.rules[0].notify = false;
    let warning = tick(&mut manager, &settings, &process, start, 2, Some(750));
    assert!(matches!(&warning[..], [event] if !event.critical
        && !event.notify
        && event.response.action == ResourceThresholdsAction::Alert
        && event.targets.is_empty()));

    settings.rules[0].notify = true;
    assert!(tick(&mut manager, &settings, &process, start, 3, Some(950)).is_empty());
    settings.notify = false;
    let critical = tick(&mut manager, &settings, &process, start, 5, Some(950));
    assert!(matches!(&critical[..], [event] if event.critical && !event.notify));
    assert_eq!(
        critical[0].response.action,
        ResourceThresholdsAction::Restart
    );

    settings.notify = true;
    assert!(tick(&mut manager, &settings, &process, start, 6, Some(950)).is_empty());
    assert!(tick(&mut manager, &settings, &process, start, 7, Some(500)).is_empty());
    assert!(tick(&mut manager, &settings, &process, start, 8, Some(950)).is_empty());
    let next_incident = tick(&mut manager, &settings, &process, start, 10, Some(950));
    assert!(matches!(&next_incident[..], [event] if event.critical && event.notify));
}

#[test]
fn critical_only_response_clears_alerting_and_rearms_after_recovery() {
    let mut manager = ResourceThresholdsPolicy::default();
    let mut settings = settings();
    settings.notify = false;
    settings.rules[0].memory.warning.action = ResourceThresholdsAction::None;
    settings.rules[0].memory.critical.action = ResourceThresholdsAction::Terminate;
    let process = process();
    let start = Instant::now();
    let mut evaluate = |seconds, bytes| {
        let now = start + Duration::from_secs(seconds);
        manager.evaluate(
            &settings,
            std::slice::from_ref(&process),
            &sample(&process, now, Some(bytes)),
            Some(1000),
            now,
        )
    };

    assert!(evaluate(0, 950).1.is_empty());
    let (alerting, events) = evaluate(2, 950);
    assert_eq!(alerting.alerting_processes, 1);
    assert!(matches!(&events[..], [event] if event.critical));

    let (recovered, events) = evaluate(3, 800);
    assert_eq!(recovered.alerting_processes, 0);
    assert!(events.is_empty());

    assert!(evaluate(4, 950).1.is_empty());
    let (_, events) = evaluate(6, 950);
    assert!(matches!(&events[..], [event] if event.critical));
}

#[test]
fn sustained_warning_escalates_once_and_rearms_only_after_recovery() {
    let mut manager = ResourceThresholdsPolicy::default();
    let mut settings = settings();
    settings.rules[0].memory.critical.action = ResourceThresholdsAction::Terminate;
    let process = process();
    let start = Instant::now();
    assert!(tick(&mut manager, &settings, &process, start, 0, Some(750)).is_empty());
    assert!(tick(&mut manager, &settings, &process, start, 1, Some(750)).is_empty());
    let warning = tick(&mut manager, &settings, &process, start, 2, Some(750));
    assert_eq!(warning.len(), 1);
    assert!(!warning[0].critical);
    assert_eq!(warning[0].response.action, ResourceThresholdsAction::Alert);
    assert!(warning[0].notify);
    assert!(tick(&mut manager, &settings, &process, start, 3, Some(950)).is_empty());
    assert!(tick(&mut manager, &settings, &process, start, 4, Some(950)).is_empty());
    let critical = tick(&mut manager, &settings, &process, start, 5, Some(950));
    assert_eq!(critical.len(), 1);
    assert!(critical[0].critical);
    assert_eq!(critical[0].targets[0].creation_time, 10);
    assert_eq!(
        critical[0].response.action,
        ResourceThresholdsAction::Terminate
    );
    assert!(tick(&mut manager, &settings, &process, start, 6, Some(950)).is_empty());
    assert!(tick(&mut manager, &settings, &process, start, 7, Some(690)).is_empty());
    for second in 8..=10 {
        assert!(tick(&mut manager, &settings, &process, start, second, Some(750)).is_empty());
    }
    assert!(tick(&mut manager, &settings, &process, start, 11, Some(500)).is_empty());
    for second in 12..14 {
        assert!(tick(&mut manager, &settings, &process, start, second, Some(950)).is_empty());
    }
    let events = tick(&mut manager, &settings, &process, start, 14, Some(950));
    assert_eq!(events.len(), 1);
    assert!(events[0].critical);
}

#[test]
fn threshold_qualifies_at_equality_and_rearms_only_below_the_recovery_margin() {
    let mut threshold = ThresholdState::default();
    let start = Instant::now();
    let mut observe = |second, value| {
        threshold.observe(
            value,
            100,
            Duration::from_secs(1),
            start + Duration::from_secs(second),
        )
    };

    assert!(!observe(0, 100.0));
    assert!(observe(1, 100.0));
    assert!(!observe(2, 95.0));
    assert!(!observe(3, 100.0));
    assert!(!observe(4, 100.0));
    assert!(!observe(5, 94.9));
    assert!(!observe(6, 100.0));
    assert!(observe(7, 100.0));
}

#[test]
fn missing_samples_restarts_duration_and_replaced_or_protected_processes_cannot_inherit_it() {
    let mut manager = ResourceThresholdsPolicy::default();
    let settings = settings();
    let mut process = process();
    let start = Instant::now();
    assert!(tick(&mut manager, &settings, &process, start, 0, Some(950)).is_empty());
    assert!(tick(&mut manager, &settings, &process, start, 1, None).is_empty());
    assert!(tick(&mut manager, &settings, &process, start, 2, Some(950)).is_empty());
    process.creation_time = Some(20);
    assert!(tick(&mut manager, &settings, &process, start, 3, Some(950)).is_empty());
    assert!(tick(&mut manager, &settings, &process, start, 4, Some(950)).is_empty());
    process.is_critical = None;
    assert!(tick(&mut manager, &settings, &process, start, 5, Some(950)).is_empty());
    process.is_critical = Some(true);
    assert!(tick(&mut manager, &settings, &process, start, 6, Some(950)).is_empty());
    process.is_critical = Some(false);
    assert!(tick(&mut manager, &settings, &process, start, 7, Some(950)).is_empty());
    let now = start + Duration::from_secs(9);
    let mut samples = sample(&process, now, Some(950));
    samples.get_mut(&process.id).unwrap().creation_time = 30;
    assert!(manager
        .evaluate(&settings, &[process], &samples, Some(1000), now)
        .1
        .is_empty());
}

#[test]
fn gaps_settings_changes_and_disabling_reset_observation_without_actions() {
    let mut manager = ResourceThresholdsPolicy::default();
    let mut settings = settings();
    let process = process();
    let start = Instant::now();
    assert!(tick(&mut manager, &settings, &process, start, 0, Some(950)).is_empty());
    assert!(tick(&mut manager, &settings, &process, start, 10, Some(950)).is_empty());
    assert!(tick(&mut manager, &settings, &process, start, 11, Some(950)).is_empty());
    assert_eq!(
        tick(&mut manager, &settings, &process, start, 12, Some(950)).len(),
        1
    );
    for second in 20..=22 {
        assert!(tick(&mut manager, &settings, &process, start, second, Some(950)).is_empty());
    }
    settings.rules[0].memory.warning.action = ResourceThresholdsAction::None;
    assert!(tick(&mut manager, &settings, &process, start, 23, Some(950)).is_empty());
    assert_eq!(
        manager.prepare(&settings, &Default::default(), false).err(),
        Some(ResourceThresholdsSnapshot::default())
    );
    assert!(manager.states.is_empty());
    assert!(tick(&mut manager, &settings, &process, start, 25, Some(950)).is_empty());
    settings.enabled = false;
    assert_eq!(
        manager.prepare(&settings, &Default::default(), true).err(),
        Some(ResourceThresholdsSnapshot::default())
    );
    assert!(manager.states.is_empty());
}

#[test]
fn cpu_and_memory_fire_together_and_missing_memory_does_not_reset_cpu() {
    let mut settings = settings();
    settings.rules[0].cpu.enabled = true;
    settings.rules[0].memory.critical.action = ResourceThresholdsAction::Terminate;
    let mut manager = ResourceThresholdsPolicy::default();
    let process = process();
    let start = Instant::now();
    let capacity = CPUS as u64;
    let mut cpu_time = 1;
    let mut tick_both = |second, memory, cpu_percent| {
        let now = start + Duration::from_secs(second);
        let mut samples = sample(&process, now, memory);
        cpu_time += capacity * cpu_percent * 100_000;
        samples.get_mut(&process.id).unwrap().cpu.cpu_time_100ns = cpu_time;
        manager.evaluate(
            &settings,
            std::slice::from_ref(&process),
            &samples,
            Some(1000),
            now,
        )
    };
    assert!(tick_both(0, Some(0), 0).1.is_empty());
    assert!(tick_both(1, Some(950), 80).1.is_empty());
    assert!(tick_both(2, Some(950), 80).1.is_empty());
    let (status, events) = tick_both(3, Some(950), 80);
    assert_eq!(status.monitored_processes, 1);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].metric, ResourceThresholdsMetric::CpuPercent);
    assert!(!events[0].critical);
    assert_eq!(events[0].response.action, ResourceThresholdsAction::Alert);
    assert_eq!(events[1].metric, ResourceThresholdsMetric::MemoryPercent);
    assert!(events[1].critical);
    assert_eq!(
        events[1].response.action,
        ResourceThresholdsAction::Terminate
    );
    assert!(tick_both(4, None, 95).1.is_empty());
    assert!(tick_both(5, None, 95).1.is_empty());
    let events = tick_both(6, None, 95).1;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].metric, ResourceThresholdsMetric::CpuPercent);
    assert!(events[0].critical);
    assert_eq!(events[0].response.action, ResourceThresholdsAction::Alert);
}

#[test]
fn working_set_uses_physical_memory_and_cpu_requires_an_interval() {
    let now = Instant::now();
    let process = process();
    let mut sample = sample(&process, now, Some(512 * 1_000_000))[&process.id];
    sample.private_commit_bytes = Some(384_500_000);
    assert_eq!(
        combined_metric_value(
            ResourceThresholdsMetric::MemoryPercent,
            &[(&process, &sample)],
            |_, _| None,
            Some(1024 * 1_000_000)
        ),
        Some(50.0)
    );
    assert_eq!(
        combined_metric_value(
            ResourceThresholdsMetric::MemoryPercent,
            &[(&process, &sample)],
            |_, _| None,
            Some(0)
        ),
        None
    );
    assert_eq!(
        combined_metric_value(
            ResourceThresholdsMetric::CpuPercent,
            &[(&process, &sample)],
            |_, _| None,
            None
        ),
        None
    );
    let previous = sample.cpu;
    sample.cpu.sampled_at += Duration::from_secs(1);
    sample.cpu.cpu_time_100ns += 5_000_000;
    let cpus = CPUS;

    let actual = combined_metric_value(
        ResourceThresholdsMetric::CpuPercent,
        &[(&process, &sample)],
        |_, sample| cpu_usage(previous, sample.cpu),
        None,
    )
    .unwrap();
    assert!((actual - 50.0 / cpus as f64).abs() < 0.001);
    sample.cpu.cpu_time_100ns = 0;
    assert_eq!(
        combined_metric_value(
            ResourceThresholdsMetric::CpuPercent,
            &[(&process, &sample)],
            |_, sample| cpu_usage(previous, sample.cpu),
            None,
        ),
        None
    );
}

#[test]
fn switching_to_working_set_mb_restarts_the_timer_and_qualifies_at_exact_combined_bytes() {
    let mut settings = settings();
    let mut manager = ResourceThresholdsPolicy::default();
    let processes: [_; 3] = std::array::from_fn(|offset| {
        let mut member = process();
        member.id += offset as u32;
        member
    });
    let start = Instant::now();
    let mut observe = |settings: &ResourceThresholdsSettings, second, total_memory| {
        let now = start + Duration::from_secs(second);
        // Divide the integer sum to avoid rounding an exact threshold down.
        let samples = processes
            .iter()
            .zip([191_722, 66_664_431, 3_143_847])
            .flat_map(|(process, bytes)| sample(process, now, Some(bytes)))
            .collect();
        manager
            .evaluate(settings, &processes, &samples, total_memory, now)
            .1
    };

    for second in 0..2 {
        assert!(observe(&settings, second, Some(80_000_000)).is_empty());
    }
    settings.rules[0].memory_unit = ResourceThresholdsMemoryUnit::Megabytes;
    assert!(settings.validate().is_ok());
    for second in 2..4 {
        assert!(observe(&settings, second, None).is_empty());
    }
    let events = observe(&settings, 4, None);
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event.metric, ResourceThresholdsMetric::MemoryMb);
    assert_eq!(event.value, 70.0);
    assert_eq!(event.process_count, 3);
    assert!(!event.critical);
    assert!(observe(&settings, 5, None).is_empty());
}

#[test]
fn disabled_critical_response_does_not_mask_an_enabled_warning() {
    let mut manager = ResourceThresholdsPolicy::default();
    let mut settings = settings();
    settings.rules[0].memory.warning.action = ResourceThresholdsAction::Terminate;
    settings.rules[0].memory.critical.action = ResourceThresholdsAction::None;
    let process = process();
    let start = Instant::now();
    for second in 0..2 {
        assert!(tick(&mut manager, &settings, &process, start, second, Some(950)).is_empty());
    }
    let events = tick(&mut manager, &settings, &process, start, 2, Some(950));
    assert_eq!(events.len(), 1);
    assert!(!events[0].critical);
    assert!(events[0].notify);
    assert_eq!(
        events[0].response.action,
        ResourceThresholdsAction::Terminate
    );
    settings.rules[0].memory.warning.action = ResourceThresholdsAction::None;
    for second in 3..7 {
        assert!(tick(&mut manager, &settings, &process, start, second, Some(950)).is_empty());
    }
}

#[test]
fn shared_duration_changes_restart_observation_for_every_rule() {
    let mut settings = settings();
    settings.rules[0].memory.critical.action = ResourceThresholdsAction::Terminate;
    let mut other = process();
    other.id += 1;
    other.name = "other.exe".into();
    other.image_path = Some(r"C:\Apps\other.exe".into());
    let mut rule = settings.rules[0].clone();
    rule.selector = ResourceThresholdsSelector::ExactPath {
        executable_path: r"C:\Apps\other.exe".into(),
    };
    settings.rules.push(rule);
    let processes = [process(), other];
    let mut manager = ResourceThresholdsPolicy::default();
    let start = Instant::now();
    let mut observe = |settings: &ResourceThresholdsSettings, second| {
        let now = start + Duration::from_secs(second);
        let samples = processes
            .iter()
            .flat_map(|p| sample(p, now, Some(950)))
            .collect();
        manager
            .evaluate(settings, &processes, &samples, Some(1000), now)
            .1
    };
    assert!(observe(&settings, 0).is_empty());
    assert!(observe(&settings, 1).is_empty());
    let events = observe(&settings, 2);
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| event.notify && event.critical));
    settings.sustained_seconds = 3;
    assert!(observe(&settings, 3).is_empty());
    assert!(observe(&settings, 4).is_empty());
    assert!(observe(&settings, 5).is_empty());
    let events = observe(&settings, 6);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].targets[0].id, processes[0].id);
    assert_eq!(events[1].targets[0].id, processes[1].id);
}

#[test]
fn memory_thresholds_use_one_combined_app_total_and_capture_only_matching_members() {
    let mut settings = settings();
    settings.rules[0].memory.critical.action = ResourceThresholdsAction::Terminate;
    let mut second = process();
    second.id += 1;
    second.creation_time = Some(20);
    let mut unrelated = process();
    unrelated.id += 2;
    unrelated.image_path = Some(r"C:\Other\test.exe".into());
    let processes = [process(), second, unrelated];
    let mut manager = ResourceThresholdsPolicy::default();
    let start = Instant::now();
    let mut observe = |second, memory: u64| {
        let now = start + Duration::from_secs(second);
        let samples = processes
            .iter()
            .flat_map(|p| sample(p, now, Some(memory * 1_000_000)))
            .collect();
        manager.evaluate(&settings, &processes, &samples, Some(100 * 1_000_000), now)
    };
    assert!(observe(0, 40).1.is_empty());
    assert!(observe(1, 40).1.is_empty());
    let (status, events) = observe(2, 40);
    assert_eq!(status.monitored_processes, 2);
    assert_eq!(status.alerting_processes, 2);
    assert_eq!(events.len(), 1);
    assert!(!events[0].critical);
    assert_eq!(events[0].value, 80.0);
    assert_eq!(events[0].response.action, ResourceThresholdsAction::Alert);
    assert!(events[0].targets.is_empty());
    assert!(observe(3, 48).1.is_empty());
    assert!(observe(4, 48).1.is_empty());
    let (_, events) = observe(5, 48);
    assert_eq!(events.len(), 1);
    assert!(events[0].critical);
    assert_eq!(events[0].value, 96.0);
    assert_eq!(
        events[0]
            .targets
            .iter()
            .map(|t| (t.id, t.creation_time))
            .collect::<Vec<_>>(),
        vec![(processes[0].id, 10), (processes[1].id, 20)]
    );
    assert_eq!(
        events[0].response.action,
        ResourceThresholdsAction::Terminate
    );
    assert!(observe(6, 48).1.is_empty());
}

#[test]
fn exact_name_alerts_track_separate_paths_and_require_complete_group_samples() {
    let mut settings = settings();
    settings.rules[0].selector = ResourceThresholdsSelector::ExactName {
        executable_name: "TEST.EXE".into(),
    };
    let mut second = process();
    second.id += 1;
    second.image_path = Some(r"c:\apps\TEST.EXE".into());
    let mut other = process();
    other.id += 2;
    other.image_path = Some(r"C:\Other\test.exe".into());
    let mut unverified = process();
    unverified.id += 3;
    unverified.image_path = None;
    let mut different_filename = process();
    different_filename.id += 4;
    different_filename.image_path = Some(r"C:\Apps\ test.exe".into());
    let processes = [process(), second, other, unverified, different_filename];
    let mut manager = ResourceThresholdsPolicy::default();
    let start = Instant::now();
    let mut observe = |second, first, other| {
        let now = start + Duration::from_secs(second);
        let mut samples: BTreeMap<_, _> = processes
            .iter()
            .zip([first, first, other, 100, 100])
            .flat_map(|(process, bytes)| sample(process, now, Some(bytes)))
            .collect();
        if second == 6 {
            samples.get_mut(&processes[1].id).unwrap().creation_time += 1;
        }
        manager.evaluate(&settings, &processes, &samples, Some(100), now)
    };

    for second in 0..3 {
        let (snapshot, events) = observe(second, 30, 50);
        assert_eq!(snapshot.monitored_processes, 3);
        assert!(events.is_empty());
    }
    assert!(observe(3, 45, 50).1.is_empty());
    assert!(observe(4, 45, 95).1.is_empty());
    let (snapshot, events) = observe(5, 45, 95);
    assert_eq!(snapshot.alerting_processes, 2);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].name, r"C:\Apps\test.exe");
    assert_eq!(events[0].value, 90.0);
    assert_eq!(events[0].process_count, 2);
    assert_eq!(events[0].process_id, None);
    assert!(events[0].targets.is_empty());

    let (snapshot, events) = observe(6, 45, 95);
    assert_eq!(snapshot.monitored_processes, 1);
    assert_eq!(snapshot.alerting_processes, 1);
    assert_eq!(snapshot.skipped_processes, 2);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].name, r"C:\Other\test.exe");
    assert_eq!(events[0].process_count, 1);
    assert_eq!(events[0].process_id, Some(processes[2].id));
    assert!(events[0].targets.is_empty());
    assert!(observe(7, 45, 95).1.is_empty());
}

#[test]
fn name_rules_can_restart_verified_targets() {
    let mut settings = settings();
    settings.rules[0].selector = ResourceThresholdsSelector::ExactName {
        executable_name: "test.exe".into(),
    };
    settings.rules[0].memory.critical.action = ResourceThresholdsAction::Restart;
    let mut manager = ResourceThresholdsPolicy::default();
    let process = process();
    let start = Instant::now();
    assert!(tick(&mut manager, &settings, &process, start, 0, Some(950)).is_empty());
    assert!(tick(&mut manager, &settings, &process, start, 1, Some(950)).is_empty());
    let events = tick(&mut manager, &settings, &process, start, 2, Some(950));
    assert_eq!(events.len(), 1);
    assert!(events[0].notify && events[0].critical);
    assert_eq!(events[0].response.action, ResourceThresholdsAction::Restart);
    assert_eq!(events[0].targets.len(), 1);
    assert_eq!(events[0].targets[0].id, process.id);

    settings.notify = false;
    for second in 3..=5 {
        assert!(tick(&mut manager, &settings, &process, start, second, Some(950)).is_empty());
    }
}

#[test]
fn name_pattern_actions_track_each_verified_path() {
    let mut settings = settings();
    settings.rules[0].selector = ResourceThresholdsSelector::NamePattern {
        executable_name_pattern: ExecutableNamePattern::try_from("test*.exe".to_owned()).unwrap(),
    };
    settings.rules[0].memory.critical.action = ResourceThresholdsAction::Terminate;
    let processes = [
        (0, "TEST.EXE", r"C:\Apps\test.exe"),
        (1, "test-extra.exe", r"C:\Other\test-extra.exe"),
        (2, "test-stale.exe", r"C:\Other\test-extra.exe"),
    ]
    .map(|(offset, name, path)| {
        let mut process = process();
        process.id += offset;
        process.name = name.into();
        process.image_path = Some(path.into());
        process
    });
    let mut manager = ResourceThresholdsPolicy::default();
    let start = Instant::now();
    let mut observe = |second| {
        let now = start + Duration::from_secs(second);
        let samples = processes
            .iter()
            .flat_map(|process| sample(process, now, Some(95)))
            .collect();
        manager.evaluate(&settings, &processes, &samples, Some(100), now)
    };

    assert!(observe(0).1.is_empty());
    assert!(observe(1).1.is_empty());
    let (snapshot, events) = observe(2);
    assert_eq!(snapshot.monitored_processes, 2);
    assert_eq!(snapshot.alerting_processes, 2);
    assert_eq!(
        events
            .iter()
            .map(|event| event.name.as_str())
            .collect::<Vec<_>>(),
        [r"C:\Apps\test.exe", r"C:\Other\test-extra.exe"]
    );
    assert!(events.iter().all(|event| {
        event.response.action == ResourceThresholdsAction::Terminate
            && event.notify
            && event.process_count == 1
            && event.targets.len() == 1
            && event.targets[0].executable_path == Path::new(&event.name)
            && event.targets[0].creation_time > 0
    }));
}

#[test]
fn cpu_totals_require_complete_member_intervals_and_do_not_inherit_restarted_apps() {
    let mut settings = settings();
    settings.rules[0].memory.enabled = false;
    settings.rules[0].cpu.enabled = true;
    let mut second = process();
    second.id += 1;
    let mut processes = vec![process(), second];
    let mut manager = ResourceThresholdsPolicy::default();
    let start = Instant::now();
    let capacity = CPUS as u64;
    let observe = |manager: &mut ResourceThresholdsPolicy, processes: &[ProcessInfo], second| {
        let now = start + Duration::from_secs(second);
        let samples = processes
            .iter()
            .flat_map(|p| {
                let mut samples = sample(p, now, Some(0));
                samples.get_mut(&p.id).unwrap().cpu.cpu_time_100ns =
                    1 + second * capacity * 40 * 100_000;
                samples
            })
            .collect();
        manager
            .evaluate(&settings, processes, &samples, None, now)
            .1
    };
    for second in 0..3 {
        assert!(observe(&mut manager, &processes, second).is_empty());
    }
    let events = observe(&mut manager, &processes, 3);
    assert_eq!(events.len(), 1);
    assert!((events[0].value - 80.0).abs() < 0.001);
    // Joining processes need their own CPU baseline; app alerts remain one per incident.
    let mut joining = process();
    joining.id += 2;
    processes.push(joining);
    assert!(observe(&mut manager, &processes, 4).is_empty());
    assert!(observe(&mut manager, &processes, 5).is_empty());
    assert!(observe(&mut manager, &processes, 6).is_empty());
    let events = observe(&mut manager, &processes, 7);
    assert_eq!(events.len(), 1);
    assert!(events[0].critical);
    assert_eq!(events[0].value, 100.0);
    for process in &mut processes {
        process.creation_time = Some(50);
    }
    for second in 8..11 {
        assert!(observe(&mut manager, &processes, second).is_empty());
    }
    assert_eq!(observe(&mut manager, &processes, 11).len(), 1);
}

#[test]
fn incomplete_member_memory_samples_break_the_combined_sustained_interval() {
    enum Gap {
        Memory,
        Sample,
        CreationTime,
    }

    for gap in [Gap::Memory, Gap::Sample, Gap::CreationTime] {
        let settings = settings();
        let mut second = process();
        second.id += 1;
        let complete = [process(), second];
        let mut missing_creation = complete.clone();
        missing_creation[1].creation_time = None;
        let mut manager = ResourceThresholdsPolicy::default();
        let start = Instant::now();
        for second in 0..5 {
            let now = start + Duration::from_secs(second);
            let missing_creation_time = second == 1 && matches!(gap, Gap::CreationTime);
            let processes = if missing_creation_time {
                &missing_creation
            } else {
                &complete
            };
            let samples = processes
                .iter()
                .enumerate()
                .flat_map(|(i, process)| {
                    if second != 1 || i == 0 {
                        return sample(process, now, Some(400));
                    }
                    match gap {
                        Gap::Memory => sample(process, now, None),
                        Gap::Sample | Gap::CreationTime => BTreeMap::new(),
                    }
                })
                .collect();
            let (snapshot, events) =
                manager.evaluate(&settings, processes, &samples, Some(1000), now);
            if missing_creation_time {
                assert_eq!(
                    (snapshot.monitored_processes, snapshot.skipped_processes),
                    (0, 2)
                );
            }
            assert_eq!(events.len(), usize::from(second == 4));
        }
    }
}

#[test]
fn unknown_criticality_breaks_the_combined_sustained_interval() {
    let settings = settings();
    let mut processes = [process(), process()];
    processes[1].id += 1;
    let mut manager = ResourceThresholdsPolicy::default();
    let start = Instant::now();
    for second in 0..5 {
        processes[1].is_critical = (second != 1).then_some(false);
        let now = start + Duration::from_secs(second);
        let samples = processes
            .iter()
            .flat_map(|process| sample(process, now, Some(400)))
            .collect();
        let (snapshot, events) = manager.evaluate(&settings, &processes, &samples, Some(1000), now);
        if second == 1 {
            assert_eq!(snapshot.skipped_processes, 2);
        }
        assert_eq!(events.len(), usize::from(second == 4));
    }
}

#[test]
fn missing_samples_preserve_fired_incidents_for_observed_exact_identities() {
    let mut settings = settings();
    settings.rules[0].memory.critical.action = ResourceThresholdsAction::Terminate;
    let mut manager = ResourceThresholdsPolicy::default();
    let mut process = process();
    let start = Instant::now();
    for second in 0..10 {
        if second == 7 {
            process.creation_time = Some(20);
        }
        let now = start + Duration::from_secs(second);
        let samples = if second == 3 {
            BTreeMap::new()
        } else {
            sample(&process, now, Some(950))
        };
        let (_, events) = manager.evaluate(
            &settings,
            std::slice::from_ref(&process),
            &samples,
            Some(1000),
            now,
        );
        assert_eq!(events.len(), usize::from(matches!(second, 2 | 9)));
    }
}

#[test]
fn unreadable_path_interrupts_a_possible_prior_members_combined_interval() {
    let mut settings = settings();
    let rule = &mut settings.rules[0];
    rule.selector = ResourceThresholdsSelector::ExactName {
        executable_name: "test.exe".into(),
    };
    let mut processes = [process(), process()];
    processes[1].id += 1;
    let start = Instant::now();

    for gap in [
        MemberObservationGap::UnknownPath {
            creation_time: 10,
            fallback_path: None,
        },
        MemberObservationGap::UnknownGeneration {
            observed_path: None,
        },
    ] {
        let gaps = BTreeMap::from([(processes[1].id, gap)]);
        let mut manager = ResourceThresholdsPolicy::default();
        for second in 0..7 {
            let now = start + Duration::from_secs(second);
            let mut samples = sample(&processes[0], now, Some(800));
            let (snapshot, events) = if (1..=3).contains(&second) {
                manager.evaluate_catalog(
                    &settings,
                    Candidates {
                        matched: vec![&processes[0]],
                        gaps: gaps.clone(),
                    },
                    Readings {
                        samples: &samples,
                        total_memory: Some(1000),
                        now,
                        own_pid: 0,
                    },
                    &executables(),
                    cpu_usage,
                )
            } else {
                samples.extend(sample(&processes[1], now, Some(0)));
                manager.evaluate(&settings, &processes, &samples, Some(1000), now)
            };
            if (1..=3).contains(&second) {
                assert_eq!(snapshot.monitored_processes, 0);
                assert_eq!(snapshot.skipped_processes, 2);
            }
            assert_eq!(events.len(), usize::from(second == 6));
        }
    }
}

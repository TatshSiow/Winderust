use super::*;

#[test]
fn wake_sampling_reads_only_enabled_targets_and_keeps_the_first_failure() {
    use std::sync::atomic::{AtomicU8, Ordering};

    static READS: AtomicU8 = AtomicU8::new(0);
    let settings = AppSuspensionSettings {
        network_wake_enabled: true,
        audio_wake_enabled: true,
        ..Default::default()
    };
    let process = |name: &str, path: &str, network: bool, audio| TargetProcess {
        process_name: name.into(),
        executable_path: path.into(),
        creation_time: 1,
        is_service_account: Some(false),
        wake: WakePolicy {
            network_thresholds: network.then_some(NetworkActivityThresholds {
                bytes_in: 0,
                bytes_out: 0,
            }),
            audio_enabled: audio,
        },
    };
    let now = Instant::now();
    let baseline = BTreeMap::from([(r"C:\Apps\net.exe".to_owned(), BTreeMap::new())]);
    let mut manager = AppSuspensionManager {
        network_snapshot: baseline.clone(),
        ..Default::default()
    };
    let manual_path = r"C:\Apps\manual.exe";
    let mut log = ActionLog::default();
    let sample = manager.sample_wake_activity_with(
        &settings,
        &BTreeMap::from([
            (1, process("net.exe", r"C:\Apps\net.exe", true, false)),
            (2, process("audio.exe", r"C:\Apps\audio.exe", false, true)),
            (3, process("mixed.exe", r"C:\Apps\mixed.exe", true, true)),
            (4, process("manual.exe", manual_path, false, false)),
        ]),
        &[manual_path.to_owned()],
        now,
        &mut log,
        WakeReaders {
            network: |targets| {
                assert_eq!(READS.fetch_add(1, Ordering::Relaxed), 0);
                assert_eq!(network_target_ids(targets), BTreeSet::from([1, 3]));
                Err("Network read failed".into())
            },
            audio: |targets| {
                assert_eq!(READS.fetch_add(1, Ordering::Relaxed), 1);
                assert_eq!(
                    WakeTargetPaths::for_targets(targets).audio_paths,
                    BTreeSet::from([
                        r"C:\Apps\audio.exe".to_owned(),
                        r"C:\Apps\mixed.exe".to_owned()
                    ])
                );
                Err("Audio read failed".into())
            },
        },
    );
    assert!(sample.network_snapshot.is_none());
    assert_eq!(manager.network_snapshot, baseline);
    assert_eq!(sample.failed_actions, 2);
    assert_eq!(sample.last_error.as_deref(), Some("Network read failed"));
    let mut entries = log.entries();
    entries.sort_by_key(|entry| entry.sequence);
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.reason.as_str())
            .collect::<Vec<_>>(),
        ["Network read failed", "Audio read failed"],
    );
    assert!(manager
        .action_failure_suppression
        .has_key_failure(NETWORK_DETECTION_FAILURE_KEY));
    assert!(manager
        .action_failure_suppression
        .has_key_failure(AUDIO_DETECTION_FAILURE_KEY));

    let empty_sample = manager.sample_wake_activity_with(
        &settings,
        &BTreeMap::new(),
        &[],
        now,
        &mut log,
        WakeReaders {
            network: |_| panic!("no target requires network sampling"),
            audio: |_| panic!("no target requires audio sampling"),
        },
    );
    assert!(empty_sample.network_snapshot.unwrap().is_empty());
    assert_eq!(empty_sample.failed_actions, 0);
    assert!(!manager
        .action_failure_suppression
        .has_key_failure(AUDIO_DETECTION_FAILURE_KEY));
}

#[test]
fn failed_read_retains_payload_history_for_recovery_but_skipping_restarts_it() {
    use crate::runtime::observations::tcp_activity::NetworkActivityCounters;

    const PATH: &str = r"C:\Apps\net.exe";
    fn snapshot(bytes_in: u64) -> NetworkConnectionSnapshot {
        let counters = NetworkActivityCounters {
            bytes_in,
            bytes_out: 0,
        };
        BTreeMap::from([(
            PATH.to_owned(),
            BTreeMap::from([("tcp4:1:2:3:4".into(), Some(counters))]),
        )])
    }

    let settings = AppSuspensionSettings {
        network_wake_enabled: true,
        network_wake_duration_seconds: 10,
        ..Default::default()
    };
    let targets = BTreeMap::from([(
        1,
        TargetProcess {
            process_name: "net.exe".into(),
            executable_path: PATH.into(),
            creation_time: 1,
            is_service_account: Some(false),
            wake: WakePolicy {
                network_thresholds: Some(NetworkActivityThresholds {
                    bytes_in: 5,
                    bytes_out: 0,
                }),
                audio_enabled: false,
            },
        },
    )]);
    let mut manager = AppSuspensionManager {
        network_snapshot: snapshot(10),
        ..Default::default()
    };
    let now = Instant::now();
    let mut log = ActionLog::default();
    let mut sample =
        |manager: &mut AppSuspensionManager, targets: &BTreeMap<_, _>, secs, network| {
            manager.sample_wake_activity_with(
                &settings,
                targets,
                &[],
                now + Duration::from_secs(secs),
                &mut log,
                WakeReaders {
                    network,
                    audio: |_| panic!("audio is disabled"),
                },
            )
        };

    let failed = sample(&mut manager, &targets, 1, |_| Err("no TCP table".into()));
    assert!(failed.network_snapshot.is_none());
    assert_eq!(failed.failed_actions, 1);
    assert_eq!(manager.network_snapshot, snapshot(10));
    assert!(manager.network_wake_windows.is_empty());

    let recovered = sample(&mut manager, &targets, 2, |_| Ok(snapshot(15)));
    assert_eq!(recovered.failed_actions, 0);
    assert!(!manager
        .action_failure_suppression
        .has_key_failure(NETWORK_DETECTION_FAILURE_KEY));
    assert!(manager.network_wake_windows.contains_key(PATH));
    manager.network_snapshot = recovered.network_snapshot.unwrap();

    let skipped = sample(&mut manager, &BTreeMap::new(), 3, |_| panic!("no targets"));
    manager.network_snapshot = skipped.network_snapshot.unwrap();
    assert!(manager.network_snapshot.is_empty());
    assert!(manager.network_wake_windows.is_empty());

    let restarted = sample(&mut manager, &targets, 4, |_| Ok(snapshot(20)));
    assert_eq!(restarted.network_snapshot, Some(snapshot(20)));
    assert!(manager.network_wake_windows.is_empty());
}

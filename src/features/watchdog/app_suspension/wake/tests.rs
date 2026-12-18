use super::*;

fn network_snapshot(
    process_name: &str,
    connections: &[(&str, Option<NetworkActivityCounters>)],
) -> NetworkConnectionSnapshot {
    BTreeMap::from([(
        process_name.to_owned(),
        connections
            .iter()
            .map(|(connection, activity)| ((*connection).to_owned(), *activity))
            .collect(),
    )])
}

fn network_thresholds(
    process_name: &str,
    bytes_in: u64,
    bytes_out: u64,
) -> NetworkActivityThresholdsByProcess {
    BTreeMap::from([(
        process_name.to_owned(),
        NetworkActivityThresholds {
            bytes_in,
            bytes_out,
        },
    )])
}

#[test]
fn network_wake_duration_requires_toggle_and_positive_duration() {
    let mut settings = AppSuspensionSettings::default();

    assert_eq!(network_wake_duration(&settings), None);

    settings.network_wake_enabled = true;
    settings.network_wake_duration_seconds = 30;
    assert_eq!(
        network_wake_duration(&settings),
        Some(Duration::from_secs(30))
    );

    settings.network_wake_duration_seconds = u64::MAX;
    assert_eq!(
        network_wake_duration(&settings),
        Some(Duration::from_secs(
            AppSuspensionSettings::MAX_WAKE_DURATION_SECONDS
        ))
    );

    settings.network_wake_duration_seconds = 0;
    assert_eq!(network_wake_duration(&settings), None);
}

#[test]
fn audio_wake_duration_requires_toggle_and_positive_duration() {
    let mut settings = AppSuspensionSettings::default();

    assert_eq!(audio_wake_duration(&settings), None);

    settings.audio_wake_enabled = true;
    settings.audio_wake_duration_seconds = 10;
    assert_eq!(
        audio_wake_duration(&settings),
        Some(Duration::from_secs(10))
    );

    settings.audio_wake_duration_seconds = 0;
    assert_eq!(audio_wake_duration(&settings), None);
}

#[test]
fn network_process_names_with_activity_ignores_steady_sockets() {
    let counters = NetworkActivityCounters {
        bytes_in: 120,
        bytes_out: 20,
    };
    let previous = network_snapshot("chrome.exe", &[("tcp4:1:2:3:4", Some(counters))]);
    let current = previous.clone();
    let thresholds = network_thresholds("chrome.exe", 1, 0);

    let names = network_process_names_with_activity(&previous, &current, &thresholds);

    assert!(names.is_empty());
}

#[test]
fn network_process_names_with_activity_ignores_socket_presence_without_payload() {
    let previous = network_snapshot("chrome.exe", &[("tcp4:1:2:3:4", None)]);
    let current = network_snapshot(
        "chrome.exe",
        &[("tcp4:1:2:3:4", None), ("tcp4:1:6:7:8", None)],
    );
    let thresholds = network_thresholds("chrome.exe", 1, 0);

    let names = network_process_names_with_activity(&previous, &current, &thresholds);

    assert!(names.is_empty());
}

#[test]
fn network_process_names_with_activity_uses_first_seen_process_as_baseline() {
    let previous = BTreeMap::new();
    let counters = NetworkActivityCounters {
        bytes_in: 120,
        bytes_out: 20,
    };
    let current = network_snapshot("chrome.exe", &[("tcp4:1:2:3:4", Some(counters))]);
    let thresholds = network_thresholds("chrome.exe", 1, 0);

    let names = network_process_names_with_activity(&previous, &current, &thresholds);

    assert!(names.is_empty());
}

#[test]
fn network_process_names_with_activity_ignores_first_socket_after_baseline() {
    let previous = network_snapshot("chrome.exe", &[]);
    let counters = NetworkActivityCounters {
        bytes_in: 120,
        bytes_out: 20,
    };
    let current = network_snapshot("chrome.exe", &[("tcp4:1:2:3:4", Some(counters))]);
    let thresholds = network_thresholds("chrome.exe", 1, 0);

    let names = network_process_names_with_activity(&previous, &current, &thresholds);

    assert!(names.is_empty());
}

#[test]
fn network_process_names_with_activity_applies_tcp_thresholds_by_direction() {
    let snapshot = |bytes_in, bytes_out| {
        network_snapshot(
            "chrome.exe",
            &[(
                "tcp4:1:2:3:4",
                Some(NetworkActivityCounters {
                    bytes_in,
                    bytes_out,
                }),
            )],
        )
    };
    let active = BTreeSet::from(["chrome.exe".to_owned()]);
    let idle = BTreeSet::new();
    for (case, (bytes_in, bytes_out), (download, upload), expected) in [
        ("download at threshold", (11, 5), (1, 0), &active),
        ("download below threshold", (14, 5), (5, 0), &idle),
        ("upload ignored", (10, 6), (1, 0), &idle),
        ("upload at threshold", (10, 9), (0, 4), &active),
        ("any activity", (10, 6), (0, 0), &active),
    ] {
        let previous = snapshot(10, 5);
        let current = snapshot(bytes_in, bytes_out);
        let thresholds = network_thresholds("chrome.exe", download, upload);
        let names = network_process_names_with_activity(&previous, &current, &thresholds);
        assert_eq!(&names, expected, "{case}");
    }
}

#[test]
fn network_events_only_wake_targets_with_configured_thresholds() {
    let snapshot = |bytes_in| {
        ["chat.exe", "mail.exe", "browser.exe"]
            .into_iter()
            .flat_map(|name| {
                network_snapshot(
                    name,
                    &[(
                        "tcp4:1:2:3:4",
                        Some(NetworkActivityCounters {
                            bytes_in,
                            bytes_out: 0,
                        }),
                    )],
                )
            })
            .collect()
    };
    let mut thresholds = network_thresholds("chat.exe", 0, 0);
    thresholds.extend(network_thresholds("mail.exe", 0, 0));
    assert_eq!(
        network_process_names_with_activity(&snapshot(0), &snapshot(10), &thresholds),
        BTreeSet::from(["chat.exe".to_owned(), "mail.exe".to_owned()])
    );
}

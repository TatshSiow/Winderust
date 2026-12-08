use super::*;
use crate::config::InstanceLimitsRule;

#[test]
fn duplicate_and_out_of_order_samples_break_qualification() {
    let mut manager = manager();
    let now = Instant::now();
    manager.observe(&[CountObservation::Complete(2)], now);
    manager.observe(&[CountObservation::Complete(2)], now);
    assert!(manager
        .observe(
            &[CountObservation::Complete(2)],
            now + Duration::from_secs(1)
        )
        .is_empty());
    manager.observe(&[CountObservation::Complete(2)], now);
    assert!(manager
        .observe(
            &[CountObservation::Complete(2)],
            now + Duration::from_secs(2)
        )
        .is_empty());
    assert_eq!(
        manager.observe(
            &[CountObservation::Complete(2)],
            now + Duration::from_secs(3)
        ),
        vec![
            InstanceLimitsEvent::Excess(0),
            InstanceLimitsEvent::Notify(0)
        ]
    );
}

fn manager() -> InstanceLimitsManager {
    let mut manager = InstanceLimitsManager::default();
    manager.sync(
        &InstanceLimitsSettings {
            enabled: true,
            notify: true,
            rules: vec![InstanceLimitsRule::new(r"C:\Apps\app.exe".into())],
        },
        true,
    );
    manager
}

#[test]
fn stale_sample_gaps_restart_excess_and_recovery_qualification() {
    let mut manager = manager();
    let now = Instant::now();
    let counts = |manager: &mut InstanceLimitsManager, count, seconds| {
        manager.observe(
            &[CountObservation::Complete(count)],
            now + Duration::from_secs(seconds),
        )
    };
    assert!(counts(&mut manager, 2, 0).is_empty());
    assert!(counts(&mut manager, 2, 4).is_empty());
    assert_eq!(
        counts(&mut manager, 2, 7),
        vec![
            InstanceLimitsEvent::Excess(0),
            InstanceLimitsEvent::Notify(0)
        ]
    );
    assert!(counts(&mut manager, 1, 8).is_empty());
    assert!(counts(&mut manager, 1, 12).is_empty());
    assert!(manager.rules[0][0].1.incident);
    assert!(manager.rules[0][0].1.notification_attempted);
    assert_eq!(
        counts(&mut manager, 1, 15),
        vec![InstanceLimitsEvent::Recovered(0)]
    );
}

#[test]
fn reset_intents_clear_only_affected_rules_even_when_settings_revert() {
    let mut manager = manager();
    let mut settings = manager.settings.clone();
    settings
        .rules
        .push(InstanceLimitsRule::new(r"C:\Apps\other.exe".into()));
    manager.sync(&settings, true);
    let now = Instant::now();
    manager.observe(
        &[CountObservation::Complete(2), CountObservation::Complete(2)],
        now,
    );
    manager.observe(
        &[CountObservation::Complete(2), CountObservation::Complete(2)],
        now + Duration::from_secs(1),
    );
    manager.reset_paths(&[settings.rules[0].selector.value().to_owned()]);
    manager.sync(&settings, true);
    assert!(manager.rules[0].is_empty());
    assert!(manager.rules[1][0].1.incident);
}

#[test]
fn lower_bound_excess_notifies_once_and_only_complete_samples_recover() {
    let mut manager = manager();
    let now = Instant::now();
    let excess = CountObservation::Incomplete {
        known_lower_bound: 2,
        reason: "A matching process is inaccessible.".into(),
    };
    assert!(manager
        .observe(std::slice::from_ref(&excess), now)
        .iter()
        .all(|event| matches!(event, InstanceLimitsEvent::Error(..))));
    assert!(manager
        .observe(
            std::slice::from_ref(&excess),
            now + Duration::from_millis(999)
        )
        .is_empty());
    assert_eq!(
        manager.observe(std::slice::from_ref(&excess), now + Duration::from_secs(1)),
        vec![
            InstanceLimitsEvent::Excess(0),
            InstanceLimitsEvent::Notify(0)
        ]
    );
    assert!(manager
        .observe(&[excess], now + Duration::from_secs(2))
        .is_empty());
    manager.observe(
        &[CountObservation::Complete(1)],
        now + Duration::from_secs(3),
    );
    manager.observe(
        &[CountObservation::Incomplete {
            known_lower_bound: 0,
            reason: "Unknown target.".into(),
        }],
        now + Duration::from_secs(4),
    );
    manager.observe(
        &[CountObservation::Complete(0)],
        now + Duration::from_secs(5),
    );
    assert!(manager.rules[0][0].1.incident);
    assert_eq!(
        manager.observe(
            &[CountObservation::Complete(0)],
            now + Duration::from_secs(6)
        ),
        vec![InstanceLimitsEvent::Recovered(0)]
    );
    assert!(!manager.rules[0][0].1.notification_attempted);
}

#[test]
fn gaps_break_continuity_preserve_incidents_and_notification_toggles_do_not_rearm() {
    let mut manager = manager();
    let now = Instant::now();
    manager.observe(&[CountObservation::Complete(2)], now);
    manager.invalidate();
    assert!(manager
        .observe(
            &[CountObservation::Complete(2)],
            now + Duration::from_secs(2)
        )
        .is_empty());
    manager.observe(
        &[CountObservation::Complete(2)],
        now + Duration::from_secs(3),
    );
    manager.invalidate();
    assert!(manager.rules[0][0].1.incident);
    let mut settings = manager.settings.clone();
    settings.notify = false;
    manager.sync(&settings, true);
    settings.notify = true;
    manager.sync(&settings, true);
    manager.observe(
        &[CountObservation::Complete(2)],
        now + Duration::from_secs(5),
    );
    assert!(manager
        .observe(
            &[CountObservation::Complete(3)],
            now + Duration::from_secs(6)
        )
        .is_empty());
    assert!(manager.rules[0][0].1.notification_attempted);
}

#[test]
fn edits_reset_only_changed_rules_and_master_disable_clears_state() {
    let mut manager = manager();
    let now = Instant::now();
    manager.observe(&[CountObservation::Complete(2)], now);
    manager.observe(
        &[CountObservation::Complete(2)],
        now + Duration::from_secs(1),
    );
    let mut settings = manager.settings.clone();
    settings
        .rules
        .push(InstanceLimitsRule::new(r"C:\Apps\other.exe".into()));
    settings.rules.swap(0, 1);
    manager.sync(&settings, true);
    assert!(manager.rules[1][0].1.incident);
    settings.rules[1].max_instances = 2;
    manager.sync(&settings, true);
    assert!(manager.rules[1].is_empty());
    manager.sync(&settings, false);
    assert!(!manager.enabled);
    assert!(manager.rules.iter().all(Vec::is_empty));
}

#[test]
fn notification_opt_in_during_an_unattempted_incident_needs_fresh_proof() {
    let mut manager = manager();
    let mut settings = manager.settings.clone();
    settings.notify = false;
    manager.sync(&settings, true);
    let now = Instant::now();
    manager.observe(&[CountObservation::Complete(2)], now);
    assert_eq!(
        manager.observe(
            &[CountObservation::Complete(2)],
            now + Duration::from_secs(1)
        ),
        vec![InstanceLimitsEvent::Excess(0)]
    );
    settings.notify = true;
    manager.sync(&settings, true);
    assert!(manager
        .observe(
            &[CountObservation::Complete(2)],
            now + Duration::from_secs(10)
        )
        .is_empty());
    assert_eq!(
        manager.observe(
            &[CountObservation::Complete(2)],
            now + Duration::from_secs(11)
        ),
        vec![InstanceLimitsEvent::Notify(0)]
    );
}

#[test]
fn windows_notifications_mute_preserves_incidents_and_attempts() {
    let mut manager = manager();
    let start = Instant::now();
    let counts = [PathCounts {
        present: vec![(r"C:\Apps\app.exe".into(), CountObservation::Complete(2))],
        absent: CountObservation::Complete(0),
    }];
    let tick = |manager: &mut InstanceLimitsManager, seconds, notify| {
        manager
            .observe_groups(&counts, start + Duration::from_secs(seconds), notify)
            .into_iter()
            .map(|entry| entry.event)
            .collect::<Vec<_>>()
    };

    assert!(tick(&mut manager, 0, true).is_empty());
    assert_eq!(
        tick(&mut manager, 1, false),
        [InstanceLimitsEvent::Excess(0)]
    );
    assert!(manager.rules[0][0].1.incident);
    assert!(!manager.rules[0][0].1.notification_attempted);

    manager.requalify_notifications();
    assert!(tick(&mut manager, 2, true).is_empty());
    assert_eq!(
        tick(&mut manager, 3, true),
        [InstanceLimitsEvent::Notify(0)]
    );
    assert!(tick(&mut manager, 4, false).is_empty());
    manager.requalify_notifications();
    assert!(tick(&mut manager, 5, true).is_empty());
    assert!(tick(&mut manager, 6, true).is_empty());
    assert!(manager.rules[0][0].1.notification_attempted);
}

#[test]
fn rule_notify_changes_preserve_incidents_and_do_not_repeat_attempts() {
    let mut manager = manager();
    let mut settings = manager.settings.clone();
    settings.rules[0].notify = false;
    manager.sync(&settings, true);

    let start = Instant::now();
    let count = [CountObservation::Complete(2)];
    let observe = |manager: &mut InstanceLimitsManager, seconds| {
        manager.observe(&count, start + Duration::from_secs(seconds))
    };
    assert!(observe(&mut manager, 0).is_empty());
    assert_eq!(observe(&mut manager, 1), [InstanceLimitsEvent::Excess(0)]);

    settings.rules[0].notify = true;
    manager.sync(&settings, true);
    assert_eq!(
        manager.rules[0][0].1.sampled_at,
        Some(start + Duration::from_secs(1))
    );
    assert!(manager.rules[0][0].1.incident);
    assert!(observe(&mut manager, 2).is_empty());
    assert_eq!(observe(&mut manager, 3), [InstanceLimitsEvent::Notify(0)]);

    for notify in [false, true] {
        settings.rules[0].notify = notify;
        manager.sync(&settings, true);
    }
    assert!(observe(&mut manager, 4).is_empty());
    assert!(observe(&mut manager, 5).is_empty());
    assert!(manager.rules[0][0].1.notification_attempted);
}

#[test]
fn pattern_matches_track_excess_and_recovery_by_installation_path() {
    let mut manager = manager();
    let mut settings = manager.settings.clone();
    settings.rules[0].selector = crate::config::ExecutableSelector::from_name("app*.exe").unwrap();
    manager.sync(&settings, true);
    let start = Instant::now();
    let first = r"C:\Apps\app.exe";
    let second = r"C:\Other\app.exe";
    let tick = |manager: &mut InstanceLimitsManager, second_offset, first_count, second_count| {
        manager.observe_groups(
            &[PathCounts {
                present: vec![
                    (first.to_owned(), CountObservation::Complete(first_count)),
                    (second.to_owned(), CountObservation::Complete(second_count)),
                ],
                absent: CountObservation::Complete(0),
            }],
            start + Duration::from_secs(second_offset),
            true,
        )
    };

    assert!(tick(&mut manager, 0, 2, 1).is_empty());
    assert!(tick(&mut manager, 1, 1, 2).is_empty());
    let events = tick(&mut manager, 2, 2, 2);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].event, InstanceLimitsEvent::Excess(0));
    assert_eq!(events[1].event, InstanceLimitsEvent::Notify(0));
    assert!(events
        .iter()
        .all(|event| event.path == second && event.count == 2));
    let events = tick(&mut manager, 3, 2, 1);
    assert_eq!(events.len(), 2);
    assert!(events
        .iter()
        .all(|event| event.path == first && event.count == 2));
    let events = tick(&mut manager, 4, 2, 1);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event, InstanceLimitsEvent::Recovered(0));
    assert_eq!(events[0].path, second);
}

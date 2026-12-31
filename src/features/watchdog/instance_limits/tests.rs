use super::*;
use crate::config::{InstanceLimitsRule, TestIdentity};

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

fn manager() -> InstanceLimitsPolicy {
    let mut manager = InstanceLimitsPolicy::default();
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
fn preview_grace_edits_follow_accepted_rows_without_restarting_incidents() {
    use InstanceLimitsEvent::{Excess, Notify, Recovered};

    let mut policy = manager();
    let mut settings = Settings {
        instance_limits: policy.settings.clone(),
        ..Settings::default()
    };
    let start = Instant::now();
    let mut transitions = Vec::new();
    for (second, count, grace, incident) in [
        (0, 2, 30, Incident::Qualifying),
        (1, 2, 40, Incident::Excess),
        (2, 2, 50, Incident::Excess),
        (3, 1, 60, Incident::Recovering),
        (4, 1, 70, Incident::Recovered),
    ] {
        let mut updated = settings.clone();
        updated.instance_limits.rules[0].preview_grace_seconds = grace;
        let mut resets = PendingResets::default();
        resets.record(&settings, &updated, &TestIdentity);
        assert!(!resets.invalidates_sample());
        policy.apply_settings(&updated, &resets);
        settings = updated;

        let counts = [project_counts(
            &settings.instance_limits.rules[0].selector,
            CountObservation::Complete(count),
            std::iter::empty(),
            &TestIdentity,
        )];
        let mut status = InstanceLimitsStatus::default();
        let resolved = policy.resolve_counts(&counts, &TestIdentity);
        let events = policy.commit_counts(
            resolved,
            start + Duration::from_secs(second),
            true,
            Some(&mut status),
        );
        let row = &status.rows[0];
        assert_eq!(row.preview_grace_seconds, grace);
        assert_eq!(row.incident, incident);
        if second > 1 {
            assert_eq!(row.notification, Notification::Accepted);
        }
        for event in events {
            if event.event == Notify(0) {
                policy.record_delivery(0, &event.path, true);
            }
            transitions.push((second, event.event));
        }
    }
    assert_eq!(
        transitions,
        [(1, Excess(0)), (1, Notify(0)), (4, Recovered(0))]
    );
}

#[test]
fn instance_limits_status_keeps_installations_and_qualification_independent() {
    let mut policy = InstanceLimitsPolicy::default();
    policy.sync(
        &InstanceLimitsSettings {
            enabled: true,
            notify: true,
            rules: vec![InstanceLimitsRule::with_selector(
                ExecutableSelector::from_name("app.exe").unwrap(),
            )],
        },
        true,
    );
    let start = Instant::now();
    let a = r"C:\Alpha\app.exe";
    let b = r"C:\Beta\app.exe";
    let mut observe = |second, first, second_present| {
        let mut present = Vec::new();
        if let Some(count) = first {
            present.push((a.into(), CountObservation::Complete(count)));
        }
        if second_present {
            present.push((b.into(), CountObservation::Complete(1)));
        }
        let groups = [PathCounts {
            present,
            absent: CountObservation::Complete(0),
        }];
        let resolved = policy.resolve_counts(&groups, &TestIdentity);
        let mut status = InstanceLimitsStatus::default();
        policy.commit_counts(
            resolved,
            start + Duration::from_secs(second),
            false,
            Some(&mut status),
        );
        status.rows
    };
    let rows = observe(0, Some(2), true);
    assert_eq!(rows[0].incident, Incident::Qualifying);
    assert_eq!(rows[1].incident, Incident::Within);
    assert_eq!(rows[1].count, SampleCount::Exact(1));
    assert_eq!(rows[1].path.as_deref(), Some(b));
    assert_eq!(observe(1, Some(2), true)[0].incident, Incident::Excess);
    let rows = observe(2, None, true);
    assert_eq!(rows[0].path.as_deref(), Some(a));
    assert_eq!(rows[0].incident, Incident::Recovering);
    assert_eq!(rows[0].count, SampleCount::Exact(0));
    assert_eq!(observe(3, None, true)[0].incident, Incident::Recovered);
    let rows = observe(4, None, true);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path.as_deref(), Some(b));
    assert_eq!(rows[0].notification, Notification::Off);
    assert_eq!(observe(5, Some(1), true).len(), 2);
    let rows = observe(6, None, true);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path.as_deref(), Some(b));
    let rows = observe(7, None, false);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, None);
    assert_eq!(rows[0].count, SampleCount::Exact(0));
}

#[test]
fn stale_sample_gaps_restart_excess_and_recovery_qualification() {
    let mut manager = manager();
    let now = Instant::now();
    let counts = |manager: &mut InstanceLimitsPolicy, count, seconds| {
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
    let tick = |manager: &mut InstanceLimitsPolicy, seconds, notify| {
        manager
            .observe_groups(
                &counts,
                start + Duration::from_secs(seconds),
                notify,
                &TestIdentity,
            )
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
    let observe = |manager: &mut InstanceLimitsPolicy, seconds| {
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
    let tick = |manager: &mut InstanceLimitsPolicy, second_offset, first_count, second_count| {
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
            &TestIdentity,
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

#[test]
fn incomplete_counts_preserve_each_installations_lower_bound_and_unknown_absences() {
    let selector = ExecutableSelector::from_name("app*.exe").unwrap();
    let incomplete = |known_lower_bound| CountObservation::Incomplete {
        known_lower_bound,
        reason: "protected candidate".into(),
    };
    let first = r"C:\Apps\app.exe";
    let second = r"D:\Apps\app.exe";
    let counts = project_counts(
        &selector,
        incomplete(3),
        [first.into(), second.into(), "c:/apps/APP.exe".into()].into_iter(),
        &TestIdentity,
    );
    assert_eq!(
        counts.present,
        [
            (first.to_owned(), incomplete(2)),
            (second.to_owned(), incomplete(1))
        ]
    );
    assert_eq!(counts.absent, incomplete(0));
    for unknown in [
        CountObservation::Conflict,
        CountObservation::Unavailable {
            reason: "catalog".into(),
        },
    ] {
        let missing = project_counts(
            &selector,
            unknown.clone(),
            std::iter::empty(),
            &TestIdentity,
        );
        assert!(missing.present.is_empty());
        assert_eq!(missing.absent, unknown);
    }
}

#[test]
fn verified_exact_counts_keep_selected_spelling_and_skip_member_path_grouping() {
    let selected = r"C:\Apps\app.exe";
    let total = CountObservation::Incomplete {
        known_lower_bound: 2,
        reason: "liveness unavailable".into(),
    };
    let counts = project_counts(
        &selected.into(),
        total.clone(),
        std::iter::from_fn(|| panic!("exact-path total already verified")),
        &TestIdentity,
    );
    assert_eq!(counts.present, [(selected.to_owned(), total)]);
    assert_eq!(counts.absent, CountObservation::Complete(0));
}

#[test]
fn disabled_rules_preserve_event_indices_and_short_batches_interrupt_qualification() {
    let mut policy = manager();
    let mut settings = policy.settings.clone();
    let mut disabled = InstanceLimitsRule::new(r"C:\Apps\other.exe".into());
    disabled.enabled = false;
    settings.rules.insert(0, disabled);
    policy.sync(&settings, true);
    let selectors = enabled_selectors(&settings);
    assert_eq!(selectors, [&settings.rules[1].selector]);
    let start = Instant::now();
    let mut tick = |seconds, complete| {
        let batch = if complete {
            vec![project_counts(
                selectors[0],
                CountObservation::Complete(2),
                std::iter::empty(),
                &TestIdentity,
            )]
        } else {
            Vec::new()
        };
        let ordered = ordered_counts(&settings, selectors.len(), batch);
        policy
            .observe_groups(
                &ordered,
                start + Duration::from_secs(seconds),
                true,
                &TestIdentity,
            )
            .into_iter()
            .map(|event| event.event)
            .collect::<Vec<_>>()
    };
    assert!(tick(0, true).is_empty());
    assert!(matches!(
        tick(1, false).as_slice(),
        [InstanceLimitsEvent::Error(1, _)]
    ));
    assert!(tick(2, true).is_empty());
    assert_eq!(
        tick(3, true),
        [
            InstanceLimitsEvent::Excess(1),
            InstanceLimitsEvent::Notify(1)
        ]
    );
}

#[test]
fn observed_case_aliases_need_positive_identity_for_grouping_and_incident_continuity() {
    let mut policy = manager();
    let mut settings = policy.settings.clone();
    settings.rules[0].selector = ExecutableSelector::from_name("app.exe").unwrap();
    policy.sync(&settings, true);
    let first = r"C:\Apps\app.exe";
    let other = r"C:\Apps\APP.EXE";
    let counts = [project_counts(
        &settings.rules[0].selector,
        CountObservation::Complete(3),
        [first.to_owned(), other.to_owned(), first.to_owned()].into_iter(),
        &AliasEvidence(None),
    )];
    assert_eq!(
        counts[0].present,
        [
            (first.to_owned(), CountObservation::UnresolvedAliases(2)),
            (other.to_owned(), CountObservation::UnresolvedAliases(1)),
        ]
    );
    let start = Instant::now();
    assert!(policy
        .observe_groups(&counts, start, true, &AliasEvidence(None))
        .is_empty());
    let events = policy.observe_groups(
        &counts,
        start + Duration::from_secs(1),
        true,
        &AliasEvidence(None),
    );
    assert_eq!(events.len(), 2);
    assert!(events
        .iter()
        .all(|entry| entry.path == first && entry.count == 2));
    assert_eq!(events[0].event, InstanceLimitsEvent::Excess(0));
    assert_eq!(events[1].event, InstanceLimitsEvent::Notify(0));
}

/// The source differs only in case. A fresh comparison can be unavailable
/// without either member exiting or changing installation.
struct AliasEvidence(Option<bool>);

impl ExecutableIdentity for AliasEvidence {
    fn try_same_name(&self, _: &str, _: &str) -> Option<bool> {
        panic!("selector matching is complete")
    }

    fn try_same_path(&self, left: &Path, right: &Path) -> Option<bool> {
        if left != right && TestIdentity.same_path(left, right) {
            self.0
        } else {
            TestIdentity.try_same_path(left, right)
        }
    }
}

fn name_policy() -> InstanceLimitsPolicy {
    let mut policy = manager();
    let mut settings = policy.settings.clone();
    settings.rules[0].selector = ExecutableSelector::from_name("app.exe").unwrap();
    policy.sync(&settings, true);
    policy
}

fn observe_aliases(
    policy: &mut InstanceLimitsPolicy,
    now: Instant,
    paths: &[&str],
    projection: Option<bool>,
    continuity: Option<bool>,
) -> Vec<PathEvent> {
    let sample = project_counts(
        &policy.settings.rules[0].selector,
        CountObservation::Complete(paths.len() as u32),
        paths.iter().map(|path| (*path).to_owned()),
        &AliasEvidence(projection),
    );
    policy.observe_groups(&[sample], now, true, &AliasEvidence(continuity))
}

fn alias_events(stages: &[(&[&str], Option<bool>)]) -> Vec<(u64, String, InstanceLimitsEvent)> {
    let mut policy = name_policy();
    let start = Instant::now();
    let mut events = Vec::new();
    for (stage, &(paths, resolved)) in stages.iter().enumerate() {
        for second in [2 * stage as u64, 2 * stage as u64 + 1] {
            let now = start + Duration::from_secs(second);
            events.extend(
                observe_aliases(&mut policy, now, paths, resolved, resolved)
                    .into_iter()
                    .map(|entry| (second, entry.path, entry.event)),
            );
        }
    }
    events
}

#[test]
fn reordered_verified_groups_do_not_repeat_failed_alias_comparisons() {
    let mut policy = name_policy();
    let start = Instant::now();
    let a = r"C:\Apps\app.exe";
    let b = r"C:\Apps\APP.EXE";
    let mut tick = |second, paths: &[&str]| {
        observe_aliases(
            &mut policy,
            start + Duration::from_secs(second),
            paths,
            Some(false),
            None,
        )
    };
    assert!(tick(0, &[a, a, b]).is_empty());
    assert_eq!(tick(1, &[a, a, b]).len(), 2);
    assert!(tick(2, &[b, b, a, a]).is_empty());
    let events = tick(3, &[a, a, b, b]);
    assert_eq!(events.len(), 2);
    assert!(events
        .iter()
        .all(|entry| entry.path == b && entry.count == 2));
    assert_eq!(events[0].event, InstanceLimitsEvent::Excess(0));
    assert_eq!(events[1].event, InstanceLimitsEvent::Notify(0));
}

#[test]
fn stale_alias_evidence_cannot_discard_a_notification_attempt() {
    let mut policy = name_policy();
    let start = Instant::now();
    let a = r"C:\Apps\app.exe";
    let b = r"C:\Apps\APP.EXE";
    let mut tick = |second, same| {
        observe_aliases(
            &mut policy,
            start + Duration::from_secs(second),
            &[a, a, b, b],
            Some(same),
            Some(same),
        )
    };
    assert!(tick(0, false).is_empty());
    assert_eq!(tick(1, false).len(), 4);
    let stale = tick(1, true);
    assert_eq!(stale.len(), 2);
    assert!(stale
        .iter()
        .all(|entry| matches!(entry.event, InstanceLimitsEvent::Error(..))));
    assert!(tick(2, false).is_empty());
    assert!(tick(3, false).is_empty());
}

#[test]
fn ambiguous_aliases_cannot_recover_or_rearm_an_active_incident() {
    use InstanceLimitsEvent::{Excess, Notify, Recovered};
    let path = r"C:\Apps\app.exe";
    let alias = r"C:\Apps\APP.EXE";
    let events = alias_events(&[
        (&[path, path], Some(true)),
        (&[path, alias], None),
        (&[alias, path], Some(true)),
        (&[path], Some(true)),
    ]);
    assert_eq!(
        events,
        [
            (1, path.to_owned(), Excess(0)),
            (1, path.to_owned(), Notify(0)),
            (7, path.to_owned(), Recovered(0)),
        ]
    );
}

#[test]
fn an_unresolved_spelling_change_preserves_only_the_affected_incident() {
    use InstanceLimitsEvent::{Excess, Notify, Recovered};
    let path = r"C:\Apps\app.exe";
    let alias = r"C:\Apps\APP.EXE";
    let other = r"D:\Other\app.exe";
    let events = alias_events(&[
        (&[path, path, other, other], Some(true)),
        (&[alias, alias, other], None),
        (&[alias, alias, other], Some(true)),
    ]);
    assert_eq!(
        events,
        [
            (1, path.to_owned(), Excess(0)),
            (1, path.to_owned(), Notify(0)),
            (1, other.to_owned(), Excess(0)),
            (1, other.to_owned(), Notify(0)),
            (3, other.to_owned(), Recovered(0)),
        ]
    );
}

#[test]
fn unresolved_installations_qualify_only_once_after_a_confirmed_match() {
    use InstanceLimitsEvent::{Excess, Notify};
    let path = r"C:\Apps\app.exe";
    let alias = r"C:\Apps\APP.EXE";
    let events = alias_events(&[(&[path, alias], None), (&[path, alias], Some(true))]);
    assert_eq!(
        events,
        [
            (3, path.to_owned(), Excess(0)),
            (3, path.to_owned(), Notify(0)),
        ]
    );
}

#[test]
fn confirmed_case_sensitive_installations_recover_and_qualify_separately() {
    use InstanceLimitsEvent::{Excess, Notify, Recovered};
    let path = r"C:\Apps\app.exe";
    let other = r"C:\Apps\APP.EXE";
    let events = alias_events(&[
        (&[path, path, other], Some(false)),
        (&[path, other], None),
        (&[path, other, other], Some(false)),
        (&[path, other], Some(false)),
    ]);
    assert_eq!(
        events,
        [
            (1, path.to_owned(), Excess(0)),
            (1, path.to_owned(), Notify(0)),
            (5, path.to_owned(), Recovered(0)),
            (5, other.to_owned(), Excess(0)),
            (5, other.to_owned(), Notify(0)),
            (7, other.to_owned(), Recovered(0)),
        ]
    );
}

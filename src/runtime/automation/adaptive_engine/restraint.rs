//! CPU Pressure Restraint preflight, release ordering and verified episode changes.
//! All writes and restorations stay with the shared controllers.

use super::*;

pub(super) struct RestraintPass<'a> {
    pub(super) settings: &'a AdaptiveEngineProcessSettings,
    pub(super) explicit_cpu_allocation_rules: &'a [&'a [CpuAllocationRule]],
    pub(super) allow_cross_session_process_control: bool,
    pub(super) restraint_idle_pause: Option<RestraintIdlePause>,
    pub(super) priority_efficiency_controller: &'a mut PriorityEfficiencyController,
    pub(super) cpu_allocation_coordinator: &'a mut CpuAllocationCoordinator,
    pub(super) action_log: &'a mut ActionLog,
    pub(super) failures: &'a mut PriorityFailures,
}

pub(super) struct RestraintOutcome {
    pub(super) cpu_allocation_targets: Vec<CpuAllocationTarget>,
    pub(super) placement_limit: Option<usize>,
    pub(super) placement_attempts: Vec<(Instant, ProcessTargetKey)>,
    pub(super) skipped_processes: usize,
    pub(super) yielded_to_priority: bool,
    pub(super) yielded_to_efficiency: bool,
    pub(super) auto_excluded_processes: BTreeSet<String>,
}

impl AdaptiveEngineProcessManager {
    pub(super) fn reconcile_restraint(
        &mut self,
        mut pass: RestraintPass<'_>,
        restraint_candidates: Vec<(u32, Instant, ProcessControlTarget)>,
        restraint_allocation_selection: Option<CpuSelection>,
        mut cpu_allocation_targets: Vec<CpuAllocationTarget>,
    ) -> RestraintOutcome {
        let limits = RestraintLimits::for_settings(pass.settings);
        let placement_only = limits.placement.is_some();
        let mut auto_excluded_processes = BTreeSet::new();
        let qualified_episodes = restraint_candidates
            .iter()
            .filter(|_| !placement_only)
            .map(|(_, _, target)| target.key())
            .collect::<BTreeSet<_>>();
        if !self.failure_suppression.is_empty() {
            self.failure_suppression.retain_keys(
                &restraint_candidates
                    .iter()
                    .map(|(_, _, target)| {
                        process_failure_key(&target.executable_path.to_string_lossy())
                    })
                    .collect(),
            );
        }
        let mut skipped_processes = 0;
        let mut yielded_to_priority = false;
        let mut yielded_to_efficiency = false;
        let priority_action = match pass.settings.restraint_priority {
            AdaptiveRestraintPriority::BelowNormal => Some((
                PriorityClassValue::BelowNormal,
                "Lowered process priority to Below Normal during sustained CPU pressure.",
            )),
            AdaptiveRestraintPriority::Idle => Some((
                PriorityClassValue::Idle,
                "Lowered process priority to Idle during sustained CPU pressure.",
            )),
            AdaptiveRestraintPriority::ProcessorPlacementOnly => None,
        };
        let mut selected_candidates =
            select_restraint_candidates(restraint_candidates, limits.priority, |target| {
                let executable_path = target.executable_path.to_string_lossy();
                if placement_only
                    && (restraint_allocation_selection.is_none()
                        || cpu_allocation::contains_process(
                            pass.explicit_cpu_allocation_rules,
                            &executable_path,
                        ))
                {
                    return false;
                }
                if self.is_executable_path_suppressed(
                    target.id,
                    &target.name,
                    &executable_path,
                    pass.action_log,
                    &mut auto_excluded_processes,
                ) {
                    skipped_processes += 1;
                    return false;
                }
                match pass
                    .priority_efficiency_controller
                    .adaptive_restraint_preflight(
                        target,
                        pass.allow_cross_session_process_control,
                        priority_action.map(|(class, _)| class),
                        pass.settings.protect_non_normal_priority,
                    ) {
                    Ok(AdaptiveRestraintPreflight::Eligible) => true,
                    Ok(decision) => {
                        if let AdaptiveRestraintPreflight::BlockedBy(owner) = decision {
                            yielded_to_priority |= owner == ControlOwner::ProcessPriority;
                            yielded_to_efficiency |= owner == ControlOwner::EfficiencyMode;
                        }
                        self.clear_process_failure(&executable_path);
                        false
                    }
                    Err(error) => {
                        skipped_processes += usize::from(self.record_restraint_failure(
                            target,
                            error,
                            pass.action_log,
                            pass.failures,
                        ));
                        false
                    }
                }
            });

        self.release_unselected_restraints(
            &mut pass,
            &mut selected_candidates,
            &qualified_episodes,
            placement_only,
        );

        let priority_preservation = if pass.settings.protect_non_normal_priority {
            PriorityClassPreservation::OnlyNormal
        } else {
            PriorityClassPreservation::LowerKnownClass
        };
        let mut successful_priority_targets = BTreeSet::new();
        let mut placement_attempts = Vec::new();
        for (sampled_at, target) in selected_candidates {
            let Some((restraint_priority, restraint_message)) = priority_action else {
                if let Some(selection) = restraint_allocation_selection.as_ref() {
                    placement_attempts.push((sampled_at, target.key()));
                    cpu_allocation_targets.push(CpuAllocationTarget {
                        process_id: target.id,
                        process_name: target.name,
                        executable_path: target.executable_path.to_string_lossy().into_owned(),
                        mode: cpu_allocation_method(pass.settings),
                        selection: selection.clone(),
                        creation_time: target.creation_time,
                    });
                }
                continue;
            };
            let process_id = target.id;
            let executable_path = target.executable_path.to_string_lossy();
            let result = pass.priority_efficiency_controller.apply_priority_claim(
                PriorityClassClaim {
                    target: target.clone(),
                    owner: ControlOwner::AdaptiveEngine,
                    priority: restraint_priority,
                    preservation: priority_preservation,
                },
                pass.allow_cross_session_process_control,
            );
            if let Some(process) = self.tracked_processes.get_mut(&process_id).filter(|_| {
                matches!(
                    result,
                    Ok(ProcessPropertyApplyOutcome::Applied
                        | ProcessPropertyApplyOutcome::Unchanged)
                )
            }) {
                process.pressure_restraint.mark_selected(sampled_at);
                if restraint_allocation_selection.is_some() {
                    successful_priority_targets.insert(target.key());
                }
            }
            match result {
                Ok(ProcessPropertyApplyOutcome::Applied) => {
                    self.clear_process_failure(&executable_path);
                    pass.action_log.record(
                        ActionLogFeature::AdaptiveEngine,
                        Some(process_id),
                        target.name,
                        ActionLogResult::Applied,
                        restraint_message,
                    );
                }
                Ok(ProcessPropertyApplyOutcome::Preserved) => {
                    self.clear_process_failure(&executable_path);
                    skipped_processes += 1;
                }
                Ok(
                    ProcessPropertyApplyOutcome::Unchanged | ProcessPropertyApplyOutcome::Shadowed,
                ) => {
                    self.clear_process_failure(&executable_path);
                }
                Err(error) => {
                    skipped_processes += usize::from(self.record_restraint_failure(
                        &target,
                        error,
                        pass.action_log,
                        pass.failures,
                    ));
                }
            }
        }
        if let Some(selection) = restraint_allocation_selection.filter(|_| !placement_only) {
            cpu_allocation_targets = verified_restraint_allocation_targets(
                pass.priority_efficiency_controller
                    .adaptive_restraint_processes(),
                &successful_priority_targets,
                pass.explicit_cpu_allocation_rules,
                cpu_allocation_method(pass.settings),
                &selection,
            );
        }
        RestraintOutcome {
            cpu_allocation_targets,
            placement_limit: limits.placement,
            placement_attempts,
            skipped_processes,
            yielded_to_priority,
            yielded_to_efficiency,
            auto_excluded_processes,
        }
    }

    fn release_unselected_restraints(
        &mut self,
        pass: &mut RestraintPass<'_>,
        selected_candidates: &mut Vec<(Instant, ProcessControlTarget)>,
        qualified_episodes: &BTreeSet<ProcessTargetKey>,
        placement_only: bool,
    ) {
        let active_targets = selected_candidates
            .iter()
            .map(|(_, target)| target.key())
            .collect::<BTreeSet<_>>();
        let selected_ids = active_targets
            .iter()
            .map(|key| key.id)
            .collect::<BTreeSet<_>>();
        for (process_id, process) in &mut self.tracked_processes {
            if !selected_ids.contains(process_id) {
                process.pressure_restraint.lose_selection(placement_only);
            }
        }
        let no_targets = BTreeSet::new();
        let active_priority_targets = if placement_only {
            &no_targets
        } else {
            &active_targets
        };
        let release = pass
            .priority_efficiency_controller
            .reconcile_adaptive_restraint_targets(active_priority_targets, qualified_episodes);
        // A process awaiting restoration can still occupy a restraint slot.
        if !release.failures.is_empty()
            || (placement_only
                && pass
                    .priority_efficiency_controller
                    .adaptive_restraint_processes()
                    .next()
                    .is_some())
        {
            selected_candidates.clear();
        }
        self.merge_controller_release(
            release,
            pass.action_log,
            pass.restraint_idle_pause.map_or(
                "process no longer qualifies for CPU Pressure Restraint",
                RestraintIdlePause::release_reason,
            ),
            "process priority",
            pass.failures,
        );
        if !placement_only {
            let (release, pending) = pass
                .cpu_allocation_coordinator
                .release_adaptive_episode_placements_except(&no_targets);
            if pending {
                selected_candidates.clear();
            }
            pass.failures.count += release.failures.len();
            if pass.failures.last_error.is_none() {
                pass.failures.last_error = release
                    .failures
                    .first()
                    .map(|failure| failure.error.to_string());
            }
            placement_generation::record_cpu_allocation_reconciliation(
                CpuAllocationReconciliationSummary {
                    releases: release,
                    ..Default::default()
                },
                pass.action_log,
            );
        }
    }

    // A placement-only hold starts only after the coordinator verifies this exact target.
    pub(super) fn confirm_placement_attempts(
        &mut self,
        placement_attempts: Vec<(Instant, ProcessTargetKey)>,
        cpu_allocation_coordinator: &CpuAllocationCoordinator,
    ) {
        for (sampled_at, key) in placement_attempts {
            let Some(process) = self.tracked_processes.get_mut(&key.id) else {
                continue;
            };
            let verified = cpu_allocation_coordinator
                .verified_adaptive_episode_placement(&key)
                .is_some();
            process
                .pressure_restraint
                .confirm_placement(sampled_at, verified);
        }
    }
}

pub(super) fn select_restraint_candidates(
    mut candidates: Vec<(u32, Instant, ProcessControlTarget)>,
    priority_limit: Option<usize>,
    mut eligible: impl FnMut(&ProcessControlTarget) -> bool,
) -> Vec<(Instant, ProcessControlTarget)> {
    // A rejected preflight must leave the slot available to the next candidate.
    // Placement-only restraints are capped later by the allocation coordinator.
    candidates.sort_unstable_by_key(|(score, _, target)| restraint_rank(*score, target.id));
    candidates
        .into_iter()
        .filter(|(_, _, target)| eligible(target))
        .take(priority_limit.unwrap_or(usize::MAX))
        .map(|(_, sampled_at, target)| (sampled_at, target))
        .collect()
}

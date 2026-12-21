//! Drive each static placement owner from the current cycle's selection.
use super::placement_generation::{cpu_allocation_action_log_context, CpuAllocationManager};
use crate::{
    action_log::ActionLog,
    config::{CpuAllocationRule, CpuAllocationSettings, ProcessGuardSettings},
    control::{
        cpu_allocation::{CpuAllocationCoordinator, CpuAllocationPlatform},
        process::ControlOwner,
    },
    features::cpu_control::cpu_allocation::{
        selection::{select, Selection},
        CpuAllocationMode, CpuAllocationSnapshot,
    },
    runtime::observations::CycleObservations,
};

/// Production and test runtimes bind the same owner to each independent claim set.
pub(super) struct StaticPlacements {
    pub(super) soft: StaticPlacement,
    pub(super) hard: StaticPlacement,
}

impl Default for StaticPlacements {
    fn default() -> Self {
        Self {
            soft: StaticPlacement::cpu_sets_soft(),
            hard: StaticPlacement::processor_affinity_hard(),
        }
    }
}

pub(super) struct StaticPlacement {
    manager: CpuAllocationManager,
    owner: ControlOwner,
    mode: CpuAllocationMode,
    status_after_release: Option<CpuAllocationSnapshot>,
}

impl StaticPlacement {
    pub(super) fn cpu_sets_soft() -> Self {
        Self::new(ControlOwner::CpuSetsSoft, CpuAllocationMode::SoftCpuSets)
    }

    pub(super) fn processor_affinity_hard() -> Self {
        Self::new(
            ControlOwner::ProcessorAffinityHard,
            CpuAllocationMode::HardAffinity,
        )
    }

    fn new(owner: ControlOwner, mode: CpuAllocationMode) -> Self {
        let (feature, _) = cpu_allocation_action_log_context(owner);
        Self {
            manager: CpuAllocationManager::with_action_log_feature(feature),
            owner,
            mode,
            status_after_release: None,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the static pass borrows the existing settings, observations and coordinator"
    )]
    pub(super) fn update<P: CpuAllocationPlatform>(
        &mut self,
        coordinator: &mut CpuAllocationCoordinator<P>,
        settings: &CpuAllocationSettings,
        soft_reservations: &[CpuAllocationRule],
        process_guard: &ProcessGuardSettings,
        automation_enabled: bool,
        allow_cross_session_process_control: bool,
        observations: &mut CycleObservations,
        action_log: &mut ActionLog,
    ) -> CpuAllocationSnapshot {
        self.status_after_release = None;
        let (targets, scanned_processes) = match select(
            settings,
            soft_reservations,
            process_guard,
            self.mode,
            automation_enabled,
            allow_cross_session_process_control,
            observations,
        ) {
            Selection::AutomationDisabled => {
                return self.release(
                    coordinator,
                    CpuAllocationSnapshot::default(),
                    "automation disabled",
                    action_log,
                );
            }
            Selection::FeatureDisabled => {
                let (_, label) = cpu_allocation_action_log_context(self.owner);
                return self.release(
                    coordinator,
                    CpuAllocationSnapshot::default(),
                    &format!("{label} disabled"),
                    action_log,
                );
            }
            Selection::NoRules => {
                let (_, label) = cpu_allocation_action_log_context(self.owner);
                return self.release(
                    coordinator,
                    CpuAllocationSnapshot {
                        enabled: true,
                        ..Default::default()
                    },
                    &format!("no {label} rules configured"),
                    action_log,
                );
            }
            Selection::Paused(reason, error) => {
                return self.release(
                    coordinator,
                    CpuAllocationSnapshot {
                        enabled: true,
                        observation_paused: true,
                        last_error: error,
                        ..Default::default()
                    },
                    reason,
                    action_log,
                );
            }
            Selection::Ready {
                targets,
                scanned_processes,
            } => (targets, scanned_processes),
        };

        if targets.is_empty() && !coordinator.needs_topology_observation() {
            return self
                .manager
                .reconcile_empty_generation(coordinator, self.owner, scanned_processes, action_log)
                .snapshot;
        }

        let topology = observations.cpu_topology();
        self.manager
            .reconcile_targets(
                coordinator,
                topology.as_deref().map_err(String::as_str),
                self.owner,
                process_guard,
                targets,
                None,
                None,
                scanned_processes,
                allow_cross_session_process_control,
                action_log,
            )
            .snapshot
    }

    fn release<P: CpuAllocationPlatform>(
        &mut self,
        coordinator: &mut CpuAllocationCoordinator<P>,
        mut status: CpuAllocationSnapshot,
        reason: &str,
        action_log: &mut ActionLog,
    ) -> CpuAllocationSnapshot {
        let released = self
            .manager
            .release_snapshot(coordinator, self.owner, reason, action_log);
        if released.last_error.is_some() {
            // Keep an independent observation error until this owner's cleanup succeeds.
            self.status_after_release = Some(status.clone());
            status.failed_processes = released.failed_processes;
            status.last_error = released.last_error;
        }
        status
    }

    pub(super) fn pause_for_power_source<P: CpuAllocationPlatform>(
        &mut self,
        coordinator: &mut CpuAllocationCoordinator<P>,
        action_log: &mut ActionLog,
    ) -> CpuAllocationSnapshot {
        self.status_after_release = None;
        self.release(
            coordinator,
            CpuAllocationSnapshot {
                enabled: true,
                observation_paused: true,
                waiting_for_power_source: true,
                ..Default::default()
            },
            "Windows power source is unavailable",
            action_log,
        )
    }

    pub(super) fn take_settled_release_status<P: CpuAllocationPlatform>(
        &mut self,
        coordinator: &CpuAllocationCoordinator<P>,
    ) -> Option<CpuAllocationSnapshot> {
        if self.status_after_release.is_some()
            && coordinator.policy_managed_process_count(self.owner) == 0
        {
            self.status_after_release.take()
        } else {
            None
        }
    }
}

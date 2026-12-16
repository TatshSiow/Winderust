use super::{
    efficiency_mode::{EfficiencyModeManager, EfficiencyModeSnapshot},
    process_priority::{ProcessPriorityHandoff, ProcessPriorityManager, ProcessPrioritySnapshot},
};
use crate::{
    action_log::ActionLog,
    config::{ProcessPrioritySetting, Settings},
    control::priority_efficiency::BlockedHandoffFixture,
    process_values::ProcessInfo,
    runtime::{automation::PriorityPlan, observations::CycleObservations},
};
use std::time::Duration;

#[derive(Default)]
struct Managers {
    priority: ProcessPriorityManager,
    efficiency: EfficiencyModeManager,
}

impl Managers {
    fn pass(
        &mut self,
        fixture: &mut BlockedHandoffFixture,
        withdraw: bool,
        blocked: bool,
    ) -> (EfficiencyModeSnapshot, ProcessPrioritySnapshot) {
        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.general.allow_cross_session_process_control = true;
        settings.process_priority.enabled = true;
        settings.process_priority.foreground_detection_enabled = false;
        settings.process_priority.visible_window_detection_enabled = false;
        settings.process_priority.preserve_background_priority = false;
        settings.process_priority.background_priority = if withdraw {
            ProcessPrioritySetting::AboveNormal
        } else {
            ProcessPrioritySetting::BelowNormal
        };
        settings.efficiency_mode.enabled = true;
        settings.efficiency_mode.foreground_detection_enabled = false;
        settings.efficiency_mode.visible_window_detection_enabled = false;
        settings.efficiency_mode.background_efficiency_mode = !withdraw;

        let schedule = PriorityPlan::new(&settings, &settings, Some(true), true, true, blocked);
        assert!(
            schedule.efficiency_mode.refresh_required && schedule.process_priority.refresh_required
        );
        assert_eq!(schedule.process_priority.active, !blocked);
        let rows = [(7, 1), (8, 2)].map(|(id, generation)| ProcessInfo {
            creation_time: Some(generation),
            session_id: Some(1),
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: id == 8 || !withdraw,
            image_path: Some(r"C:\Apps\app7.exe".into()),
            ..ProcessInfo::from_entry(id, 0, "app7.exe".into())
        });
        let mut observations = CycleObservations::with_processes(rows.into())
            .with_session_source(|| Some(1))
            .with_audio_source(|| Ok(Default::default()));
        let guard = &settings.advanced.process_guard;
        let plan = ProcessPriorityManager::plan(
            &settings.process_priority,
            guard,
            true,
            true,
            None,
            &mut observations,
        )
        .scheduled(schedule.process_priority.active);
        let mut log = ActionLog::default();
        let mut results = Default::default();
        let controller = fixture.controller();
        let efficiency = self.efficiency.update_with_process_priority(
            controller,
            &settings.efficiency_mode,
            guard,
            true,
            true,
            None,
            &mut observations,
            &mut log,
            Some(ProcessPriorityHandoff {
                manager: &self.priority,
                plan: &plan,
                results: &mut results,
            }),
        );
        // An inactive schedule and a pending release must each prevent early replacement.
        assert!(results.is_empty());
        let priority = self
            .priority
            .apply_plan(controller, plan, guard, true, &mut log, results);
        (efficiency, priority)
    }
}

#[test]
fn scheduled_withdrawal_during_recovery_keeps_the_siblings_claim_and_retry_order() {
    for helper_exited in [true, false] {
        let mut fixture = BlockedHandoffFixture::new();
        let mut managers = Managers::default();
        let (efficiency, priority) = managers.pass(&mut fixture, false, false);
        assert_eq!(efficiency.throttled_processes, 2);
        assert_eq!(priority.efficiency_mode_shadowed_processes, 2);

        fixture.block();
        let (efficiency, priority) = managers.pass(&mut fixture, true, true);
        assert_eq!(efficiency.failed_processes, 4);
        assert_eq!(priority.failed_processes, 1);
        assert_eq!(priority.adjusted_processes, 0);
        assert!(priority.auto_excluded_processes.is_empty());
        let due = fixture.assert_pending();
        let early = due - Duration::from_millis(1);
        if helper_exited {
            fixture.confirm_helper_exit();
            fixture.controller().retry_priority_after_helper_exit(early);
            assert_eq!(fixture.assert_pending(), due);
            fixture.controller().retry_priority_after_helper_exit(due);
            fixture.assert_only_unclaimed_priority_restored();
            continue;
        }

        // Simulate a working journal on the next eligible pass. Real helper exit
        // never resumes automatic writes in the blocked worker.
        fixture.resume_journal();
        fixture.controller().retry_pending_releases(early);
        assert_eq!(fixture.assert_pending(), due);
        let (efficiency, priority) = managers.pass(&mut fixture, true, false);
        assert_eq!(priority.adjusted_processes, 1);
        assert_eq!(priority.failed_processes, 0);
        let controller = fixture.controller();
        let retry = controller
            .retry_pending_releases(due)
            .efficiency_mode
            .unwrap();
        assert_eq!(retry.restored_processes, 2);
        assert!(retry.failures.is_empty());
        let status = managers
            .efficiency
            .with_release_status(controller, efficiency);
        assert_eq!(status.failed_processes, 0);
        assert_eq!(status.throttled_processes, 0);
        fixture.assert_resumed();
    }
}

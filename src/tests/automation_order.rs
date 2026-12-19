//! Host-level checks for production automation composition and dispatch order.
use super::{assert_source_call_order, source_scope};

#[test]
fn automation_feature_execution_order_is_characterized() {
    assert_source_call_order(
        include_str!("../runtime/automation/priority_dispatch.rs"),
        "fn before_adaptive(",
        "schedule.schedule_next(scheduler, RefreshDomain::MemoryPriority, now)",
        &[
            "runner.run_efficiency_mode_update(",
            "runner.run_process_priority_update(",
            "fn after_adaptive(",
            "runner.run_io_priority_update(",
            "runner.run_thread_priority_update(",
            "runner.run_dynamic_priority_boost_update(",
            "runner.run_gpu_priority_update(",
            "runner.run_memory_priority_update(",
        ],
    );
    assert_source_call_order(
        include_str!("../runtime/automation.rs"),
        "let priority = PriorityDispatch {",
        "runner.publish_action_log_if_changed(&shared);",
        &[
            "priority.before_adaptive(",
            "runner.run_adaptive_engine_process_update(",
            "sample_bottleneck(",
            "priority.after_adaptive(",
            "runner.run_process_control_commands(",
            "runner.run_app_suspension_update(",
            "runner.run_cpu_sets_soft_update(",
            "runner.run_processor_affinity_hard_update(",
            "runner.run_instance_balancing_update(",
            "runner.run_cpu_limiter_update(",
            "runner.run_cpu_allocation_reconciliation(",
            "runner.run_by_running_app_update(",
            "runner.run_memory_trim_",
            "runner.run_timer_resolution_update(",
            "runner.run_sleep_prevention_update(",
            "runner.run_adaptive_power_plan_update(",
            "runner.run_check(",
        ],
    );
}

#[test]
fn shared_control_inputs_are_characterized() {
    let source = include_str!("../runtime/automation/runner.rs");
    let workload = source_scope(
        source,
        "pub(super) fn run_adaptive_engine_process_update",
        "pub(super) fn run_adaptive_power_plan_update",
    );
    assert!(workload.contains("priority_efficiency_controller"));
    assert!(workload.contains("by_running_app_manager.selection()"));
    assert!(workload
        .contains("explicit_cpu_allocation_rules(settings, alternate_cpu_allocation_profile)"));

    let priority_control = include_str!("../runtime/automation/runner/priority_control.rs");
    for feature in ["efficiency_mode", "process_priority"] {
        let method = format!("fn run_{feature}_update(");
        let update = source_scope(priority_control, &method, "\n    }");
        for call in [".pause_for_power_source(", ".update("] {
            let (_, arguments) = update
                .split_once(call)
                .unwrap_or_else(|| panic!("{feature} should call {call}"));
            assert!(
                arguments
                    .trim_start()
                    .starts_with("&mut self.priority_efficiency_controller,"),
                "{feature} must use the shared controller for {call}"
            );
        }
    }

    let cpu_limiter = source_scope(
        source,
        "pub(super) fn run_cpu_limiter_update",
        "pub(super) fn run_cpu_allocation_reconciliation",
    );
    assert!(cpu_limiter.contains("cpu_allocation_coordinator"));
    assert!(cpu_limiter.contains("affinity_limiter.update"));
    assert!(cpu_limiter.contains("cpu_limiter_controller"));
    assert!(cpu_limiter.contains("app_suspension_controller"));
}

#[test]
#[ignore = "requires the Windows active-plan reader"]
fn native_ordinary_power_plan_checks_run_with_or_without_tray_visibility() -> Result<(), String> {
    use crate::power::decision::DecisionState;
    use crate::{
        application::settings::{RuntimeSettingsSnapshot, SettingsRevision},
        config::{InputDetectionSettings, Settings},
        runtime::automation::RuntimeHandle,
        tray,
    };
    use std::{
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };

    const ISOLATED: &str = "WINDERUST_TEST_ISOLATED_POWER_PLAN_VISIBILITY";
    const VERIFIED: &str = "Verified power plan checks in both tray visibility states.";
    if std::env::var_os(ISOLATED).is_none() {
        let test = "tests::automation_order::native_ordinary_power_plan_checks_run_with_or_without_tray_visibility";
        let executable = std::env::current_exe().map_err(|error| error.to_string())?;
        let output = std::process::Command::new(executable)
            .args(["--ignored", "--exact", test, "--nocapture"])
            .env(ISOLATED, "1")
            .output()
            .map_err(|error| error.to_string())?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        if !output.status.success() || !stdout.contains(VERIFIED) {
            return Err(format!(
                "Isolated power plan visibility test failed: {}\n{stdout}\n{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        return Ok(());
    }

    crate::power::powercfg::active_plan()?;
    for hidden in [false, true] {
        tray::set_hidden_to_tray(hidden);
        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.general.pause_power_plan_switching_while_plugged_in = false;
        settings.by_activity.enabled = true;
        settings.by_activity.power_plans.power_save_guid = Some("fixture-idle".into());
        // Keep the ordinary route enabled while making an idle selection impossible.
        settings.by_activity.input_detection = InputDetectionSettings {
            keyboard: false,
            mouse: false,
            controller: false,
        };
        let snapshot = RuntimeSettingsSnapshot {
            runtime_revision: SettingsRevision::initial(),
            persisted_revision: SettingsRevision::initial(),
            value: Arc::new(settings),
        };
        let startup = crate::runtime_startup(&snapshot);
        assert_eq!((startup.tray.is_hidden)(), hidden);
        assert!(!tray::has_visibility_listener());
        let runtime = RuntimeHandle::start(startup);
        assert!(tray::has_visibility_listener());
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let status = runtime.status_snapshot_since(0).expect("runtime status");
            let plan = &status.power_plan_status;
            if plan.decision_state == Some(DecisionState::NoPowerPlanSelected) {
                assert!(plan.current_guid.is_some());
                assert!(plan.target_guid.is_none());
                assert!(plan.owner.is_none());
                break;
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "No ordinary plan decision with tray hidden={hidden}: {plan:?}; {:?}",
                    status.worker_error
                ));
            }
            thread::sleep(Duration::from_millis(10));
        }
        runtime.shutdown()?;
        assert!(!tray::has_visibility_listener());
    }
    println!("{VERIFIED}");
    Ok(())
}

#[test]
fn automation_shutdown_restores_reversible_features_in_reverse_order() {
    assert_source_call_order(
        include_str!("../runtime/automation/runner.rs"),
        "pub(super) fn shutdown(&mut self)",
        "pub(super) fn note_settings",
        &[
            "self.release_sleep_prevention(",
            "self.run_timer_resolution_update(",
            "self.run_by_running_app_update(",
            "self.run_cpu_limiter_update(",
            "self.cpu_limiter_controller.take()",
            "self.run_processor_affinity_hard_update(",
            "self.run_cpu_sets_soft_update(",
            "self.run_app_suspension_update(",
            "self.run_memory_priority_update(",
            "self.memory_priority_controller.shutdown(",
            "self.run_gpu_priority_update(",
            "self.gpu_priority_controller.shutdown(",
            "self.run_dynamic_priority_boost_update(",
            "self.dynamic_priority_boost_controller.shutdown(",
            "self.run_thread_priority_update(",
            "self.thread_priority_controller.shutdown(",
            "self.run_process_priority_update(",
            "self.run_io_priority_update(",
            "self.io_priority_controller.shutdown(",
            "self.run_adaptive_engine_process_update(",
            "self.cpu_allocation_coordinator.shutdown(",
            "self.run_efficiency_mode_update(",
            "self.priority_efficiency_controller.shutdown(",
            "self.power_plan_controller.shutdown(",
        ],
    );
}

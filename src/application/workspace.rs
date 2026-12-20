//! Application owns the workspace's access to one running session. The UI keeps only
//! the last delivered status and borrows the command set for the active page.
use super::{
    feature_status::power_plan::ManualSwitch,
    process_list_values::commands::Commands,
    settings::SettingsResult,
    shutdown::{shutdown_runtime_and_recovery, FinishRecovery},
    watchdog::{WatchdogCommands, WatchdogStatus},
    SettingsEditor,
};
use crate::{
    action_log::{ActionLogEntry, ActionLogSummaries},
    config::{PowerSourceProfile, Settings},
    power::decision::PowerPlanStatus,
    runtime::automation::{
        PowerPlanRuleContext, RuntimeFeatureStatus, RuntimeHandle, RuntimeStatusSnapshot,
    },
};
use std::sync::{Arc, Weak};

#[derive(Clone)]
pub(crate) struct Session {
    runtime: Arc<RuntimeHandle>,
    recovery: Option<Arc<dyn FinishRecovery>>,
}

impl Session {
    pub(crate) fn new(runtime: Arc<RuntimeHandle>, recovery: Arc<dyn FinishRecovery>) -> Self {
        Self {
            runtime,
            recovery: Some(recovery),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(settings: &mut SettingsEditor) -> Self {
        Self {
            runtime: Arc::new(RuntimeHandle::start(&settings.runtime_settings_snapshot())),
            recovery: None,
        }
    }

    pub(crate) fn shutdown(&self) -> Result<(), String> {
        shutdown_runtime_and_recovery(&self.runtime, self.recovery.as_deref())
    }

    pub(crate) fn session_end_callback(&self) -> impl Fn() + Send + Sync + 'static {
        let runtime = Arc::downgrade(&self.runtime);
        move || {
            if let Some(runtime) = runtime.upgrade() {
                runtime.request_session_end();
            }
        }
    }

    pub(crate) fn session_ending(&self) -> bool {
        self.runtime.session_ending()
    }

    pub(crate) fn watch_exclusions(&self, wake: impl Fn() + Send + Sync + 'static) {
        self.runtime.set_auto_exclusion_wake(Arc::new(wake));
    }

    pub(crate) fn apply_exclusions(
        &self,
        settings: &mut SettingsEditor,
        generation: &mut u64,
    ) -> Option<SettingsResult<bool>> {
        let patch = self.runtime.take_auto_exclusion_patch_since(generation)?;
        let result = settings.apply_auto_exclusion_patch(&patch);
        if result.is_err() {
            self.runtime.requeue_auto_exclusion_patch(patch);
        }
        Some(result)
    }

    pub(crate) fn publish(&self, settings: &mut SettingsEditor) {
        self.runtime
            .replace_settings(&settings.runtime_settings_snapshot());
    }

    pub(crate) fn clear_action_log(&self) {
        self.runtime.clear_action_log()
    }

    pub(crate) fn process_commands(&self) -> Commands<'_> {
        Commands::new(&self.runtime)
    }
    pub(crate) fn watchdog(&self) -> WatchdogCommands<'_> {
        WatchdogCommands::new(&self.runtime)
    }
    pub(crate) fn manual_switch(&self) -> ManualSwitch<'_> {
        ManualSwitch::new(&self.runtime)
    }

    pub(crate) fn status_source(&self) -> StatusSource {
        StatusSource(Arc::downgrade(&self.runtime))
    }
    pub(crate) fn status_since(&self, generation: u64) -> Option<WorkspaceStatus> {
        self.runtime
            .status_snapshot_since(generation)
            .map(WorkspaceStatus::from)
    }
}

/// A parked or retiring reader cannot keep the session or recovery alive.
pub(crate) struct StatusSource(Weak<RuntimeHandle>);

impl StatusSource {
    pub(crate) fn changed(&self, generation: u64) -> bool {
        self.0
            .upgrade()
            .is_none_or(|runtime| runtime.status_generation() != generation)
    }
}

#[derive(Clone, Default)]
pub(crate) struct WorkspaceStatus {
    pub(crate) generation: u64,
    pub(crate) appearance_change_generation: u64,
    pub(crate) worker_error: Option<String>,
    pub(crate) log: LogStatus,
    pub(crate) power: PowerStatus,
    pub(super) feature_status: Arc<RuntimeFeatureStatus>,
}

#[derive(Clone, Default)]
pub(crate) struct LogStatus {
    pub(crate) entries: Arc<[ActionLogEntry]>,
    pub(crate) summaries: Arc<ActionLogSummaries>,
}
impl LogStatus {
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.summaries.is_empty()
    }
}

#[derive(Clone, Default)]
pub(crate) struct PowerStatus {
    pub(crate) plan: Arc<PowerPlanStatus>,
    context: Option<PowerPlanRuleContext>,
}
impl PowerStatus {
    pub(crate) fn published_profile(&self, source: PowerSourceProfile) -> Option<&Settings> {
        let context = self
            .context
            .as_ref()
            .filter(|context| context.source == source)?;
        Some(match source {
            PowerSourceProfile::PluggedIn => context.settings.as_ref(),
            PowerSourceProfile::OnBattery => context.settings.battery_profile(),
        })
    }
    #[cfg(test)]
    pub(crate) fn set_profile(&mut self, settings: Arc<Settings>, source: PowerSourceProfile) {
        self.context = Some(PowerPlanRuleContext { settings, source });
    }
}

impl From<RuntimeStatusSnapshot> for WorkspaceStatus {
    fn from(s: RuntimeStatusSnapshot) -> Self {
        // Move each shared segment once on a generation change. Page reads borrow it.
        Self {
            generation: s.generation,
            appearance_change_generation: s.appearance_change_generation,
            worker_error: s.worker_error,
            log: LogStatus {
                entries: s.action_log_entries,
                summaries: s.action_log_summaries,
            },
            power: PowerStatus {
                plan: s.power_plan_status,
                context: s.power_plan_rule_context,
            },
            feature_status: s.feature_status,
        }
    }
}

impl WorkspaceStatus {
    pub(crate) fn suspended_instances(&self) -> &[(u32, u64)] {
        &self
            .feature_status
            .app_suspension
            .suspended_process_instances
    }

    pub(crate) fn watchdog(&self) -> WatchdogStatus<'_> {
        WatchdogStatus::new(&self.feature_status)
    }
    pub(crate) fn timer_resolution(
        &self,
    ) -> &crate::metric_values::timer_resolution::TimerResolutionSnapshot {
        &self.feature_status.timer_resolution
    }
}

pub(crate) struct BalancingRuleStatus<'a> {
    pub(crate) label: &'static str,
    detail: Option<&'a crate::runtime::automation::InstanceBalancingDetail>,
}

impl BalancingRuleStatus<'_> {
    // Sorting reads the label alone. Format a tooltip only for a rendered row.
    pub(crate) fn detail(&self) -> String {
        self.detail
            .map_or_else(String::new, |detail| detail.message(&[]))
    }
}

impl WorkspaceStatus {
    pub(crate) fn limiter(&self) -> &crate::process_values::cpu_limiter::CpuLimiterSnapshot {
        &self.feature_status.cpu_limiter
    }

    pub(crate) fn allocation_exclusions(&self, hard: bool) -> &[String] {
        let allocation = if hard {
            &self.feature_status.processor_affinity_hard
        } else {
            &self.feature_status.cpu_sets_soft
        };
        &allocation.auto_excluded_processes
    }

    pub(crate) fn balancing_rule(
        &self,
        rule: &crate::config::InstanceBalancingRule,
        master_enabled: bool,
    ) -> BalancingRuleStatus<'_> {
        let enabled = master_enabled && rule.enabled;
        let result = self.feature_status.instance_balancing.rule_result(rule);
        BalancingRuleStatus {
            label: crate::application::process_rules::instance_balancing_status(enabled, result),
            detail: result.filter(|_| enabled).map(|(_, detail)| detail),
        }
    }

    pub(crate) fn cpu_error(&self, page: crate::application::navigation::Page) -> Option<&str> {
        use crate::application::navigation::Page;
        match page {
            Page::AdaptiveEngine => self
                .feature_status
                .adaptive_engine_process
                .last_error
                .as_deref(),
            Page::CpuLimiter => self.limiter().last_error.as_deref(),
            Page::InstanceBalancing => self.feature_status.instance_balancing.last_error.as_deref(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishing_moves_shared_status_without_rebuilding_collections() {
        let status = RuntimeStatusSnapshot::default();
        let previous = status.clone();
        let view = WorkspaceStatus::from(status);
        assert!(Arc::ptr_eq(&previous.feature_status, &view.feature_status));
        assert!(Arc::ptr_eq(&previous.power_plan_status, &view.power.plan));
        assert!(Arc::ptr_eq(&previous.action_log_entries, &view.log.entries));
        assert!(Arc::ptr_eq(
            &previous.action_log_summaries,
            &view.log.summaries
        ));
    }

    #[test]
    fn reader_only_checks_generation_and_cannot_keep_a_session_alive() {
        let mut settings = Settings::default();
        settings.general.enabled = false;
        let session = Session::for_test(&mut SettingsEditor::with_memory_storage(settings));
        let source = session.status_source();
        session.shutdown().unwrap();
        let last = session.status_since(u64::MAX).unwrap();
        assert!(!source.changed(last.generation));
        assert!(session.status_since(last.generation).is_none());
        drop(session);
        assert!(source.0.upgrade().is_none());
        assert!(source.changed(last.generation));
    }
}

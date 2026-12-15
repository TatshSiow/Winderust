//! Decide which Priority Control domains can run on this pass. The scheduler
//! still owns each deadline and the worker still dispatches in feature order.
use super::{efficiency_mode_policy_varies_by_source, feature_refresh_required, Settings};

pub(super) struct PriorityPlan {
    pub(super) efficiency_mode: PrioritySourceSchedule,
    pub(super) process_priority: PrioritySourceSchedule,
    pub(super) thread_priority: PrioritySourceSchedule,
    pub(super) dynamic_priority_boost: PrioritySourceSchedule,
    pub(super) io_priority: PrioritySourceSchedule,
    pub(super) gpu_priority: PrioritySourceSchedule,
    pub(super) memory_priority: PrioritySourceSchedule,
}

pub(super) struct PrioritySourceSchedule {
    pub(super) active: bool,
    pub(super) refresh_required: bool,
    pub(super) waiting_for_source: bool,
    pub(super) source_recheck: bool,
}

impl PriorityPlan {
    pub(super) fn new(
        configured: &Settings,
        settings: &Settings,
        plugged_in: Option<bool>,
        windows_event_watcher_active: bool,
        settings_changed: bool,
        recovery_blocked: bool,
    ) -> Self {
        let inputs = PriorityInputs {
            configured,
            settings,
            plugged_in,
            windows_event_watcher_active,
            settings_changed,
            recovery_blocked,
        };
        Self {
            // Efficiency Mode compares actionable tiers and custom rules.
            efficiency_mode: inputs.schedule(
                feature_refresh_required(settings, settings.efficiency_mode.enabled),
                || efficiency_mode_policy_varies_by_source(configured),
            ),
            process_priority: inputs
                .priority(|p| (&p.process_priority, p.process_priority.enabled)),
            thread_priority: inputs.priority(|p| (&p.thread_priority, p.thread_priority.enabled)),
            dynamic_priority_boost: inputs
                .priority(|p| (&p.dynamic_priority_boost, p.dynamic_priority_boost.enabled)),
            io_priority: inputs.priority(|p| (&p.io_priority, p.io_priority.enabled)),
            gpu_priority: inputs.priority(|p| (&p.gpu_priority, p.gpu_priority.enabled)),
            memory_priority: inputs.priority(|p| (&p.memory_priority, p.memory_priority.enabled)),
        }
    }

    pub(super) fn any_active(&self) -> bool {
        self.any(|schedule| schedule.active)
    }

    pub(super) fn needs_visible_windows(&self, settings: &Settings) -> bool {
        (self.efficiency_mode.active && settings.efficiency_mode.visible_window_detection_enabled)
            || (self.process_priority.active
                && settings.process_priority.visible_window_detection_enabled)
            || (self.thread_priority.active
                && settings.thread_priority.visible_window_detection_enabled)
            || (self.dynamic_priority_boost.active
                && settings
                    .dynamic_priority_boost
                    .visible_window_detection_enabled)
            || (self.io_priority.active && settings.io_priority.visible_window_detection_enabled)
            || (self.gpu_priority.active && settings.gpu_priority.visible_window_detection_enabled)
            || (self.memory_priority.active
                && settings.memory_priority.visible_window_detection_enabled)
    }

    pub(super) fn source_recheck(&self) -> bool {
        self.any(|schedule| schedule.source_recheck)
    }

    fn any(&self, predicate: impl Fn(&PrioritySourceSchedule) -> bool) -> bool {
        predicate(&self.efficiency_mode)
            || predicate(&self.process_priority)
            || predicate(&self.thread_priority)
            || predicate(&self.dynamic_priority_boost)
            || predicate(&self.io_priority)
            || predicate(&self.gpu_priority)
            || predicate(&self.memory_priority)
    }
}

struct PriorityInputs<'a> {
    configured: &'a Settings,
    settings: &'a Settings,
    plugged_in: Option<bool>,
    windows_event_watcher_active: bool,
    settings_changed: bool,
    recovery_blocked: bool,
}

impl PriorityInputs<'_> {
    fn priority<T: Eq>(&self, policy: impl Fn(&Settings) -> (&T, bool)) -> PrioritySourceSchedule {
        let active_policy = |settings| {
            let (policy, enabled) = policy(settings);
            feature_refresh_required(settings, enabled).then_some(policy)
        };
        let current = active_policy(self.settings);
        self.schedule(current.is_some(), || {
            self.configured
                .on_battery
                .as_deref()
                .is_some_and(|battery| {
                    let other = if self.plugged_in == Some(false) {
                        self.configured
                    } else {
                        battery
                    };
                    current != active_policy(other)
                })
        })
    }

    fn schedule(
        &self,
        enabled: bool,
        policy_varies: impl FnOnce() -> bool,
    ) -> PrioritySourceSchedule {
        // A running domain already checks its source on the next ordinary pass.
        // Compare profiles only when the source is unknown or a wake could be missed.
        let can_run = enabled && !self.recovery_blocked;
        let source_recheck = (self.plugged_in.is_none()
            || (!self.windows_event_watcher_active && !can_run))
            && policy_varies();
        let waiting_for_source = self.plugged_in.is_none() && source_recheck;
        let active = can_run && !waiting_for_source;
        PrioritySourceSchedule {
            active,
            // On transitions even a blocked domain must withdraw obsolete claims.
            refresh_required: self.settings_changed || active,
            waiting_for_source,
            source_recheck,
        }
    }
}

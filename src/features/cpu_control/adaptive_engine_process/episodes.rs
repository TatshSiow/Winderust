//! CPU Pressure Restraint qualification and placement invalidation.
use super::{policy::pressure_gate_changed, BackgroundThresholds, GameWorkload, TrackedProcess};
use crate::config::AdaptiveEngineProcessSettings;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PressureRestraintEpisode {
    hot_since: Option<Instant>,
    selected_since: Option<Instant>,
    below_since: Option<Instant>,
}

impl PressureRestraintEpisode {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn is_selected(&self) -> bool {
        self.selected_since.is_some()
    }

    pub(crate) fn mark_selected(&mut self, sampled_at: Instant) {
        self.selected_since.get_or_insert(sampled_at);
    }

    pub(crate) fn confirm_placement(&mut self, sampled_at: Instant, verified: bool) {
        if verified {
            self.mark_selected(sampled_at);
        } else if self.is_selected() {
            self.reset();
        }
    }

    pub(crate) fn lose_selection(&mut self, placement_only: bool) {
        if placement_only && self.is_selected() {
            self.reset();
        } else {
            self.selected_since = None;
            self.below_since = None;
        }
    }

    pub(crate) fn qualifies(
        &mut self,
        settings: &AdaptiveEngineProcessSettings,
        thresholds: BackgroundThresholds,
        now: Instant,
        usage_tenths: u16,
    ) -> bool {
        if settings.maximum_restraint_time_ms != 0
            && self.selected_since.is_some_and(|selected_since| {
                now.duration_since(selected_since)
                    >= Duration::from_millis(settings.maximum_restraint_time_ms)
            })
        {
            self.reset();
            return false;
        }
        let threshold = u16::from(thresholds.background.min(100)) * 10;
        if usage_tenths >= threshold {
            self.below_since = None;
            let hot_since = *self.hot_since.get_or_insert(now);
            return self.is_selected()
                || (now > hot_since
                    && now.duration_since(hot_since)
                        >= Duration::from_millis(settings.restraint_trigger_time_ms));
        }

        self.hot_since = None;
        let Some(selected_since) = self.selected_since else {
            return false;
        };
        let recovery_threshold = (u16::from(thresholds.recovery) * 10).min(threshold);
        if usage_tenths > recovery_threshold
            || now.duration_since(selected_since)
                < Duration::from_millis(settings.minimum_restraint_time_ms)
        {
            self.below_since = None;
            return true;
        }

        let below_since = *self.below_since.get_or_insert(now);
        if now.duration_since(below_since) < Duration::from_secs(settings.cpu_recovery_time_seconds)
        {
            return true;
        }
        self.reset();
        false
    }
}

/// Returns whether the current workload, processor masks and zone generation must be replaced.
pub(crate) fn refresh_allocation_settings(
    allocation_settings: &mut Option<AdaptiveEngineProcessSettings>,
    tracked_processes: &mut BTreeMap<u32, TrackedProcess>,
    settings: &AdaptiveEngineProcessSettings,
    foreground_changed: bool,
    previous_game: Option<GameWorkload>,
    game: Option<GameWorkload>,
) -> bool {
    let game_changed = previous_game != game;
    if let Some(previous) = allocation_settings.as_mut() {
        // The saved pair can be masked by Game or take over its exact effective values.
        if game.is_some()
            || previous_game.is_some_and(|active| active.thresholds == settings.into())
        {
            previous.background_app_cpu_threshold_percent =
                settings.background_app_cpu_threshold_percent;
            previous.cpu_recovery_threshold_percent = settings.cpu_recovery_threshold_percent;
        }
        let reset_restraint = previous.placement_only_restraint_enabled()
            != settings.placement_only_restraint_enabled()
            || previous.cpu_pressure_restraint_enabled != settings.cpu_pressure_restraint_enabled
            || previous.background_app_cpu_threshold_percent
                != settings.background_app_cpu_threshold_percent
            || previous.foreground_or_system_cpu_threshold_percent
                != settings.foreground_or_system_cpu_threshold_percent
            || previous.reaction_time_ms != settings.reaction_time_ms
            || previous.restraint_trigger_time_ms != settings.restraint_trigger_time_ms
            || previous.pause_restraint_when_idle != settings.pause_restraint_when_idle
            || previous.protect_non_normal_priority != settings.protect_non_normal_priority
            || previous.restraint_idle_timeout_seconds != settings.restraint_idle_timeout_seconds
            || previous.minimum_restraint_time_ms != settings.minimum_restraint_time_ms
            || previous.cpu_recovery_threshold_percent != settings.cpu_recovery_threshold_percent
            || previous.cpu_recovery_time_seconds != settings.cpu_recovery_time_seconds;
        if reset_restraint || game_changed || pressure_gate_changed(previous, settings) {
            for process in tracked_processes.values_mut() {
                let restraint = &mut process.pressure_restraint;
                if reset_restraint {
                    restraint.reset();
                } else {
                    // Recheck qualification while retaining the original verified hold deadline.
                    restraint.hot_since = None;
                    restraint.below_since = None;
                }
                if game_changed && !process.selected && !restraint.is_selected() {
                    // Either active owner needs a valid next delta for live revalidation.
                    process.previous_cpu_time = None;
                    process.last_usage_tenths = None;
                }
            }
        }
        // Restraint-only changes leave the chosen processor masks in place.
        previous.restraint_trigger_time_ms = settings.restraint_trigger_time_ms;
        previous.pause_restraint_when_idle = settings.pause_restraint_when_idle;
        previous.protect_focused_app = settings.protect_focused_app;
        previous.protect_focused_children = settings.protect_focused_children;
        previous.protect_non_normal_priority = settings.protect_non_normal_priority;
        previous.restraint_idle_timeout_seconds = settings.restraint_idle_timeout_seconds;
        previous.maximum_restraint_time_ms = settings.maximum_restraint_time_ms;
        previous.restraint_priority = settings.restraint_priority;
        if previous.pressure_thresholds() == settings.pressure_thresholds() {
            previous.foreground_cpu_threshold_percent = settings.foreground_cpu_threshold_percent;
        }
    }
    if allocation_settings.as_ref() == Some(settings) && !foreground_changed && !game_changed {
        return false;
    }
    *allocation_settings = Some(settings.clone());
    true
}

#[cfg(test)]
mod tests;

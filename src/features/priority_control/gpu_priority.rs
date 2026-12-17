//! Select a complete policy before any claim is released or applied.
use crate::{
    config::{GpuPrioritySettings, ProcessGpuPriority, ProcessGuardSettings},
    process_values::GpuPriorityPreservation,
    runtime::observations::{CycleObservations, ExecutableObservations},
};

use super::{
    reconciliation::{PriorityDetection, PriorityPause, PriorityScan},
    PriorityProcessTier,
};

mod restrictions;
pub(crate) use restrictions::RestrictedProcesses;

/// Process ID and creation time distinguish simultaneous instances and reused IDs.
pub(crate) type ProcessInstance = (u32, u64);

pub(crate) fn disabled_reason(
    settings: &GpuPrioritySettings,
    automation_enabled: bool,
) -> Option<&'static str> {
    if !automation_enabled {
        Some("automation disabled")
    } else if !settings.enabled {
        Some("GPU priority defaults disabled")
    } else {
        None
    }
}

pub(crate) fn scan<'a>(
    settings: &GpuPrioritySettings,
    process_guard: &'a ProcessGuardSettings,
    allow_cross_session_process_control: bool,
    foreground_process_id: Option<u32>,
    observations: &mut CycleObservations,
) -> Result<PriorityScan<'a>, PriorityPause> {
    PriorityScan::capture(
        observations,
        process_guard,
        allow_cross_session_process_control,
        foreground_process_id,
        PriorityDetection {
            custom_rules: settings.exclusions.iter().any(|rule| rule.enabled),
            foreground: settings.foreground_detection_enabled,
            visible_window: settings.visible_window_detection_enabled,
            foreground_differs: settings.foreground_priority != settings.background_priority,
            child_protection: settings.child_protection,
        },
    )
}

pub(crate) fn priority_policy(
    settings: &GpuPrioritySettings,
    path: &str,
    tier: PriorityProcessTier,
    allow_default: bool,
) -> Option<(ProcessGpuPriority, GpuPriorityPreservation)> {
    let priority = settings
        .override_for(
            path,
            tier == PriorityProcessTier::Foreground,
            tier == PriorityProcessTier::VisibleWindow,
            &ExecutableObservations,
        )
        .resolve(|| {
            allow_default.then(|| {
                tier.select(
                    settings.foreground_priority,
                    settings.visible_window_priority,
                    settings.background_priority,
                )
            })
        })?
        .priority()?;
    Some((priority, tier_preservation(settings, tier)))
}

fn tier_preservation(
    settings: &GpuPrioritySettings,
    tier: PriorityProcessTier,
) -> GpuPriorityPreservation {
    match tier {
        PriorityProcessTier::Foreground if settings.preserve_foreground_priority => {
            GpuPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::VisibleWindow if settings.preserve_visible_window_priority => {
            GpuPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::Background if settings.preserve_background_priority => {
            GpuPriorityPreservation::PreserveLower
        }
        _ => GpuPriorityPreservation::Exact,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn focus_visible_and_background_preservation_directions_are_explicit() {
        let mut settings = GpuPrioritySettings::default();
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::Foreground),
            GpuPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::VisibleWindow),
            GpuPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::Background),
            GpuPriorityPreservation::PreserveLower
        );
        settings.preserve_visible_window_priority = false;
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::VisibleWindow),
            GpuPriorityPreservation::Exact
        );
    }
}

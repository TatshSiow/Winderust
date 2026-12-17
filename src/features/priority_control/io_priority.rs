//! Select a complete policy before any claim is released or applied.
use crate::{
    config::{IoPrioritySettings, ProcessGuardSettings, ProcessIoPriority},
    process_values::IoPriorityPreservation,
    runtime::observations::{CycleObservations, ExecutableObservations},
};

use super::{
    reconciliation::{PriorityDetection, PriorityPause, PriorityScan},
    PriorityProcessTier,
};

pub(crate) fn disabled_reason(
    settings: &IoPrioritySettings,
    automation_enabled: bool,
) -> Option<&'static str> {
    if !automation_enabled {
        Some("automation disabled")
    } else if !settings.enabled {
        Some("I/O priority defaults disabled")
    } else {
        None
    }
}

pub(crate) fn scan<'a>(
    settings: &IoPrioritySettings,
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
    settings: &IoPrioritySettings,
    path: &str,
    tier: PriorityProcessTier,
    allow_default: bool,
) -> Option<(ProcessIoPriority, IoPriorityPreservation)> {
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
    settings: &IoPrioritySettings,
    tier: PriorityProcessTier,
) -> IoPriorityPreservation {
    match tier {
        PriorityProcessTier::Foreground if settings.preserve_foreground_priority => {
            IoPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::VisibleWindow if settings.preserve_visible_window_priority => {
            IoPriorityPreservation::PreserveHigher
        }
        PriorityProcessTier::Background if settings.preserve_background_priority => {
            IoPriorityPreservation::PreserveLower
        }
        _ => IoPriorityPreservation::Exact,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn focus_visible_and_background_preservation_directions_are_explicit() {
        let mut settings = IoPrioritySettings::default();
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::Foreground),
            IoPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::VisibleWindow),
            IoPriorityPreservation::PreserveHigher
        );
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::Background),
            IoPriorityPreservation::PreserveLower
        );
        settings.preserve_visible_window_priority = false;
        assert_eq!(
            tier_preservation(&settings, PriorityProcessTier::VisibleWindow),
            IoPriorityPreservation::Exact
        );
    }
}

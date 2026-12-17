//! Select a complete policy before any claim is released or applied.
use crate::{
    config::{DynamicPriorityBoostSettings, ProcessGuardSettings},
    process_values::DynamicPriorityBoostState,
    runtime::observations::{CycleObservations, ExecutableObservations},
};

use super::{
    reconciliation::{PriorityDetection, PriorityPause, PriorityScan},
    PriorityProcessTier,
};

pub(crate) fn disabled_reason(
    settings: &DynamicPriorityBoostSettings,
    automation_enabled: bool,
) -> Option<&'static str> {
    if !automation_enabled {
        Some("automation disabled")
    } else if !settings.enabled {
        Some("dynamic priority boost defaults disabled")
    } else {
        None
    }
}

pub(crate) fn scan<'a>(
    settings: &DynamicPriorityBoostSettings,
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
            foreground_differs: settings.foreground_boost != settings.background_boost,
            child_protection: settings.child_protection,
        },
    )
}

pub(crate) fn priority_policy(
    settings: &DynamicPriorityBoostSettings,
    path: &str,
    tier: PriorityProcessTier,
    allow_default: bool,
) -> Option<DynamicPriorityBoostState> {
    settings
        .override_for(
            path,
            tier == PriorityProcessTier::Foreground,
            tier == PriorityProcessTier::VisibleWindow,
            &ExecutableObservations,
        )
        .resolve(|| {
            allow_default.then(|| {
                tier.select(
                    settings.foreground_boost,
                    settings.visible_window_boost,
                    settings.background_boost,
                )
            })
        })?
        .disabled_flag()
        .map(DynamicPriorityBoostState::from_disabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProcessDynamicPriorityBoostSetting as Boost, ProcessExclusionRule};

    #[test]
    fn boost_selection_distinguishes_exclusions_from_ineligible_defaults() {
        use DynamicPriorityBoostState::{Disabled, Enabled};
        use PriorityProcessTier::{Background, Foreground, VisibleWindow};

        let explicit = r"C:\Apps\worker.exe";
        let ordinary = r"C:\Apps\other.exe";
        let settings = DynamicPriorityBoostSettings {
            enabled: true,
            foreground_boost: Boost::Enabled,
            visible_window_boost: Boost::Default,
            background_boost: Boost::Disabled,
            exclusions: vec![ProcessExclusionRule {
                enabled: true,
                selector: explicit.to_owned().into(),
                dynamic_priority_boost_foreground: Some(Boost::Disabled),
                dynamic_priority_boost_visible_window: Some(Boost::Enabled),
                ..Default::default()
            }],
            ..Default::default()
        };
        for (path, tier, defaults, expected) in [
            (ordinary, Foreground, true, Some(Enabled)),
            (ordinary, VisibleWindow, true, None),
            (ordinary, Background, true, Some(Disabled)),
            (ordinary, Background, false, None),
            (explicit, Foreground, false, Some(Disabled)),
            (explicit, VisibleWindow, false, Some(Enabled)),
            (explicit, Background, true, None),
        ] {
            assert_eq!(priority_policy(&settings, path, tier, defaults), expected);
        }
    }
}

//! Predict the selected settings draft, without consulting a live process or controller.
use super::SettingsEditor;
use crate::{
    config::AdaptiveGameProfile, features::cpu_control::adaptive_engine_process::game_thresholds,
};

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct GamePreview {
    pub(crate) base: (u8, u8),
    pub(crate) effective: (u8, u8),
    pub(crate) reason: &'static str,
}

pub(crate) fn game_preview(settings: &SettingsEditor, game: &AdaptiveGameProfile) -> GamePreview {
    let tuning = &settings.adaptive_engine_process;
    let base = (
        tuning.background_app_cpu_threshold_percent,
        tuning.cpu_recovery_threshold_percent,
    );
    let (effective, reason) = if !settings.global().general.enabled {
        (base, "adaptive_game.automation_off")
    } else if !settings.adaptive_engine.enabled {
        (base, "adaptive_game.engine_off")
    } else if !tuning.has_enabled_policies() {
        (base, "adaptive_game.no_policies")
    } else if !game.enabled {
        (base, "adaptive_game.profile_off")
    } else if let Some(pair) = game_thresholds(tuning, game) {
        (pair, "adaptive_game.conditional")
    } else {
        (base, "adaptive_game.same_pair")
    };
    GamePreview {
        base,
        effective,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{PowerSourceProfile, Settings};

    #[test]
    fn game_profile_preview_respects_the_selected_draft_and_runtime_gates() {
        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.adaptive_engine.enabled = true;
        let base = &mut settings.adaptive_engine_process;
        base.cpu_pressure_restraint_enabled = true;
        base.background_app_cpu_threshold_percent = 30;
        base.cpu_recovery_threshold_percent = 7;
        let mut profile = AdaptiveGameProfile {
            enabled: true,
            name: "Game".into(),
            executable_path: r"C:\Games\game.exe".into(),
            background_app_cpu_threshold_percent: 20,
            cpu_recovery_threshold_percent: 4,
        };
        let mut editor = SettingsEditor::with_settings(settings);
        let preview =
            |editor: &SettingsEditor, profile: &AdaptiveGameProfile, base, effective, reason| {
                assert_eq!(
                    game_preview(editor, profile),
                    GamePreview {
                        base,
                        effective,
                        reason
                    }
                );
            };
        preview(
            &editor,
            &profile,
            (30, 7),
            (20, 4),
            "adaptive_game.conditional",
        );
        assert!(!editor.has_unsaved_changes());
        editor.select_power_source(PowerSourceProfile::OnBattery);
        editor
            .adaptive_engine_process
            .background_app_cpu_threshold_percent = 20;
        editor
            .adaptive_engine_process
            .cpu_recovery_threshold_percent = 4;
        let inactive = |editor: &SettingsEditor, profile: &AdaptiveGameProfile, reason| {
            preview(editor, profile, (20, 4), (20, 4), reason);
        };
        inactive(&editor, &profile, "adaptive_game.same_pair");
        profile.background_app_cpu_threshold_percent = 15;
        preview(
            &editor,
            &profile,
            (20, 4),
            (15, 4),
            "adaptive_game.conditional",
        );
        profile.enabled = false;
        inactive(&editor, &profile, "adaptive_game.profile_off");
        profile.enabled = true;
        let base = &mut editor.adaptive_engine_process;
        base.cpu_pressure_restraint_enabled = false;
        base.limit_background_processors_enabled = false;
        base.dynamic_resource_zones_enabled = false;
        inactive(&editor, &profile, "adaptive_game.no_policies");
        editor.adaptive_engine.enabled = false;
        inactive(&editor, &profile, "adaptive_game.engine_off");
        editor.select_power_source(PowerSourceProfile::PluggedIn);
        editor.edit_global(|s| s.general.enabled = false);
        preview(
            &editor,
            &profile,
            (30, 7),
            (30, 7),
            "adaptive_game.automation_off",
        );
    }
}

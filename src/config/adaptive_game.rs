use super::{executable_validation::validate_path, ExecutableValidation, Settings};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// An explicit, source-local tuning pair, separate from Adaptive Engine presets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdaptiveGameProfile {
    #[serde(default)]
    pub enabled: bool,
    pub name: String,
    pub executable_path: String,
    pub background_app_cpu_threshold_percent: u8,
    pub cpu_recovery_threshold_percent: u8,
}

impl Settings {
    pub(crate) fn validate_adaptive_game_profiles(
        &self,
        identity: &impl ExecutableValidation,
    ) -> Result<(), String> {
        for (index, profile) in self.adaptive_game_profiles.iter().enumerate() {
            if profile.name.trim().is_empty() {
                return Err("A Game profile requires a name.".into());
            }
            if profile.background_app_cpu_threshold_percent > 100
                || !(1..profile.background_app_cpu_threshold_percent)
                    .contains(&profile.cpu_recovery_threshold_percent)
            {
                return Err("Game thresholds must be within 1–100%, with recovery below the background CPU threshold.".into());
            }
            let path = &profile.executable_path;
            validate_path(path)
                .map_err(|error| format!("Game profile '{}': {error}", profile.name))?;
            if !Path::new(path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            {
                return Err("A Game profile requires an exact .exe path.".into());
            }
            for previous in &self.adaptive_game_profiles[..index] {
                if identity.paths_equal(&previous.executable_path, path)? {
                    return Err(
                        "Only one Game profile per executable path and power source is allowed."
                            .into(),
                    );
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TestIdentity;

    #[test]
    fn game_profile_settings_are_opt_in_and_validated_on_both_sources() {
        let mut settings = Settings::default();
        assert!(!toml::to_string(&settings)
            .unwrap()
            .contains("adaptive_game_profiles"));
        let raw = r#"
            name = "Game"
            executable_path = 'C:\Games\遊戲.exe'
            background_app_cpu_threshold_percent = 100
            cpu_recovery_threshold_percent = 1
        "#;
        let profile: AdaptiveGameProfile = toml::from_str(raw).unwrap();
        assert!(!profile.enabled);
        assert!(toml::from_str::<AdaptiveGameProfile>(&format!("{raw}priority = 'high'")).is_err());
        assert!(toml::from_str::<AdaptiveGameProfile>(
            &raw.replace("cpu_recovery_threshold_percent = 1", "")
        )
        .is_err());
        settings.adaptive_game_profiles.push(profile.clone());
        settings.battery_profile_mut().adaptive_game_profiles[0].enabled = true;
        settings.validate(&TestIdentity).unwrap();
        assert_eq!(
            toml::from_str::<Settings>(&toml::to_string(&settings).unwrap()).unwrap(),
            settings
        );
        for (hot, recovery) in [(101, 1), (30, 0), (30, 30), (30, 31)] {
            let mut invalid = settings.clone();
            let game = &mut invalid.battery_profile_mut().adaptive_game_profiles[0];
            game.background_app_cpu_threshold_percent = hot;
            game.cpu_recovery_threshold_percent = recovery;
            assert!(invalid.validate(&TestIdentity).is_err());
        }
        for path in [
            "app.exe",
            r"C:\games\*.exe",
            r"C:\games\..\app.exe",
            r"C:\games\data.txt",
            "C:/GAMES/遊戲.EXE",
        ] {
            let mut invalid = settings.clone();
            invalid.adaptive_game_profiles.push(AdaptiveGameProfile {
                executable_path: path.to_owned(),
                ..profile.clone()
            });
            assert!(invalid.validate(&TestIdentity).is_err(), "{path}");
        }
    }
}

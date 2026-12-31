use super::{executable_validation::validate_path, ExecutableValidation, Settings};
use rust_i18n::t;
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

impl AdaptiveGameProfile {
    pub(crate) fn validate<'a>(
        &self,
        others: impl Iterator<Item = &'a Self>,
        identity: &impl ExecutableValidation,
    ) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err(t!("adaptive_game.name_required").into_owned());
        }
        if self.background_app_cpu_threshold_percent > 100
            || !(1..self.background_app_cpu_threshold_percent)
                .contains(&self.cpu_recovery_threshold_percent)
        {
            return Err(t!("adaptive_game.invalid_pair").into_owned());
        }
        let path = &self.executable_path;
        if validate_path(path).is_err()
            || !Path::new(path)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return Err(t!("adaptive_game.invalid_path").into_owned());
        }
        for other in others {
            if identity.paths_equal(&other.executable_path, path)? {
                return Err(t!("adaptive_game.duplicate").into_owned());
            }
        }
        Ok(())
    }
}

impl Settings {
    pub(crate) fn validate_adaptive_game_profiles(
        &self,
        identity: &impl ExecutableValidation,
    ) -> Result<(), String> {
        for (index, profile) in self.adaptive_game_profiles.iter().enumerate() {
            profile.validate(self.adaptive_game_profiles[..index].iter(), identity)?;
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

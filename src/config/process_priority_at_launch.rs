use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{
    executable_validation::validate_path, normalize_path_slashes, ExecutableIdentity,
    ExecutableValidation, ProcessIoPrioritySetting, ProcessMemoryPrioritySetting,
    ProcessPrioritySetting, Settings,
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessPriorityAtLaunchSettings {
    pub rules: Vec<ProcessPriorityAtLaunchRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessPriorityAtLaunchRule {
    pub executable_path: String,
    pub enabled: bool,
    pub priority: Option<ProcessPrioritySetting>,
    pub io_priority: Option<ProcessIoPrioritySetting>,
    pub memory_priority: Option<ProcessMemoryPrioritySetting>,
}

impl ProcessPriorityAtLaunchRule {
    pub(crate) fn matches_path(&self, path: &str, identity: &impl ExecutableIdentity) -> bool {
        self.try_matches_path(path, identity) == Some(true)
    }

    fn try_matches_path(&self, path: &str, identity: &impl ExecutableIdentity) -> Option<bool> {
        identity.try_same_name(
            &normalize_path_slashes(&self.executable_path),
            &normalize_path_slashes(path),
        )
    }

    pub(crate) fn valid_path(value: &str) -> bool {
        Path::new(value)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            && validate_path(value).is_ok()
    }

    pub(crate) fn supports_priority(priority: ProcessPrioritySetting) -> bool {
        use ProcessPrioritySetting::*;
        matches!(priority, Idle | BelowNormal | Normal | AboveNormal | High)
    }

    pub(crate) fn supports_io_priority(priority: ProcessIoPrioritySetting) -> bool {
        use ProcessIoPrioritySetting::*;
        matches!(priority, VeryLow | Low | Normal)
    }

    pub(crate) fn supports_memory_priority(priority: ProcessMemoryPrioritySetting) -> bool {
        use ProcessMemoryPrioritySetting::*;
        matches!(priority, VeryLow | Low | Medium | BelowNormal | Normal)
    }

    fn valid_priorities(&self) -> bool {
        (self.priority.is_some() || self.io_priority.is_some() || self.memory_priority.is_some())
            && self.priority.is_none_or(Self::supports_priority)
            && self.io_priority.is_none_or(Self::supports_io_priority)
            && self
                .memory_priority
                .is_none_or(Self::supports_memory_priority)
    }

    fn applies_to_path(&self, settings: &Settings) -> bool {
        self.enabled
            && settings.general.allow_cross_session_process_control
            && !settings
                .advanced
                .process_guard
                .excludes(&self.executable_path)
    }

    pub(crate) fn permitted_priority(&self, settings: &Settings) -> Option<ProcessPrioritySetting> {
        self.priority.filter(|priority| {
            Self::supports_priority(*priority)
                && (*priority != ProcessPrioritySetting::High
                    || settings.advanced.expose_all_priority_values)
                && self.applies_to_path(settings)
        })
    }

    pub(crate) fn permitted_io_priority(
        &self,
        settings: &Settings,
    ) -> Option<ProcessIoPrioritySetting> {
        self.io_priority.filter(|priority| {
            Self::supports_io_priority(*priority) && self.applies_to_path(settings)
        })
    }

    pub(crate) fn permitted_memory_priority(
        &self,
        settings: &Settings,
    ) -> Option<ProcessMemoryPrioritySetting> {
        self.memory_priority.filter(|priority| {
            Self::supports_memory_priority(*priority) && self.applies_to_path(settings)
        })
    }

    pub(crate) fn is_permitted(&self, settings: &Settings) -> bool {
        self.permitted_priority(settings).is_some()
            || self.permitted_io_priority(settings).is_some()
            || self.permitted_memory_priority(settings).is_some()
    }
}

impl ProcessPriorityAtLaunchSettings {
    pub(crate) fn contains_path(&self, path: &str, identity: &impl ExecutableIdentity) -> bool {
        self.rules
            .iter()
            .any(|rule| rule.matches_path(path, identity))
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub(crate) fn validate(&self, identity: &impl ExecutableValidation) -> Result<(), String> {
        if self.is_empty() {
            return Ok(());
        }
        let own_executable = identity.own_executable()?;
        for (index, rule) in self.rules.iter().enumerate() {
            if !ProcessPriorityAtLaunchRule::valid_path(&rule.executable_path)
                || !rule.valid_priorities()
            {
                return Err(rust_i18n::t!(
                    "process_priority.at_launch_invalid",
                    path = &rule.executable_path
                )
                .into_owned());
            }
            let unavailable = || {
                rust_i18n::t!(
                    "process_priority.at_launch_identity_unavailable",
                    path = &rule.executable_path
                )
                .into_owned()
            };
            if identity
                .try_same_path(Path::new(&rule.executable_path), &own_executable)
                .ok_or_else(unavailable)?
            {
                return Err(rust_i18n::t!("process_priority.at_launch_self").into_owned());
            }
            for other in &self.rules[..index] {
                if other
                    .try_matches_path(&rule.executable_path, identity)
                    .ok_or_else(unavailable)?
                {
                    return Err(rust_i18n::t!(
                        "process_priority.at_launch_duplicate",
                        path = &rule.executable_path
                    )
                    .into_owned());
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
    fn at_launch_requires_unique_exact_paths_and_verified_classes() {
        let rule = ProcessPriorityAtLaunchRule {
            executable_path: r"C:\App\測試.exe".into(),
            priority: Some(ProcessPrioritySetting::Normal),
            io_priority: None,
            memory_priority: None,
            enabled: true,
        };
        let mut config = ProcessPriorityAtLaunchSettings {
            rules: vec![rule.clone()],
        };
        assert!(config.validate(&TestIdentity).is_ok());
        for invalid in [
            "*.exe",
            "example.exe",
            r"C:\Apps\..\app.exe",
            r"C:\Apps\NUL.exe",
            r"C:\Apps\app.dll",
        ] {
            assert!(!ProcessPriorityAtLaunchRule::valid_path(invalid));
        }
        for unsupported in [
            ProcessPrioritySetting::Default,
            ProcessPrioritySetting::Realtime,
        ] {
            config.rules[0].priority = Some(unsupported);
            assert!(config.validate(&TestIdentity).is_err());
        }
        config.rules[0].priority = None;
        assert!(config.validate(&TestIdentity).is_err());
        for unsupported in [
            ProcessIoPrioritySetting::Default,
            ProcessIoPrioritySetting::High,
            ProcessIoPrioritySetting::Critical,
        ] {
            config.rules[0].io_priority = Some(unsupported);
            assert!(config.validate(&TestIdentity).is_err());
        }
        config.rules[0].io_priority = Some(ProcessIoPrioritySetting::Low);
        assert!(config.validate(&TestIdentity).is_ok());
        config.rules[0].memory_priority = Some(ProcessMemoryPrioritySetting::Default);
        assert!(config.validate(&TestIdentity).is_err());
        config.rules[0] = rule.clone();
        config.rules.push(ProcessPriorityAtLaunchRule {
            executable_path: "c:/app/測試.EXE".into(),
            ..rule
        });
        assert!(config.validate(&TestIdentity).is_err());
        config.rules[1].executable_path = r"C:\Other\測試.exe".into();
        assert!(config.validate(&TestIdentity).is_ok());
    }

    #[test]
    fn at_launch_is_global_and_high_respects_saved_permissions() {
        let mut settings = Settings::default();
        let rule = ProcessPriorityAtLaunchRule {
            executable_path: r"C:\Apps\music.exe".into(),
            priority: Some(ProcessPrioritySetting::High),
            io_priority: None,
            memory_priority: None,
            enabled: true,
        };
        assert!(!rule.is_permitted(&settings));
        settings.advanced.expose_all_priority_values = true;
        assert!(rule.is_permitted(&settings));
        settings.general.allow_cross_session_process_control = false;
        assert!(!rule.is_permitted(&settings));
        settings.process_priority_at_launch.rules.push(rule);
        settings.battery_profile_mut();
        settings.sync_shared_settings_to_battery();
        let saved = toml::to_string(&settings).unwrap();
        assert_eq!(saved.matches("music.exe").count(), 1);
        assert_eq!(toml::from_str::<Settings>(&saved).unwrap(), settings);
    }

    #[test]
    fn launch_fields_are_optional_in_portable_settings() {
        let cpu_only = r#"
            executable_path = 'C:\Music\player.exe'
            enabled = true
            priority = "above_normal"
        "#;
        let mut rule: ProcessPriorityAtLaunchRule = toml::from_str(cpu_only).unwrap();
        assert_eq!(rule.priority, Some(ProcessPrioritySetting::AboveNormal));
        assert_eq!(rule.io_priority, None);
        assert_eq!(rule.memory_priority, None);
        rule.priority = None;
        rule.io_priority = Some(ProcessIoPrioritySetting::VeryLow);
        rule.memory_priority = Some(ProcessMemoryPrioritySetting::Low);
        let saved = toml::to_string(&rule).unwrap();
        assert!(!saved.lines().any(|line| line.starts_with("priority =")));
        assert_eq!(
            toml::from_str::<ProcessPriorityAtLaunchRule>(&saved).unwrap(),
            rule
        );
    }
}

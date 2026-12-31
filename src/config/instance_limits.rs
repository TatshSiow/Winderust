use serde::{Deserialize, Serialize};

use super::{executable_validation::validate_path, ExecutableSelector, ExecutableValidation};
use crate::process_values::instance_limits::{DEFAULT_PREVIEW_SECONDS, MAX_PREVIEW_SECONDS};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceLimitsSettings {
    pub enabled: bool,
    #[serde(default = "default_notify")]
    pub notify: bool,
    pub rules: Vec<InstanceLimitsRule>,
}

fn default_notify() -> bool {
    true
}

fn default_preview_grace_seconds() -> u64 {
    DEFAULT_PREVIEW_SECONDS
}

impl Default for InstanceLimitsSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            notify: true,
            rules: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceLimitsRule {
    pub enabled: bool,
    #[serde(default = "default_notify")]
    pub notify: bool,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    pub max_instances: u32,
    #[serde(default = "default_preview_grace_seconds")]
    pub preview_grace_seconds: u64,
}

impl InstanceLimitsRule {
    #[cfg(test)]
    pub fn new(executable_path: String) -> Self {
        Self::with_selector(executable_path.into())
    }

    pub fn with_selector(selector: ExecutableSelector) -> Self {
        Self {
            enabled: true,
            notify: default_notify(),
            selector,
            max_instances: 1,
            preview_grace_seconds: DEFAULT_PREVIEW_SECONDS,
        }
    }

    pub(crate) fn same_monitor(&self, other: &Self) -> bool {
        // Notification preferences and preview grace do not change the monitored incident.
        self.enabled == other.enabled
            && self.selector == other.selector
            && self.max_instances == other.max_instances
    }

    pub(crate) fn same_target(
        &self,
        other: &ExecutableSelector,
        identity: &impl ExecutableValidation,
    ) -> Result<bool, String> {
        match (self.selector.exact_path(), other.exact_path()) {
            (Some(path), Some(other)) => identity.paths_equal(path, other),
            _ => Ok(self.selector.same_target(other, identity)),
        }
    }

    pub(crate) fn validate(&self, identity: &impl ExecutableValidation) -> Result<(), String> {
        if self.max_instances == 0 {
            return Err("Instance Limits requires a maximum of at least one instance.".into());
        }
        if !(1..=MAX_PREVIEW_SECONDS).contains(&self.preview_grace_seconds) {
            return Err(format!(
                "Instance Limits preview grace must be between 1 and {MAX_PREVIEW_SECONDS} seconds."
            ));
        }
        let Some(path) = self.selector.exact_path() else {
            if matches!(&self.selector, ExecutableSelector::ExactName { executable_name } if executable_name.eq_ignore_ascii_case("winderust.exe"))
            {
                return Err("Instance Limits cannot monitor Winderust itself.".into());
            }
            return Ok(());
        };
        validate_path(path)?;
        let name = path.rsplit(['\\', '/']).next().unwrap_or_default();
        if name.eq_ignore_ascii_case("winderust.exe") {
            return Err("Instance Limits cannot monitor Winderust itself.".into());
        }
        let own_path = identity
            .own_executable()
            .map_err(|error| format!("Cannot verify Winderust's executable path: {error}"))?;
        let own_path = own_path
            .to_str()
            .ok_or("Winderust's executable path contains unsupported Unicode.")?;
        if identity.paths_equal(path, own_path)? {
            return Err("Instance Limits cannot monitor Winderust itself.".into());
        }
        Ok(())
    }
}

impl InstanceLimitsSettings {
    pub(crate) fn validate(&self, identity: &impl ExecutableValidation) -> Result<(), String> {
        for (index, rule) in self.rules.iter().enumerate() {
            rule.validate(identity)?;
            for previous in &self.rules[..index] {
                if rule.same_target(&previous.selector, identity)? {
                    return Err(
                        "Instance Limits permits only one rule per executable target.".into(),
                    );
                }
            }
        }
        Ok(())
    }

    pub fn notifications_required(&self) -> bool {
        self.enabled && self.notify && self.rules.iter().any(|rule| rule.enabled && rule.notify)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TestIdentity;

    #[test]
    fn preview_grace_defaults_and_validates_imported_rules_even_while_disabled() {
        let rule: InstanceLimitsRule =
            toml::from_str("enabled = false\nexecutable_name = 'app.exe'\nmax_instances = 1")
                .unwrap();
        assert_eq!(rule.preview_grace_seconds, 10);
        assert_eq!(
            InstanceLimitsRule::with_selector(rule.selector.clone()).preview_grace_seconds,
            rule.preview_grace_seconds
        );

        let mut settings = crate::config::Settings::default();
        settings.instance_limits.rules.push(rule);
        for (seconds, valid) in [
            (0, false),
            (1, true),
            (MAX_PREVIEW_SECONDS, true),
            (MAX_PREVIEW_SECONDS + 1, false),
        ] {
            settings.instance_limits.rules[0].preview_grace_seconds = seconds;
            let imported: crate::config::Settings =
                toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
            assert_eq!(imported.instance_limits, settings.instance_limits);
            assert_eq!(imported.validate(&TestIdentity).is_ok(), valid, "{seconds}");
        }
    }

    #[test]
    fn rules_round_trip_and_reject_invalid_limits_paths_duplicates_and_self() {
        let rule = InstanceLimitsRule::new(r"C:\Apps\app.exe".into());
        let settings = InstanceLimitsSettings {
            enabled: true,
            rules: vec![rule.clone()],
            ..Default::default()
        };
        assert_eq!(
            toml::from_str::<InstanceLimitsSettings>(&toml::to_string(&settings).unwrap()).unwrap(),
            settings
        );
        assert!(settings.validate(&TestIdentity).is_ok());
        let mut invalid = rule.clone();
        invalid.max_instances = 0;
        assert!(invalid.validate(&TestIdentity).is_err());
        for path in [
            "relative.exe",
            r"C:\Apps\..\app.exe",
            r"C:\Apps\winderust.exe",
        ] {
            assert!(
                InstanceLimitsRule::new(path.into())
                    .validate(&TestIdentity)
                    .is_err(),
                "{path}"
            );
        }
        assert!(InstanceLimitsRule::new(r"C:\Windows\csrss.exe".into())
            .validate(&TestIdentity)
            .is_ok());
        let duplicate = InstanceLimitsRule::new("c:/apps/APP.exe".into());
        assert!(InstanceLimitsSettings {
            rules: vec![rule, duplicate],
            ..Default::default()
        }
        .validate(&TestIdentity)
        .is_err());
        let overflow =
            "enabled = true\nexecutable_path = 'C:\\Apps\\app.exe'\nmax_instances = 4294967296";
        assert!(toml::from_str::<InstanceLimitsRule>(overflow).is_err());
    }

    #[test]
    fn rule_notifications_default_on_and_require_an_enabled_opted_in_rule() {
        let rule = toml::from_str::<InstanceLimitsRule>(
            "enabled = true\nexecutable_path = 'C:\\Apps\\app.exe'\nmax_instances = 1",
        )
        .unwrap();
        assert!(rule.notify);
        let mut settings = InstanceLimitsSettings {
            enabled: true,
            rules: vec![rule],
            ..Default::default()
        };
        assert!(settings.notifications_required());
        settings.rules[0].notify = false;
        assert!(!settings.notifications_required());
        assert_eq!(
            toml::from_str::<InstanceLimitsSettings>(&toml::to_string(&settings).unwrap()).unwrap(),
            settings
        );
        settings.rules[0].notify = true;
        settings.rules[0].enabled = false;
        assert!(!settings.notifications_required());
        settings.rules[0].enabled = true;
        settings.notify = false;
        assert!(!settings.notifications_required());
    }

    #[test]
    fn settings_are_shared_across_power_sources_and_validate_the_shared_limit() {
        let mut settings = crate::config::Settings::default();
        settings
            .instance_limits
            .rules
            .push(InstanceLimitsRule::new(r"C:\Apps\app.exe".into()));
        settings.battery_profile_mut();
        settings.instance_limits.enabled = true;
        settings.sync_shared_settings_to_battery();
        assert_eq!(
            settings.instance_limits,
            settings.battery_profile().instance_limits
        );
        settings.battery_profile_mut().instance_limits.rules[0].max_instances = 0;
        assert!(settings.validate_instance_limits(&TestIdentity).is_ok());
        settings.instance_limits.rules[0].max_instances = 0;
        assert!(settings.validate_instance_limits(&TestIdentity).is_err());
    }
}

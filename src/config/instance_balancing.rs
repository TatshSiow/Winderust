use serde::{Deserialize, Serialize};

use super::{ExecutableNamePattern, ExecutableSelector};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceBalancingSettings {
    pub enabled: bool,
    pub rules: Vec<InstanceBalancingRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "InstanceBalancingRuleFields")]
pub struct InstanceBalancingRule {
    pub enabled: bool,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstanceBalancingRuleFields {
    enabled: bool,
    executable_path: Option<String>,
    executable_name: Option<String>,
    executable_name_pattern: Option<ExecutableNamePattern>,
}

impl TryFrom<InstanceBalancingRuleFields> for InstanceBalancingRule {
    type Error = &'static str;

    fn try_from(fields: InstanceBalancingRuleFields) -> Result<Self, Self::Error> {
        use ExecutableSelector::{ExactName, ExactPath, NamePattern};
        let selector = match (
            fields.executable_path,
            fields.executable_name,
            fields.executable_name_pattern,
        ) {
            (Some(executable_path), None, None) => ExactPath { executable_path },
            (None, Some(executable_name), None) => ExactName { executable_name },
            (None, None, Some(executable_name_pattern)) => NamePattern {
                executable_name_pattern,
            },
            _ => return Err("Specify exactly one executable path, name, or name pattern."),
        };
        Ok(Self {
            enabled: fields.enabled,
            selector,
        })
    }
}

impl InstanceBalancingRule {
    pub(crate) fn same_target(&self, target: &ExecutableSelector) -> Result<bool, String> {
        match (self.selector.exact_path(), target.exact_path()) {
            (Some(left), Some(right)) => crate::control::instance_limits::paths_equal(left, right),
            _ => Ok(self.selector.same_target(target)),
        }
    }
}

impl InstanceBalancingSettings {
    pub fn validate(&self) -> Result<(), String> {
        use crate::control::instance_limits::validate_path;

        for (index, rule) in self.rules.iter().enumerate() {
            if let Some(path) = rule.selector.exact_path() {
                validate_path(path)
                    .map_err(|reason| format!("Instance Balancing rule: {reason}"))?;
            } else if !rule.selector.is_configured() {
                return Err(
                    "Instance Balancing requires a valid executable name or pattern.".into(),
                );
            }
            for previous in &self.rules[..index] {
                if previous.same_target(&rule.selector)? {
                    return Err(
                        "Instance Balancing permits only one rule per executable target.".into(),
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

    #[test]
    fn rules_round_trip_and_reject_unsupported_paths_and_unknown_fields() {
        let settings = InstanceBalancingSettings {
            enabled: true,
            rules: vec![InstanceBalancingRule {
                enabled: true,
                selector: r"C:\Apps\app.exe".into(),
            }],
        };
        assert!(settings.validate().is_ok());
        assert_eq!(
            toml::from_str::<InstanceBalancingSettings>(&toml::to_string(&settings).unwrap())
                .unwrap(),
            settings
        );
        for path in [
            "",
            "relative.exe",
            r"C:app.exe",
            r"C:\Apps\..\app.exe",
            r"\\?\C:\Apps\app.exe",
            "C:\\Apps\\app.exe\0",
        ] {
            let mut invalid = settings.clone();
            invalid.rules[0].enabled = false;
            invalid.rules[0].selector = path.into();
            assert!(invalid.validate().is_err(), "{path:?}");
        }
        let raw = toml::to_string(&settings).unwrap();
        assert!(
            toml::from_str::<InstanceBalancingSettings>(&format!("extra = true\n{raw}")).is_err()
        );
        assert!(
            toml::from_str::<InstanceBalancingSettings>(&format!("{raw}\nextra = true")).is_err()
        );
    }

    #[test]
    fn equivalent_unicode_paths_conflict_even_when_a_rule_or_feature_is_disabled() {
        let mut settings = InstanceBalancingSettings {
            enabled: false,
            rules: vec![
                InstanceBalancingRule {
                    enabled: true,
                    selector: "C:/Apps/\u{00e9}\u{6d4b}\u{8bd5}.exe".into(),
                },
                InstanceBalancingRule {
                    enabled: false,
                    selector: "c:\\apps\\\u{00c9}\u{6d4b}\u{8bd5}.EXE".into(),
                },
            ],
        };
        assert!(settings.validate().is_err());
        settings.rules[1].selector = r"C:\Other\app.exe".into();
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn settings_default_off_and_share_rules_across_power_sources() {
        let mut settings = crate::config::Settings::default();
        assert!(!settings.instance_balancing.enabled);
        assert!(settings.instance_balancing.rules.is_empty());
        settings.battery_profile_mut();
        settings.instance_balancing = InstanceBalancingSettings {
            enabled: true,
            rules: vec![InstanceBalancingRule {
                enabled: true,
                selector: r"C:\Apps\app.exe".into(),
            }],
        };
        settings.sync_shared_settings_to_battery();
        assert_eq!(
            settings.instance_balancing,
            settings.battery_profile().instance_balancing
        );
        assert_eq!(
            toml::from_str::<crate::config::Settings>(&toml::to_string(&settings).unwrap())
                .unwrap(),
            settings
        );
        assert!(settings.validate().is_ok());
        settings.battery_profile_mut().instance_balancing.rules[0].selector = "relative.exe".into();
        assert!(settings.validate().is_err());
    }
}

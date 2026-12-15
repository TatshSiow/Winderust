use crate::config::ExecutableIdentity;
use std::{collections::BTreeSet, path::Path};

use serde::{Deserialize, Serialize};

use super::ExecutableSelector;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeepRunningSettings {
    pub enabled: bool,
    pub rules: Vec<KeepRunningRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeepRunningRule {
    pub enabled: bool,
    #[serde(default)]
    pub notify: bool,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_path: Option<String>,
    #[serde(default)]
    pub arguments: String,
}

impl KeepRunningRule {
    #[cfg(test)]
    pub fn new(executable_path: String) -> Self {
        Self::with_selector(executable_path.into())
    }

    pub fn with_selector(selector: ExecutableSelector) -> Self {
        Self {
            enabled: true,
            notify: false,
            selector,
            launch_path: None,
            arguments: String::new(),
        }
    }

    pub fn launch_executable(&self) -> &str {
        self.selector
            .exact_path()
            .or(self.launch_path.as_deref())
            .unwrap_or_default()
    }

    pub(crate) fn same_policy(&self, other: &Self) -> bool {
        self.enabled == other.enabled && self.same_launch_command(other)
    }

    pub(crate) fn same_launch_command(&self, other: &Self) -> bool {
        self.selector == other.selector
            && self.launch_path == other.launch_path
            && self.arguments == other.arguments
    }

    pub(crate) fn validate(&self, identity: &impl ExecutableIdentity) -> Result<(), String> {
        let executable = self.launch_executable();
        if !Path::new(executable).is_absolute()
            || executable.contains(['\0', '"'])
            || executable.trim() != executable
            || self.arguments.contains('\0')
        {
            return Err("Keep Running requires an absolute executable path without quotes or NUL characters, and arguments without NUL characters.".into());
        }
        if !self.selector.is_configured()
            || (self.selector.exact_path().is_some() && self.launch_path.is_some())
            || !self.selector.matches_path(Path::new(executable), identity)
        {
            return Err(
                "Keep Running requires a launch path matching the executable name rule.".into(),
            );
        }
        // Quoted executable, optional separating space, literal argument tail, and terminating NUL.
        let command_line_units = executable.encode_utf16().count()
            + 3
            + usize::from(!self.arguments.is_empty())
            + self.arguments.encode_utf16().count();
        if command_line_units > 32_767 {
            return Err("Keep Running command lines must fit within 32767 UTF-16 code units, including the terminating NUL.".into());
        }
        Ok(())
    }
}

impl KeepRunningSettings {
    pub(crate) fn notifications_required(&self) -> bool {
        self.enabled && self.rules.iter().any(|rule| rule.enabled && rule.notify)
    }

    pub(crate) fn validate(&self, identity: &impl ExecutableIdentity) -> Result<(), String> {
        let mut paths = BTreeSet::new();
        for (index, rule) in self.rules.iter().enumerate() {
            rule.validate(identity)?;
            let key = crate::config::executable_path_key(Path::new(rule.launch_executable()))
                .to_ascii_lowercase();
            if self.rules[..index]
                .iter()
                .any(|other| other.selector.same_target(&rule.selector, identity))
            {
                return Err("Keep Running permits only one rule per executable target.".into());
            }
            if !paths.insert(key) {
                return Err("Keep Running permits only one rule per executable path.".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_fields_round_trip_and_reject_invalid_paths_and_duplicate_rules() {
        let mut rule = KeepRunningRule::new(r"C:\Apps\app.exe".into());
        rule.arguments = r#"--document "C:\Documents\example.txt""#.into();
        assert!(rule.validate(&crate::config::TestIdentity).is_ok());
        let settings = KeepRunningSettings {
            enabled: true,
            rules: vec![rule.clone()],
        };
        assert_eq!(
            toml::from_str::<KeepRunningSettings>(&toml::to_string(&settings).unwrap()).unwrap(),
            settings
        );
        for invalid in [
            "relative.exe",
            "C:\\Apps\\app.exe\0",
            "C:\\Apps\\app.exe\"",
            " C:\\Apps\\app.exe",
        ] {
            let mut invalid_rule = rule.clone();
            invalid_rule.selector = invalid.into();
            assert!(invalid_rule.validate(&crate::config::TestIdentity).is_err());
        }
        let mut duplicate = rule.clone();
        duplicate.selector = "c:/apps/APP.exe".into();
        assert!(KeepRunningSettings {
            rules: vec![rule, duplicate],
            ..Default::default()
        }
        .validate(&crate::config::TestIdentity)
        .is_err());
    }

    #[test]
    fn name_rules_require_a_concrete_launch_path_that_matches() {
        let selector = ExecutableSelector::from_name("worker*.exe").unwrap();
        let mut rule = KeepRunningRule::with_selector(selector);
        assert!(rule.validate(&crate::config::TestIdentity).is_err());
        rule.launch_path = Some(r"C:\Apps\unrelated.exe".into());
        assert!(rule.validate(&crate::config::TestIdentity).is_err());
        rule.launch_path = Some(r"C:\Apps\WorkerTool.exe".into());
        rule.arguments = "--resume".into();
        assert!(rule.validate(&crate::config::TestIdentity).is_ok());
        let raw = toml::to_string(&rule).unwrap();
        assert!(raw.contains("executable_name_pattern = \"worker*.exe\""));
        assert!(raw.contains("launch_path = "));
        assert_eq!(toml::from_str::<KeepRunningRule>(&raw).unwrap(), rule);

        let exact = KeepRunningRule::new(r"C:\Apps\WorkerTool.exe".into());
        assert_eq!(exact.launch_executable(), rule.launch_executable());
        let settings = KeepRunningSettings {
            rules: vec![rule, exact],
            ..Default::default()
        };
        assert!(settings.validate(&crate::config::TestIdentity).is_err());
    }

    #[test]
    fn command_line_limit_counts_utf16_and_the_quoted_prefix() {
        let mut rule = KeepRunningRule::new(r"C:\Apps\app.exe".into());
        let prefix = rule.launch_executable().encode_utf16().count() + 4;
        rule.arguments = "x".repeat(32_767 - prefix);
        assert!(rule.validate(&crate::config::TestIdentity).is_ok());
        rule.arguments.push('x');
        assert!(rule.validate(&crate::config::TestIdentity).is_err());
        rule.arguments = "\u{1f600}".repeat((32_767 - prefix) / 2 + 1);
        assert!(rule.validate(&crate::config::TestIdentity).is_err());
        rule.arguments = "--value\0hidden".into();
        assert!(rule.validate(&crate::config::TestIdentity).is_err());
    }
}

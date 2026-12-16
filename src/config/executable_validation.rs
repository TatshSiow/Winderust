use std::path::PathBuf;

use super::ExecutableIdentity;

/// Exact Instance Limits and Instance Balancing paths use a fallible ordinal
/// comparison. At launch uses ordinary executable identity for its self check.
pub(crate) trait ExecutableValidation: ExecutableIdentity {
    fn own_executable(&self) -> Result<PathBuf, String>;
    fn paths_equal(&self, left: &str, right: &str) -> Result<bool, String>;
}

pub(crate) fn usable_basename(value: &[u16], terminated: bool) -> bool {
    terminated
        && !value.is_empty()
        && value.len() < 259
        && char::decode_utf16(value.iter().copied()).all(|unit| unit.is_ok())
        && !value.iter().any(|value| {
            *value < 32
                || b"\\/:\"<>|?*"
                    .iter()
                    .any(|invalid| *value == u16::from(*invalid))
        })
        && !value
            .last()
            .is_some_and(|value| [u16::from(b'.'), u16::from(b' ')].contains(value))
}

pub(crate) fn normalized_path(path: &str) -> Result<Vec<u16>, String> {
    let path = path.replace('/', "\\");
    let value = path.encode_utf16().collect::<Vec<_>>();
    let drive = value.len() >= 3
        && value[0] <= 127
        && (value[0] as u8).is_ascii_alphabetic()
        && value[1..3] == [u16::from(b':'), u16::from(b'\\')];
    let unc = path.starts_with("\\\\");
    if value.len() > 32_767
        || (!drive && !unc)
        || path.starts_with("\\\\?\\")
        || path.starts_with("\\\\.\\")
    {
        return Err("A normal absolute drive or UNC executable path is required; device and extended paths are unsupported.".into());
    }
    let components = value[if drive { 3 } else { 2 }..]
        .split(|value| *value == u16::from(b'\\'))
        .collect::<Vec<_>>();
    if components.len() < if drive { 1 } else { 3 }
        || components.iter().any(|value| {
            !usable_basename(value, true)
                || value.len() > 255
                || String::from_utf16(value).is_ok_and(|name| reserved_component(&name))
        })
    {
        return Err("Executable paths require complete names without dot segments, control characters, trailing dots or spaces.".into());
    }
    Ok(value)
}

fn reserved_component(name: &str) -> bool {
    let name = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    matches!(
        name.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        name.strip_prefix(prefix).is_some_and(|number| {
            matches!(
                number,
                "1" | "2"
                    | "3"
                    | "4"
                    | "5"
                    | "6"
                    | "7"
                    | "8"
                    | "9"
                    | "\u{00b9}"
                    | "\u{00b2}"
                    | "\u{00b3}"
            )
        })
    })
}

pub(crate) fn validate_path(path: &str) -> Result<(), String> {
    normalized_path(path).map(|_| ())
}

#[cfg(test)]
impl ExecutableValidation for super::TestIdentity {
    fn own_executable(&self) -> Result<PathBuf, String> {
        Ok(PathBuf::from(r"C:\Winderust\Winderust.exe"))
    }

    fn paths_equal(&self, left: &str, right: &str) -> Result<bool, String> {
        normalized_path(left)?;
        normalized_path(right)?;
        Ok(self.same_name(
            &super::normalize_path_slashes(left),
            &super::normalize_path_slashes(right),
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, path::Path};

    use super::*;
    use crate::config::{
        ExecutableSelector, InstanceBalancingRule, InstanceBalancingSettings, InstanceLimitsRule,
        InstanceLimitsSettings, ProcessPriorityAtLaunchRule, ProcessPriorityAtLaunchSettings,
        ProcessPrioritySetting, TestIdentity,
    };

    const OWN: &str = r"C:\Apps\renamed.exe";

    #[derive(Default)]
    struct Probe {
        reads: Cell<usize>,
        unavailable: bool,
        uncertain_self: bool,
        uncertain_duplicate: bool,
    }

    impl ExecutableIdentity for Probe {
        fn try_same_name(&self, left: &str, right: &str) -> Option<bool> {
            if self.uncertain_duplicate {
                None
            } else {
                TestIdentity.try_same_name(left, right)
            }
        }

        fn try_same_path(&self, left: &Path, right: &Path) -> Option<bool> {
            assert_eq!(right, Path::new(OWN));
            (!self.uncertain_self).then_some(left == right)
        }
    }

    impl ExecutableValidation for Probe {
        fn own_executable(&self) -> Result<PathBuf, String> {
            self.reads.set(self.reads.get() + 1);
            if self.unavailable {
                Err("unavailable".into())
            } else {
                Ok(OWN.into())
            }
        }

        fn paths_equal(&self, left: &str, right: &str) -> Result<bool, String> {
            if right == OWN {
                Ok(left == right)
            } else {
                Err("comparison unavailable".into())
            }
        }
    }

    #[test]
    fn instance_rules_only_read_self_for_valid_exact_limits_and_propagate_comparison_errors() {
        let probe = Probe {
            unavailable: true,
            ..Default::default()
        };
        let named =
            InstanceLimitsRule::with_selector(ExecutableSelector::from_name("app.exe").unwrap());
        assert!(named.validate(&probe).is_ok());
        for path in ["relative.exe", r"C:\Apps\Winderust.exe"] {
            assert!(InstanceLimitsRule::new(path.into())
                .validate(&probe)
                .is_err());
        }
        assert_eq!(probe.reads.get(), 0);
        let rule = InstanceLimitsRule::new(r"C:\Apps\app.exe".into());
        assert_eq!(
            rule.validate(&probe).unwrap_err(),
            "Cannot verify Winderust's executable path: unavailable"
        );
        assert_eq!(probe.reads.get(), 1);

        let probe = Probe::default();
        let limits = InstanceLimitsSettings {
            rules: vec![rule.clone(), rule],
            ..Default::default()
        };
        let balancing = InstanceBalancingSettings {
            rules: limits
                .rules
                .iter()
                .map(|rule| InstanceBalancingRule {
                    selector: rule.selector.clone(),
                    enabled: false,
                })
                .collect(),
            ..Default::default()
        };
        assert_eq!(
            balancing.validate(&probe).unwrap_err(),
            "comparison unavailable"
        );
        assert_eq!(probe.reads.get(), 0);
        assert_eq!(
            limits.validate(&probe).unwrap_err(),
            "comparison unavailable"
        );
        assert_eq!(probe.reads.get(), 2);
        assert!(InstanceLimitsRule::new(OWN.into())
            .validate(&probe)
            .is_err());
    }

    #[test]
    fn at_launch_reads_self_once_before_validating_nonempty_rules() {
        let mut probe = Probe {
            unavailable: true,
            ..Default::default()
        };
        let mut launch = ProcessPriorityAtLaunchSettings::default();
        assert!(launch.validate(&probe).is_ok());
        assert_eq!(probe.reads.get(), 0);
        let mut rule = ProcessPriorityAtLaunchRule {
            executable_path: "relative.exe".into(),
            enabled: false,
            priority: Some(ProcessPrioritySetting::Normal),
            io_priority: None,
            memory_priority: None,
        };
        launch.rules.push(rule.clone());
        assert_eq!(launch.validate(&probe).unwrap_err(), "unavailable");
        assert_eq!(probe.reads.get(), 1);

        probe.unavailable = false;
        launch.rules[0].executable_path = r"C:\Apps\first.exe".into();
        rule.executable_path = r"C:\Apps\second.exe".into();
        launch.rules.push(rule);
        assert!(launch.validate(&probe).is_ok());
        assert_eq!(probe.reads.get(), 2);
        probe.uncertain_self = true;
        assert!(launch.validate(&probe).is_err());
        probe.uncertain_self = false;
        probe.uncertain_duplicate = true;
        assert!(launch.validate(&probe).is_err());
        probe.uncertain_duplicate = false;
        assert!(launch.validate(&probe).is_ok());
        launch.rules[1].executable_path = OWN.into();
        assert!(launch.validate(&probe).is_err());
    }
}

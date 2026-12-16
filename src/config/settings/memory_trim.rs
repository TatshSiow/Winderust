use crate::{config::ExecutableIdentity, memory_trim_values::SavedExclusionMatch};
use serde::{Deserialize, Serialize};
use std::path::Path;

use super::{default_true, ProcessExclusionRule};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryTrimSettings {
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub exclude_foreground: bool,
    #[serde(default)]
    pub exclude_visible_windows: bool,
    #[serde(default = "default_memory_trim_system_memory_load_threshold_percent")]
    pub system_memory_load_threshold_percent: u8,
    #[serde(default = "default_memory_trim_process_working_set_threshold_mb")]
    /// Working-set threshold in decimal megabytes (1 MB = 1,000,000 bytes).
    pub process_working_set_threshold_mb: u64,
    #[serde(default = "default_memory_trim_process_idle_seconds")]
    pub process_idle_seconds: u64,
    #[serde(default)]
    pub exclusions: Vec<ProcessExclusionRule>,
}

impl Default for MemoryTrimSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            exclude_foreground: true,
            exclude_visible_windows: false,
            system_memory_load_threshold_percent:
                default_memory_trim_system_memory_load_threshold_percent(),
            process_working_set_threshold_mb: default_memory_trim_process_working_set_threshold_mb(
            ),
            process_idle_seconds: default_memory_trim_process_idle_seconds(),
            exclusions: Vec::new(),
        }
    }
}

impl MemoryTrimSettings {
    pub(super) fn validate(&self) -> Result<(), String> {
        for (value, setting) in [
            (
                u64::from(self.system_memory_load_threshold_percent),
                "memory_trim.memory_threshold",
            ),
            (
                self.process_working_set_threshold_mb,
                "memory_trim.working_set_threshold",
            ),
            (self.process_idle_seconds, "memory_trim.idle_time"),
        ] {
            if value == 0 {
                return Err(rust_i18n::t!(
                    "memory_trim.zero_threshold",
                    setting = rust_i18n::t!(setting)
                )
                .into_owned());
            }
        }
        Ok(())
    }
}

impl MemoryTrimSettings {
    pub(crate) fn exclusion_match(
        &self,
        path: &Path,
        identity: &impl ExecutableIdentity,
    ) -> SavedExclusionMatch {
        if path.to_str().is_none() {
            return SavedExclusionMatch::Unrepresentable;
        }
        for rule in self.exclusions.iter().filter(|rule| rule.enabled) {
            match rule.selector.try_matches_path(path, identity) {
                Some(true) => return SavedExclusionMatch::Matched,
                Some(false) => {}
                None => return SavedExclusionMatch::Unavailable,
            }
        }
        SavedExclusionMatch::Unmatched
    }
}

const fn default_memory_trim_system_memory_load_threshold_percent() -> u8 {
    80
}

const fn default_memory_trim_process_working_set_threshold_mb() -> u64 {
    256
}

const fn default_memory_trim_process_idle_seconds() -> u64 {
    300
}

#[test]
fn saved_exclusions_compare_only_enabled_selectors_up_to_the_first_match() {
    use crate::config::{ExecutableSelector, ProcessExclusionRule};

    struct NameMatch;
    impl ExecutableIdentity for NameMatch {
        fn try_same_name(&self, left: &str, right: &str) -> Option<bool> {
            assert_eq!((left, right), ("worker.exe", "Worker.exe"));
            Some(true)
        }

        fn try_same_path(&self, _: &Path, _: &Path) -> Option<bool> {
            panic!("disabled and trailing selectors must not request path comparisons")
        }
    }

    let path = ProcessExclusionRule {
        selector: r"C:\Apps\worker.exe".into(),
        ..Default::default()
    };
    let settings = MemoryTrimSettings {
        exclusions: vec![
            ProcessExclusionRule {
                enabled: false,
                ..path.clone()
            },
            ProcessExclusionRule {
                selector: ExecutableSelector::ExactName {
                    executable_name: "Worker.exe".into(),
                },
                ..Default::default()
            },
            path,
        ],
        ..Default::default()
    };
    assert_eq!(
        settings.exclusion_match(Path::new(r"C:\Apps\worker.exe"), &NameMatch),
        SavedExclusionMatch::Matched
    );
}

#[test]
fn saved_exclusions_retry_uncertain_names_patterns_and_paths() {
    use crate::config::{executable_identity::ComparisonFixture, ExecutableSelector};

    let path = Path::new("C:\\Apps\\\u{e9}.exe");
    for selector in [
        ExecutableSelector::from("C:\\Apps\\\u{c9}.exe"),
        ExecutableSelector::from_name("\u{c9}.exe").unwrap(),
        ExecutableSelector::from_name("\u{c9}*.exe").unwrap(),
    ] {
        let settings = MemoryTrimSettings {
            exclusions: vec![ProcessExclusionRule {
                selector,
                ..Default::default()
            }],
            ..Default::default()
        };
        for (answer, expected) in [
            (None, SavedExclusionMatch::Unavailable),
            (Some(false), SavedExclusionMatch::Unmatched),
            (Some(true), SavedExclusionMatch::Matched),
        ] {
            let identity = ComparisonFixture {
                path: answer,
                name: answer,
            };
            assert_eq!(settings.exclusion_match(path, &identity), expected);
        }
    }
}

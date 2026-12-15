use crate::config::ExecutableIdentity;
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
    pub fn exclusion_enabled_for(
        &self,
        process_name: &str,
        identity: &impl ExecutableIdentity,
    ) -> bool {
        self.exclusions.iter().any(|rule| {
            rule.enabled
                && rule
                    .selector
                    .matches_path(Path::new(process_name), identity)
        })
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

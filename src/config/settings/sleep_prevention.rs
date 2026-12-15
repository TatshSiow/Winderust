use serde::{Deserialize, Serialize};

use super::default_true;
use crate::config::ExecutableSelector;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepPreventionSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub rules: Vec<SleepPreventionRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SleepPreventionRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    #[serde(default)]
    pub keep_display_on: bool,
}

impl SleepPreventionSettings {
    pub fn validate(&self) -> Result<(), String> {
        if self.rules.iter().any(|rule| !rule.selector.is_configured()) {
            return Err("Sleep Prevention rules require a valid executable target.".into());
        }
        Ok(())
    }
}

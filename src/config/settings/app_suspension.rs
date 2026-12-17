use crate::config::{ExecutableIdentity, ExecutableSelector, UnresolvedRule};
use serde::{Deserialize, Serialize};
use std::path::Path;

use super::default_true;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSuspensionSettings {
    pub enabled: bool,
    pub background_delay_seconds: u64,
    #[serde(default)]
    pub suspend_visible_window_apps: bool,
    #[serde(default = "default_true")]
    pub suspend_background_apps: bool,
    #[serde(default)]
    pub temporary_thaw_enabled: bool,
    #[serde(default = "default_temporary_thaw_interval_seconds")]
    pub temporary_thaw_interval_seconds: u64,
    #[serde(default = "default_temporary_thaw_duration_seconds")]
    pub temporary_thaw_duration_seconds: u64,
    #[serde(default)]
    pub network_wake_enabled: bool,
    #[serde(default = "default_network_wake_duration_seconds")]
    pub network_wake_duration_seconds: u64,
    #[serde(default)]
    pub audio_wake_enabled: bool,
    #[serde(default = "default_audio_wake_duration_seconds")]
    pub audio_wake_duration_seconds: u64,
    #[serde(default)]
    pub suspendable_apps: Vec<AppSuspensionRule>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSuspensionWindowPolicy {
    pub suspend_visible_window_apps: bool,
    pub suspend_background_apps: bool,
}

impl Default for AppSuspensionWindowPolicy {
    fn default() -> Self {
        Self {
            suspend_visible_window_apps: false,
            suspend_background_apps: true,
        }
    }
}

impl Default for AppSuspensionSettings {
    fn default() -> Self {
        let window_policy = AppSuspensionWindowPolicy::default();
        Self {
            enabled: false,
            background_delay_seconds: 300,
            suspend_visible_window_apps: window_policy.suspend_visible_window_apps,
            suspend_background_apps: window_policy.suspend_background_apps,
            temporary_thaw_enabled: false,
            temporary_thaw_interval_seconds: default_temporary_thaw_interval_seconds(),
            temporary_thaw_duration_seconds: default_temporary_thaw_duration_seconds(),
            network_wake_enabled: false,
            network_wake_duration_seconds: default_network_wake_duration_seconds(),
            audio_wake_enabled: false,
            audio_wake_duration_seconds: default_audio_wake_duration_seconds(),
            suspendable_apps: Vec::new(),
        }
    }
}

impl AppSuspensionSettings {
    pub(crate) fn window_policy(&self) -> AppSuspensionWindowPolicy {
        AppSuspensionWindowPolicy {
            suspend_visible_window_apps: self.suspend_visible_window_apps,
            suspend_background_apps: self.suspend_background_apps,
        }
    }

    pub(crate) fn window_policy_for(
        &self,
        path: &str,
        identity: &impl ExecutableIdentity,
    ) -> Result<AppSuspensionWindowPolicy, UnresolvedRule> {
        Ok(self
            .matching_suspendable_app(path, identity)?
            .and_then(|rule| rule.window_policy)
            .unwrap_or_else(|| self.window_policy()))
    }

    pub(crate) fn matching_suspendable_app(
        &self,
        path: &str,
        identity: &impl ExecutableIdentity,
    ) -> Result<Option<&AppSuspensionRule>, UnresolvedRule> {
        // A disabled exact path is also used by the runtime to exclude an app after failures.
        let selected = ExecutableSelector::select_rule(
            &self.suspendable_apps,
            Path::new(path),
            identity,
            |rule| (rule.enabled || rule.selector.exact_path().is_some()).then_some(&rule.selector),
        )?;
        Ok(selected.filter(|rule| rule.enabled))
    }

    pub fn suspendable_app_enabled_for(
        &self,
        path: &str,
        identity: &impl ExecutableIdentity,
    ) -> bool {
        matches!(self.matching_suspendable_app(path, identity), Ok(Some(_)))
    }
}

impl AppSuspensionSettings {
    pub const MAX_DELAY_SECONDS: u64 = 86_400;
    pub const MAX_WAKE_DURATION_SECONDS: u64 = 3600;

    pub fn validate(&self) -> Result<(), String> {
        for (field, value, maximum) in [
            (
                "background_delay_seconds",
                self.background_delay_seconds,
                Self::MAX_DELAY_SECONDS,
            ),
            (
                "temporary_thaw_interval_seconds",
                self.temporary_thaw_interval_seconds,
                Self::MAX_DELAY_SECONDS,
            ),
            (
                "temporary_thaw_duration_seconds",
                self.temporary_thaw_duration_seconds,
                Self::MAX_WAKE_DURATION_SECONDS,
            ),
            (
                "network_wake_duration_seconds",
                self.network_wake_duration_seconds,
                Self::MAX_WAKE_DURATION_SECONDS,
            ),
            (
                "audio_wake_duration_seconds",
                self.audio_wake_duration_seconds,
                Self::MAX_WAKE_DURATION_SECONDS,
            ),
        ] {
            if !(1..=maximum).contains(&value) {
                return Err(format!(
                    "App Suspension {field} must be between 1 and {maximum} seconds."
                ));
            }
        }
        if self.suspendable_apps.iter().any(|rule| {
            rule.network_download_threshold_bytes
                .max(rule.network_upload_threshold_bytes)
                > i64::MAX as u64
        }) {
            return Err(
                "App Suspension network thresholds must fit in a signed 64-bit byte count.".into(),
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSuspensionRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_policy: Option<AppSuspensionWindowPolicy>,
    #[serde(default = "default_true")]
    pub network_wake_enabled: bool,
    #[serde(default = "default_true")]
    pub audio_wake_enabled: bool,
    #[serde(default = "default_rule_network_download_threshold_bytes")]
    pub network_download_threshold_bytes: u64,
    #[serde(default)]
    pub network_download_threshold_unit: NetworkThresholdUnit,
    #[serde(default)]
    pub network_upload_threshold_bytes: u64,
    #[serde(default)]
    pub network_upload_threshold_unit: NetworkThresholdUnit,
}

const fn default_temporary_thaw_interval_seconds() -> u64 {
    900
}

const fn default_temporary_thaw_duration_seconds() -> u64 {
    20
}

const fn default_network_wake_duration_seconds() -> u64 {
    30
}

const fn default_audio_wake_duration_seconds() -> u64 {
    10
}

const fn default_rule_network_download_threshold_bytes() -> u64 {
    1
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkThresholdUnit {
    #[default]
    Bytes,
    Kilobytes,
    Megabytes,
    Gigabytes,
}

impl NetworkThresholdUnit {
    pub const ALL: [Self; 4] = [
        Self::Bytes,
        Self::Kilobytes,
        Self::Megabytes,
        Self::Gigabytes,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Bytes => "B",
            Self::Kilobytes => "KB",
            Self::Megabytes => "MB",
            Self::Gigabytes => "GB",
        }
    }

    const fn threshold_scale(self) -> u64 {
        match self {
            Self::Bytes => 1,
            Self::Kilobytes => 1_000,
            Self::Megabytes => 1_000_000,
            Self::Gigabytes => 1_000_000_000,
        }
    }

    pub(crate) fn format_threshold(self, bytes: u64) -> String {
        let scale = self.threshold_scale();
        let whole = bytes / scale;
        let fraction = bytes % scale;
        if fraction == 0 {
            return whole.to_string();
        }
        let width = scale.ilog10() as usize;
        let fraction = format!("{fraction:0width$}");
        format!("{whole}.{}", fraction.trim_end_matches('0'))
    }

    pub(crate) fn parse_threshold(self, value: &str) -> Option<u64> {
        let negative = value.starts_with('-');
        let value = value.strip_prefix(['+', '-']).unwrap_or(value);
        let (mantissa, exponent) = match value.split_once(['e', 'E']) {
            Some((mantissa, exponent)) => (mantissa, threshold_exponent(exponent)?),
            None => (value, 0),
        };
        let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        let digits = whole.bytes().chain(fraction.bytes());
        let len = whole.len() + fraction.len();
        if len == 0 || !digits.clone().all(|digit| digit.is_ascii_digit()) {
            return None;
        }
        let leading_zeros = digits.clone().take_while(|&digit| digit == b'0').count();
        if leading_zeros == len {
            return Some(0);
        }
        if negative {
            return None;
        }

        // Shift by the unit's decimal scale, then round any fractional byte up.
        let point = (whole.len() as i64 - leading_zeros as i64)
            .saturating_add(exponent)
            .saturating_add(i64::from(self.threshold_scale().ilog10()));
        if point <= 0 {
            return Some(1);
        }
        if point > 19 {
            return None;
        }

        let mut digits = digits.skip(leading_zeros);
        let bytes = digits
            .by_ref()
            .chain(std::iter::repeat(b'0'))
            .take(point as usize)
            .try_fold(0_i64, |bytes, digit| {
                bytes.checked_mul(10)?.checked_add(i64::from(digit - b'0'))
            })?;
        bytes
            .checked_add(i64::from(digits.any(|digit| digit != b'0')))
            .map(|bytes| bytes as u64)
    }
}

fn threshold_exponent(value: &str) -> Option<i64> {
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    Some(value.parse().unwrap_or_else(|_| {
        if value.starts_with('-') {
            i64::MIN
        } else {
            i64::MAX
        }
    }))
}

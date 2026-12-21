use jiff::civil::Weekday;
use serde::{Deserialize, Serialize};
use std::path::Path;

use super::default_true;
use crate::config::{ExecutableSelector, RuleTime};
use crate::power::plan::AdvancedPowerPlanTuningValues;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PowerPlanSettings {
    pub power_save_guid: Option<String>,
    pub performance_guid: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByActivitySettings {
    pub enabled: bool,
    pub idle_timeout_seconds: u64,
    pub switch_to_performance_on_resume: bool,
    #[serde(default)]
    pub input_detection: InputDetectionSettings,
    #[serde(default)]
    pub power_plans: PowerPlanSettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputDetectionSettings {
    #[serde(default = "default_true")]
    pub keyboard: bool,
    #[serde(default = "default_true")]
    pub mouse: bool,
    #[serde(default = "default_true")]
    pub controller: bool,
}

impl Default for ByActivitySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            idle_timeout_seconds: 300,
            switch_to_performance_on_resume: true,
            input_detection: InputDetectionSettings::default(),
            power_plans: PowerPlanSettings::default(),
        }
    }
}

impl Default for InputDetectionSettings {
    fn default() -> Self {
        Self {
            keyboard: true,
            mouse: true,
            controller: true,
        }
    }
}

impl InputDetectionSettings {
    pub const fn any_enabled(&self) -> bool {
        self.keyboard || self.mouse || self.controller
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByFocusSettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub rules: Vec<ByFocusRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByFocusRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub name: String,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    #[serde(default)]
    pub power_plan_guid: Option<String>,
}

impl ByFocusRule {
    pub(crate) fn configured_plan(&self) -> Option<&str> {
        self.power_plan_guid.as_deref().filter(|_| {
            self.enabled
                && match &self.selector {
                    ExecutableSelector::ExactPath { executable_path } => {
                        Path::new(executable_path.trim()).is_absolute()
                    }
                    ExecutableSelector::ExactName { executable_name } => {
                        !executable_name.is_empty()
                    }
                    ExecutableSelector::NamePattern { .. } => true,
                }
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByRunningAppSettings {
    pub enabled: bool,
    #[serde(default)]
    pub rules: Vec<ByRunningAppRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByRunningAppRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub name: String,
    #[serde(flatten)]
    pub selector: ExecutableSelector,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub power_plan_guid: Option<String>,
}

impl ByRunningAppRule {
    pub(crate) fn display_name(&self) -> &str {
        let name = self.name.trim();
        if name.is_empty() {
            self.selector.value().trim_start()
        } else {
            name
        }
    }

    pub(crate) fn configured_plan(&self) -> Option<&str> {
        self.power_plan_guid
            .as_deref()
            .filter(|_| self.enabled && !self.selector.value().trim().is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByTimeSettings {
    pub enabled: bool,
    pub rules: Vec<ByTimeRule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByTimeRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub name: String,
    pub days: Vec<WeekdaySetting>,
    pub start_time: RuleTime,
    pub end_time: RuleTime,
    #[serde(default)]
    pub power_plan_guid: Option<String>,
}

impl ByTimeRule {
    pub(crate) fn configured_plan(&self) -> Option<&str> {
        self.power_plan_guid
            .as_deref()
            .filter(|_| self.enabled && !self.days.is_empty() && self.start_time != self.end_time)
    }
}

impl Default for ByTimeRule {
    fn default() -> Self {
        Self {
            enabled: false,
            name: String::new(),
            days: Vec::new(),
            start_time: const { RuleTime::from_hm(22, 0).unwrap() },
            end_time: const { RuleTime::from_hm(8, 0).unwrap() },
            power_plan_guid: None,
        }
    }
}

impl Default for ByTimeSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            rules: vec![ByTimeRule {
                enabled: true,
                name: "Night Idle Plan".to_owned(),
                days: WeekdaySetting::all().to_vec(),
                power_plan_guid: None,
                ..ByTimeRule::default()
            }],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WeekdaySetting {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

impl WeekdaySetting {
    pub const fn all() -> [Self; 7] {
        [
            Self::Mon,
            Self::Tue,
            Self::Wed,
            Self::Thu,
            Self::Fri,
            Self::Sat,
            Self::Sun,
        ]
    }

    pub const fn from_weekday(day: Weekday) -> Self {
        match day {
            Weekday::Monday => Self::Mon,
            Weekday::Tuesday => Self::Tue,
            Weekday::Wednesday => Self::Wed,
            Weekday::Thursday => Self::Thu,
            Weekday::Friday => Self::Fri,
            Weekday::Saturday => Self::Sat,
            Weekday::Sunday => Self::Sun,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByCpuLoadSettings {
    pub enabled: bool,
    pub rules: Vec<ByCpuLoadRule>,
}

/// A By CPU Load threshold in the inclusive range 0% to 100%.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct CpuLoadPercent(u8);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("By CPU Load percentage must be between 0 and 100")]
pub struct CpuLoadPercentError;

impl CpuLoadPercent {
    pub const MAX: Self = Self(100);

    pub const fn new(value: u8) -> Result<Self, CpuLoadPercentError> {
        if value <= 100 {
            Ok(Self(value))
        } else {
            Err(CpuLoadPercentError)
        }
    }

    pub const fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for CpuLoadPercent {
    type Error = CpuLoadPercentError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<CpuLoadPercent> for u8 {
    fn from(value: CpuLoadPercent) -> Self {
        value.get()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ByCpuLoadRuleWire")]
pub struct ByCpuLoadRule {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub name: String,
    pub comparison: CpuUsageComparison,
    pub threshold_percent: CpuLoadPercent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upper_threshold_percent: Option<CpuLoadPercent>,
    pub duration_seconds: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stability: Option<ByCpuLoadStability>,
    #[serde(default)]
    pub power_plan_guid: Option<String>,
    #[serde(default)]
    pub else_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub else_power_plan_guid: Option<String>,
}

#[derive(Deserialize)]
struct ByCpuLoadRuleWire {
    #[serde(default = "default_true")]
    enabled: bool,
    name: String,
    comparison: CpuUsageComparison,
    threshold_percent: CpuLoadPercent,
    #[serde(default)]
    upper_threshold_percent: Option<CpuLoadPercent>,
    duration_seconds: u64,
    #[serde(default)]
    stability: Option<ByCpuLoadStability>,
    #[serde(default)]
    power_plan_guid: Option<String>,
    #[serde(default)]
    else_enabled: bool,
    #[serde(default)]
    else_power_plan_guid: Option<String>,
}

impl TryFrom<ByCpuLoadRuleWire> for ByCpuLoadRule {
    type Error = String;

    fn try_from(wire: ByCpuLoadRuleWire) -> Result<Self, Self::Error> {
        let rule = Self {
            enabled: wire.enabled,
            name: wire.name,
            comparison: wire.comparison,
            threshold_percent: wire.threshold_percent,
            upper_threshold_percent: wire.upper_threshold_percent,
            duration_seconds: wire.duration_seconds,
            stability: wire.stability,
            power_plan_guid: wire.power_plan_guid,
            else_enabled: wire.else_enabled,
            else_power_plan_guid: wire.else_power_plan_guid,
        };
        rule.validate()?;
        Ok(rule)
    }
}

impl Default for ByCpuLoadRule {
    fn default() -> Self {
        Self {
            enabled: true,
            name: String::new(),
            comparison: CpuUsageComparison::AtOrBelow,
            threshold_percent: CpuLoadPercent(20),
            upper_threshold_percent: None,
            duration_seconds: 30,
            stability: None,
            power_plan_guid: None,
            else_enabled: false,
            else_power_plan_guid: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByCpuLoadStability {
    pub exit_threshold_percent: CpuLoadPercent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_upper_threshold_percent: Option<CpuLoadPercent>,
    pub minimum_hold_seconds: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuUsageComparison {
    AtOrAbove,
    AtOrBelow,
    Between,
    Else,
}

impl Default for ByCpuLoadSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            rules: vec![
                ByCpuLoadRule {
                    enabled: true,
                    name: "Low CPU Idle".to_owned(),
                    comparison: CpuUsageComparison::AtOrBelow,
                    threshold_percent: CpuLoadPercent(15),
                    upper_threshold_percent: None,
                    duration_seconds: 60,
                    stability: None,
                    power_plan_guid: None,
                    else_enabled: false,
                    else_power_plan_guid: None,
                },
                ByCpuLoadRule {
                    enabled: true,
                    name: "High CPU Active".to_owned(),
                    comparison: CpuUsageComparison::AtOrAbove,
                    threshold_percent: CpuLoadPercent(50),
                    upper_threshold_percent: None,
                    duration_seconds: 10,
                    stability: None,
                    power_plan_guid: None,
                    else_enabled: false,
                    else_power_plan_guid: None,
                },
            ],
        }
    }
}

impl ByCpuLoadRule {
    pub fn automatic_stability(&self) -> Option<ByCpuLoadStability> {
        const RELEASE_MARGIN_PERCENT: u8 = 5;

        // Preserve an attainable release boundary when entry excludes an endpoint.
        let widen_down = |threshold: CpuLoadPercent| {
            let entry = threshold.get();
            CpuLoadPercent(
                entry
                    .saturating_sub(RELEASE_MARGIN_PERCENT)
                    .max(entry.min(1)),
            )
        };
        let widen_up = |threshold: CpuLoadPercent| {
            let entry = threshold.get();
            let last = CpuLoadPercent::MAX.get();
            CpuLoadPercent((entry + RELEASE_MARGIN_PERCENT).min(entry.max(last - 1)))
        };
        let entry = self.threshold_percent;
        let (exit_threshold_percent, exit_upper_threshold_percent) = match self.comparison {
            CpuUsageComparison::AtOrAbove => (widen_down(entry), None),
            CpuUsageComparison::AtOrBelow => (widen_up(entry), None),
            CpuUsageComparison::Between => (
                widen_down(entry),
                Some(widen_up(
                    self.upper_threshold_percent.unwrap_or(CpuLoadPercent::MAX),
                )),
            ),
            CpuUsageComparison::Else => return None,
        };
        Some(ByCpuLoadStability {
            exit_threshold_percent,
            exit_upper_threshold_percent,
            minimum_hold_seconds: 0,
        })
    }

    pub fn effective_stability(&self) -> Option<ByCpuLoadStability> {
        if self.is_else() {
            return None;
        }
        self.stability
            .clone()
            .or_else(|| self.automatic_stability())
    }

    pub fn matches_usage(&self, cpu_usage_percent: f32) -> bool {
        let threshold = f32::from(self.threshold_percent.get());
        match self.comparison {
            CpuUsageComparison::AtOrAbove => cpu_usage_percent >= threshold,
            CpuUsageComparison::AtOrBelow => cpu_usage_percent <= threshold,
            CpuUsageComparison::Between => {
                let upper = f32::from(
                    self.upper_threshold_percent
                        .unwrap_or(CpuLoadPercent::MAX)
                        .get(),
                );
                cpu_usage_percent >= threshold && cpu_usage_percent <= upper
            }
            CpuUsageComparison::Else => false,
        }
    }

    pub const fn is_else(&self) -> bool {
        matches!(self.comparison, CpuUsageComparison::Else)
    }
}

impl ByCpuLoadRule {
    // TOML stores integers as signed 64-bit values.
    pub const MAX_DURATION_SECONDS: u64 = i64::MAX as u64;

    pub const fn duration_is_valid(seconds: u64) -> bool {
        seconds <= Self::MAX_DURATION_SECONDS
    }

    pub fn validate(&self) -> Result<(), String> {
        if !Self::duration_is_valid(self.duration_seconds) {
            return Err(format!(
                "duration must not exceed {} seconds",
                Self::MAX_DURATION_SECONDS
            ));
        }
        if self.comparison == CpuUsageComparison::Between
            && self.threshold_percent > self.upper_threshold_percent.unwrap_or(CpuLoadPercent::MAX)
        {
            return Err("Between threshold must not exceed the upper threshold".to_owned());
        }
        self.validate_stability()
    }

    pub fn validate_stability(&self) -> Result<(), String> {
        self.validate_stability_for_entry(
            Some(self.threshold_percent),
            Some(self.upper_threshold_percent.unwrap_or(CpuLoadPercent::MAX)),
        )
    }

    // An invalid editor field leaves that entry boundary unknown until corrected.
    pub(crate) fn validate_stability_for_entry(
        &self,
        lower: Option<CpuLoadPercent>,
        upper: Option<CpuLoadPercent>,
    ) -> Result<(), String> {
        let Some(stability) = &self.stability else {
            return Ok(());
        };
        if !Self::duration_is_valid(stability.minimum_hold_seconds) {
            return Err(format!(
                "minimum hold must not exceed {} seconds",
                Self::MAX_DURATION_SECONDS
            ));
        }
        let valid_thresholds = match self.comparison {
            CpuUsageComparison::AtOrAbove => {
                lower.is_none_or(|entry| stability.exit_threshold_percent <= entry)
                    && stability.exit_upper_threshold_percent.is_none()
            }
            CpuUsageComparison::AtOrBelow => {
                lower.is_none_or(|entry| stability.exit_threshold_percent >= entry)
                    && stability.exit_upper_threshold_percent.is_none()
            }
            CpuUsageComparison::Between => {
                lower.is_none_or(|entry| stability.exit_threshold_percent <= entry)
                    && stability
                        .exit_upper_threshold_percent
                        .is_some_and(|release| upper.is_none_or(|entry| release >= entry))
            }
            CpuUsageComparison::Else => false,
        };
        if !valid_thresholds {
            return Err("switching stability release thresholds must include the entry condition; Else rules cannot use stability".to_owned());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvancedPowerPlanTuningPreset {
    pub name: String,
    pub values: AdvancedPowerPlanTuningValues,
}

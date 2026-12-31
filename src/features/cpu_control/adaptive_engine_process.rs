//! Adaptive Engine pressure, per-instance qualification and placement decisions.
use crate::{
    config::{
        AdaptiveEngineProcessSettings, AdaptivePressureSource, BackgroundProcessorSelection,
        CpuAllocationMethod,
    },
    cpu_topology::{CpuSelection, CpuTopology, LogicalProcessorInfo, LogicalProcessorKind},
    features::cpu_control::cpu_allocation::{self, CpuAllocationMode, CpuAllocationTarget},
    process_values::{ProcessCpuSample, ProcessInfo},
    runtime::observations::process_cpu_demand_percent,
};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};

mod episodes;
mod game;
mod placement;
mod policy;

pub(crate) use episodes::{refresh_allocation_settings, PressureRestraintEpisode};
pub(crate) use game::{
    game_requires_foreground, game_thresholds, game_workload, same_game_profiles,
    BackgroundThresholds, GameWorkload,
};
pub(crate) use placement::{PlacementHistory, PlacementPolicies, PlacementSelections};
pub(crate) use policy::*;

// Small utilization changes should not alternate between restraint and recovery.
pub(crate) const RECOVERY_BAND_PERCENT: u8 = 5;
// Avoid moving restrained work repeatedly for modest changes in load.
const CORE_REBALANCE_INTERVAL: Duration = Duration::from_secs(3);
const CORE_REBALANCE_IMPROVEMENT_PERCENT: f32 = 15.0;
const SELECTION_STICKINESS_TENTHS: u32 = 50;
pub(crate) const FOCUS_AND_LAUNCH_PROFILE_WINDOW: Duration = Duration::from_secs(8);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestraintIdlePause {
    Idle,
    Unavailable,
}

impl RestraintIdlePause {
    pub(crate) fn detect(
        settings: &AdaptiveEngineProcessSettings,
        user_idle_for: Option<Duration>,
    ) -> Option<Self> {
        if !settings.cpu_pressure_restraint_enabled || !settings.pause_restraint_when_idle {
            return None;
        }
        match user_idle_for {
            Some(idle_for)
                if idle_for >= Duration::from_secs(settings.restraint_idle_timeout_seconds) =>
            {
                Some(Self::Idle)
            }
            Some(_) => None,
            None => Some(Self::Unavailable),
        }
    }

    pub(crate) fn release_reason(self) -> &'static str {
        match self {
            Self::Idle => "CPU Pressure Restraint paused after user inactivity",
            Self::Unavailable => "user activity is unavailable",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ZoneStatus {
    #[default]
    Disabled,
    Waiting,
    Applying,
    Active,
    Overridden,
    Degraded,
    Unavailable,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DynamicResourceZoneSnapshot {
    pub status: ZoneStatus,
    pub reason: &'static str,
    pub foreground_targets: usize,
    pub background_targets: usize,
    pub foreground_processors: u32,
    pub background_processors: u32,
    pub background_limit_targets: usize,
}

#[derive(Clone)]
pub(crate) struct TrackedProcess {
    pub(crate) executable_path: String,
    pub(crate) creation_time: u64,
    pub(crate) tier: AdaptiveEngineProcessTier,
    pub(crate) previous_cpu_time: Option<ProcessCpuSample>,
    pub(crate) last_usage_tenths: Option<u16>,
    pub(crate) pressure_restraint: PressureRestraintEpisode,
    pub(crate) below_since: Option<Instant>,
    pub(crate) active_since: Option<Instant>,
    pub(crate) selected: bool,
}

impl TrackedProcess {
    fn clear_restraint(&mut self) {
        self.below_since = None;
        self.active_since = None;
        self.selected = false;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdaptiveEngineProcessDecision {
    LowerPriority,
    LimitProcessors,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdaptiveEngineProcessTier {
    Focused,
    VisibleWindow,
    Background,
}

pub(crate) struct AdaptiveEngineProcessCandidate {
    pub(crate) process_id: u32,
    pub(crate) decision: AdaptiveEngineProcessDecision,
    pub(crate) usage_tenths: Option<u16>,
    pub(crate) score: u32,
}

impl TrackedProcess {
    pub(crate) fn sample(
        &mut self,
        settings: &AdaptiveEngineProcessSettings,
        thresholds: BackgroundThresholds,
        current: ProcessCpuSample,
    ) -> Option<AdaptiveEngineProcessDecision> {
        let now = current.sampled_at;
        let threshold = f32::from(thresholds.background.min(100));
        let recovery_threshold = f32::from(thresholds.recovery.min(thresholds.background).min(100));
        let minimum_restraint_time = Duration::from_millis(settings.minimum_restraint_time_ms);
        let cpu_recovery_time = Duration::from_secs(settings.cpu_recovery_time_seconds);
        let usage = self
            .previous_cpu_time
            .and_then(|previous| process_cpu_demand_percent(previous, current));
        self.previous_cpu_time = Some(current);

        self.last_usage_tenths = None;
        let Some(usage) = usage else {
            self.clear_restraint();
            self.pressure_restraint = PressureRestraintEpisode::default();
            return None;
        };
        self.last_usage_tenths = Some(percent_tenths(usage));
        if usage >= threshold {
            self.below_since = None;
            self.active_since.get_or_insert(now);
            return Some(adaptive_engine_process_process_decision(
                settings, self.tier,
            ));
        }

        let Some(active_since) = self.active_since.filter(|_| self.selected) else {
            self.clear_restraint();
            return None;
        };

        if usage > recovery_threshold || now.duration_since(active_since) < minimum_restraint_time {
            self.below_since = None;
            return Some(adaptive_engine_process_process_decision(
                settings, self.tier,
            ));
        }

        let below_since = *self.below_since.get_or_insert(now);
        if now.duration_since(below_since) < cpu_recovery_time {
            return Some(AdaptiveEngineProcessDecision::LowerPriority);
        }
        self.clear_restraint();
        None
    }
}

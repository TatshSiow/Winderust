use super::{
    action_log_values::{action_log_process_label, action_log_time_label},
    navigation::{feature_page_enabled, Page},
    SettingsEditor,
};
use crate::{
    action_log::{ActionLogEntry, ActionLogFeature},
    adaptive_engine_process::{AdaptiveEngineProcessSnapshot, RestraintIdlePause},
    automation::RuntimeStatusSnapshot,
    config::{PowerSourceProfile, Settings},
    control::{power_plan::PowerPlanOwner, priority_efficiency::AdaptiveRestraintState},
    power::PowerPlan,
    rules::DecisionState,
};
use rust_i18n::t;
use std::borrow::Cow;

pub(crate) mod power_plan;
use power_plan::{
    adaptive_error_message, current_plan_guid, current_plan_name,
    managed_by_adaptive_processor_power,
};

#[derive(Default)]
pub(crate) struct StatusPanel {
    pub overview: Vec<StatusRow>,
    pub sections: Vec<StatusSection>,
    pub can_relaunch_admin: bool,
}

pub(crate) struct StatusSection {
    pub title: Option<&'static str>,
    pub rows: Vec<StatusRow>,
}

pub(crate) enum StatusRow {
    Badge {
        label: &'static str,
        color: &'static str,
    },
    Text(String),
    Muted(String),
    Metric {
        label: &'static str,
        value: String,
    },
    Detail {
        label: &'static str,
        value: String,
    },
    Error {
        label: &'static str,
        value: String,
    },
    Pair {
        title: String,
        detail: String,
    },
}

fn section(title: &'static str, rows: Vec<StatusRow>) -> StatusSection {
    StatusSection {
        title: Some(title),
        rows,
    }
}

fn metric(label: &'static str, value: String) -> StatusRow {
    StatusRow::Metric { label, value }
}

fn detail_row(label: &'static str, value: String) -> StatusRow {
    StatusRow::Detail { label, value }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FeatureRunState {
    Running,
    Waiting,
    Paused,
    Blocked,
    Error,
    Inactive,
    Unknown,
}

impl FeatureRunState {
    fn status_keys(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Running => (
                "common.running",
                "sidebar_status.running_help",
                "common.applied",
            ),
            Self::Waiting => (
                "common.waiting",
                "sidebar_status.waiting_help",
                "common.waiting",
            ),
            Self::Paused => (
                "sidebar_status.paused",
                "sidebar_status.paused_help",
                "common.waiting",
            ),
            Self::Blocked => (
                "sidebar_status.blocked",
                "sidebar_status.blocked_help",
                "common.error",
            ),
            Self::Error => ("common.error", "sidebar_status.error_help", "common.error"),
            Self::Inactive => (
                "common.inactive",
                "sidebar_status.inactive_help",
                "common.inactive",
            ),
            Self::Unknown => (
                "common.unknown",
                "sidebar_status.unknown_help",
                "common.unknown",
            ),
        }
    }
}

struct FeatureStatusSummary<'a> {
    scanned: Option<usize>,
    adjusted: Option<usize>,
    protected_or_denied: Option<usize>,
    skipped: Option<usize>,
    last_error: Option<&'a str>,
}
pub(crate) fn supports(page: Page) -> bool {
    matches!(page, Page::PowerPlanControl | Page::AdaptiveProcessorPower)
        || power_rule_feature(page).is_some()
        || process_status_feature(page).is_some()
}

fn power_rule_feature(page: Page) -> Option<ActionLogFeature> {
    match page {
        Page::ByActivity => Some(ActionLogFeature::ByActivity),
        Page::ByFocus => Some(ActionLogFeature::ByFocus),
        Page::ByRunningApp => Some(ActionLogFeature::ByRunningApp),
        Page::ByCpuLoad => Some(ActionLogFeature::ByCpuLoad),
        Page::ByTime => Some(ActionLogFeature::ByTime),
        _ => None,
    }
}

fn process_status_feature(page: Page) -> Option<ActionLogFeature> {
    Some(match page {
        Page::AdaptiveEngine => ActionLogFeature::AdaptiveEngine,
        Page::EfficiencyMode => ActionLogFeature::EfficiencyMode,
        Page::ProcessPriority => ActionLogFeature::ProcessPriority,
        Page::ThreadPriority => ActionLogFeature::ThreadPriority,
        Page::DynamicPriorityBoost => ActionLogFeature::DynamicPriorityBoost,
        Page::IoPriority => ActionLogFeature::IoPriority,
        Page::GpuPriority => ActionLogFeature::GpuPriority,
        Page::MemoryPriority => ActionLogFeature::MemoryPriority,
        Page::CpuLimiter => ActionLogFeature::CpuLimiter,
        Page::CpuSetsSoft => ActionLogFeature::CpuSetsSoft,
        Page::ProcessorAffinityHard => ActionLogFeature::ProcessorAffinityHard,
        Page::InstanceBalancing => ActionLogFeature::InstanceBalancing,
        Page::TimerResolution => ActionLogFeature::TimerResolution,
        _ => return None,
    })
}

pub(crate) fn project(
    page: Page,
    settings: &Settings,
    runtime: &RuntimeStatusSnapshot,
    plans: &[PowerPlan],
    plugged_in: Option<bool>,
) -> Option<StatusPanel> {
    if page == Page::PowerPlanControl {
        return Some(power_plan::status_panel(
            &runtime.power_plan_status,
            plans,
            settings.general.enabled,
        ));
    }
    if page == Page::AdaptiveProcessorPower {
        return Some(adaptive_processor_power_panel(settings, runtime, plans));
    }
    let power_rule = power_rule_feature(page);
    let log_feature = power_rule.or_else(|| process_status_feature(page))?;
    let current_source = plugged_in.map(|plugged_in| {
        if plugged_in {
            PowerSourceProfile::PluggedIn
        } else {
            PowerSourceProfile::OnBattery
        }
    });
    let adaptive = (page == Page::AdaptiveEngine)
        .then_some(&runtime.feature_status.adaptive_engine_process)
        .filter(|snapshot| {
            if snapshot.waiting_for_power_source {
                current_source.is_none() || snapshot.last_error.is_some()
            } else {
                snapshot.source.is_some()
                    && current_source.is_none_or(|source| snapshot.source == Some(source))
            }
        });
    let summary = if page == Page::AdaptiveEngine {
        let observed = adaptive.filter(|status| status.enabled && !status.observation_paused);
        FeatureStatusSummary {
            scanned: observed.map(|status| status.scanned_processes),
            adjusted: observed.map(|status| status.adjusted_processes),
            protected_or_denied: None,
            skipped: observed.map(|status| status.skipped_processes),
            last_error: adaptive.and_then(|status| status.last_error.as_deref()),
        }
    } else if power_rule.is_some() {
        FeatureStatusSummary {
            scanned: None,
            adjusted: None,
            protected_or_denied: None,
            skipped: None,
            last_error: runtime.power_plan_status.active_plan_read_error.as_deref(),
        }
    } else {
        feature_status_summary(page, runtime)?
    };
    let available = runtime.generation != 0;
    let observed_state = match page {
        Page::AdaptiveEngine if settings.adaptive_engine_process.has_enabled_policies() => {
            match adaptive {
                Some(status) if status.observation_paused => Some(FeatureRunState::Paused),
                Some(status) if status.enabled => None,
                _ => Some(FeatureRunState::Unknown),
            }
        }
        _ => None,
    };
    let state = sidebar_state(page, settings, runtime, &summary, observed_state);
    let (state_label, detail, color) = match (page, state) {
        (_, FeatureRunState::Paused) if power_rule.is_some() => {
            let plan = &runtime.power_plan_status;
            let (label, fallback, color) = state.status_keys();
            let detail = match (plan.owner, plan.decision_state) {
                (Some(PowerPlanOwner::AdaptiveProcessorPower), _)
                    if managed_by_adaptive_processor_power(plan, plans) =>
                {
                    "power_plan_control.switch_managed_active"
                }
                (Some(PowerPlanOwner::AdaptiveProcessorPower), _) => fallback,
                (_, Some(DecisionState::PausedWhilePluggedIn)) => "power_plan_control.paused_on_ac",
                (_, Some(DecisionState::WaitingForObservation)) => {
                    "power_plan_control.waiting_for_observation"
                }
                _ => fallback,
            };
            (label, detail, color)
        }
        (_, FeatureRunState::Paused) if waiting_for_power_source(page, runtime) => (
            "sidebar_status.paused",
            "dashboard.power_source_unavailable",
            "common.waiting",
        ),
        (Page::CpuLimiter, FeatureRunState::Paused)
            if runtime.feature_status.cpu_limiter.waiting_for_power_source =>
        {
            (
                "sidebar_status.paused",
                "cpu_limiter.waiting_for_power_source",
                "common.waiting",
            )
        }
        _ => state.status_keys(),
    };
    let detail = if page == Page::InstanceBalancing
        && available
        && !matches!(state, FeatureRunState::Inactive | FeatureRunState::Unknown)
        && runtime.worker_error.is_none()
    {
        runtime.feature_status.instance_balancing.message()
    } else {
        None
    }
    .unwrap_or_else(|| t!(detail).into_owned());
    let mut panel = StatusPanel {
        overview: status_rows(state_label, detail, color),
        ..StatusPanel::default()
    };
    let actions = runtime.action_log_summaries.get(&log_feature);
    let last_failed = actions.and_then(|summary| summary.last_failed.as_ref());
    let current_error = summary
        .last_error
        .filter(|reason| last_failed.is_none_or(|entry| entry.reason.as_str() != *reason));
    if let Some(error) = current_error {
        panel
            .overview
            .push(detail_row("sidebar_status.current_error", error.to_owned()));
    }
    if power_rule.is_some() {
        let plan = current_plan_guid(&runtime.power_plan_status, plans)
            .map(|guid| {
                plans
                    .iter()
                    .find(|p| p.guid.eq_ignore_ascii_case(guid))
                    .map(power_plan::power_plan_label)
                    .unwrap_or_else(|| guid.to_owned())
            })
            .unwrap_or_else(|| t!("common.unknown").to_string());
        panel.sections.push(section(
            "common.current_power_plan",
            vec![StatusRow::Text(plan)],
        ));
    } else if page == Page::TimerResolution {
        let request = runtime
            .feature_status
            .timer_resolution
            .requested_100ns
            .map(crate::timer_resolution::format_resolution_ms)
            .unwrap_or_else(|| "\u{2014}".to_owned());
        panel.sections.push(section(
            "timer_resolution.requested",
            vec![StatusRow::Text(request)],
        ));
    } else {
        let shadowed = (page == Page::ProcessPriority && available && summary.scanned.is_some())
            .then_some(
                runtime
                    .feature_status
                    .process_priority
                    .efficiency_mode_shadowed_processes,
            )
            .filter(|&count| count != 0);
        let mut readings = vec![
            metric(
                "common.scanned_processes",
                count(available.then_some(summary.scanned).flatten()),
            ),
            metric(
                "common.adjusted_processes",
                count(available.then_some(summary.adjusted).flatten()),
            ),
            metric(
                "common.protected_or_denied_processes",
                count(available.then_some(summary.protected_or_denied).flatten()),
            ),
            metric(
                "common.skipped_processes",
                count(available.then_some(summary.skipped).flatten()),
            ),
        ];
        if let Some(shadowed) = shadowed {
            readings.push(metric(
                "process_priority.shadowed_by_efficiency_mode",
                shadowed.to_string(),
            ));
        }
        panel
            .sections
            .push(section("common.process_activity", readings));
    }
    if page == Page::AdaptiveEngine {
        let configured = settings.general.enabled
            && settings.adaptive_engine.enabled
            && settings
                .adaptive_engine_process
                .cpu_pressure_restraint_enabled;
        let observed = adaptive.filter(|status| available && configured && status.enabled);
        let idle_pause = observed
            .filter(|_| settings.adaptive_engine_process.pause_restraint_when_idle)
            .and_then(|status| status.restraint_idle_pause);
        let verified_available =
            idle_pause.is_none() && observed.is_some_and(|status| !status.observation_paused);
        panel.sections.extend(adaptive_restraint_section(
            &runtime.feature_status.adaptive_engine_process,
            configured,
            verified_available,
            idle_pause,
        ));
    }
    panel.sections.push(section(
        "common.successful_actions",
        vec![
            metric(
                "common.success_count",
                count(available.then(|| actions.map_or(0, |s| s.successful_actions))),
            ),
            log(
                "common.last_success",
                actions.and_then(|s| s.last_success.as_ref()),
            ),
        ],
    ));
    panel.sections.push(section(
        "common.failed_actions",
        vec![
            metric(
                "common.failed_count",
                count(available.then(|| actions.map_or(0, |s| s.failed_actions))),
            ),
            log("common.last_failed", last_failed),
        ],
    ));
    if page == Page::AdaptiveEngine {
        use crate::adaptive_engine_process::ZoneStatus;
        let enabled = settings.general.enabled && settings.adaptive_engine.enabled;
        let zones_enabled = enabled
            && settings
                .adaptive_engine_process
                .dynamic_resource_zones_enabled;
        let zones = adaptive.map(|status| &status.zones);
        let waits_for_source =
            zones_enabled && adaptive.is_some_and(|status| status.waiting_for_power_source);
        let (key, color) = match zones.map(|zones| zones.status) {
            _ if waits_for_source => ("sidebar_status.paused", "common.waiting"),
            None if zones_enabled => ("common.unknown", "common.unknown"),
            None | Some(ZoneStatus::Disabled) => ("common.inactive", "common.inactive"),
            Some(ZoneStatus::Waiting) => ("common.waiting", "common.waiting"),
            Some(ZoneStatus::Applying) => {
                ("adaptive_engine_process.zone_applying", "common.waiting")
            }
            Some(ZoneStatus::Active) => ("common.applied", "common.applied"),
            Some(ZoneStatus::Overridden) => {
                ("adaptive_engine_process.zone_overridden", "common.waiting")
            }
            Some(ZoneStatus::Degraded) => ("adaptive_engine_process.zone_degraded", "common.error"),
            Some(ZoneStatus::Unavailable) => ("common.unavailable", "common.unknown"),
        };
        let reason = zones
            .filter(|zones| !zones.reason.is_empty())
            .map(|zones| {
                let key = format!("adaptive_engine_process.{}", zones.reason);
                t!(&key).into_owned()
            })
            .unwrap_or_default();
        panel.sections.push(section(
            "adaptive_engine_process.dynamic_resource_zones",
            vec![
                StatusRow::Badge { label: key, color },
                StatusRow::Muted(reason),
                metric(
                    "adaptive_engine_process.zone_foreground_cpus",
                    count(zones.map(|zones| zones.foreground_processors as usize)),
                ),
                metric(
                    "adaptive_engine_process.zone_background_cpus",
                    count(zones.map(|zones| zones.background_processors as usize)),
                ),
                metric(
                    "adaptive_engine_process.zone_foreground_targets",
                    count(zones.map(|zones| zones.foreground_targets)),
                ),
                metric(
                    "adaptive_engine_process.zone_background_targets",
                    count(zones.map(|zones| zones.background_targets)),
                ),
            ],
        ));
        if settings
            .adaptive_engine_process
            .background_processor_limit_enabled()
        {
            let key = match adaptive.filter(|status| status.enabled) {
                Some(status) if status.observation_paused => "sidebar_status.paused",
                Some(status) if status.zones.status == ZoneStatus::Active => {
                    "adaptive_engine_process.limit_waiting_zones"
                }
                Some(status) if status.zones.background_limit_targets > 0 => "common.applied",
                Some(_) => "common.waiting",
                _ if enabled => "common.unknown",
                _ => "common.inactive",
            };
            panel.sections.push(section(
                "adaptive_engine_process.limit_background_processors",
                vec![StatusRow::Muted(t!(key).into_owned())],
            ));
        }
    }
    if page == Page::AdaptiveEngine {
        use crate::bottleneck_classifier::BottleneckState;
        let enabled = settings.general.enabled && settings.adaptive_engine.enabled;
        let status = enabled
            .then_some(&runtime.feature_status.bottleneck_classifier)
            .filter(|status| status.enabled);
        let error = status.and_then(|status| status.last_error.as_deref());
        let key = if !enabled {
            "common.inactive"
        } else if error.is_some() {
            "common.unavailable"
        } else {
            match status.map(|status| status.state).unwrap_or_default() {
                BottleneckState::Unknown => "adaptive_engine.bottleneck_unknown",
                BottleneckState::Headroom => "adaptive_engine.bottleneck_headroom",
                BottleneckState::CpuBound => "adaptive_engine.bottleneck_cpu_bound",
                BottleneckState::GpuBound => "adaptive_engine.bottleneck_gpu_bound",
                BottleneckState::Mixed => "adaptive_engine.bottleneck_mixed",
            }
        };
        let mut readings = vec![
            metric("common.status", t!(key).to_string()),
            metric(
                "adaptive_engine.total_cpu",
                percent(status.and_then(|status| status.total_cpu_tenths)),
            ),
            metric(
                "adaptive_engine.busiest_cpu",
                percent(status.and_then(|status| status.busiest_cpu_tenths)),
            ),
            metric(
                "adaptive_engine.busiest_gpu",
                percent(status.and_then(|status| status.busiest_gpu_tenths)),
            ),
        ];
        if let Some(error) = error {
            readings.push(detail_row("sidebar_status.current_error", error.to_owned()));
        }
        panel
            .sections
            .push(section("adaptive_engine.bottleneck_classifier", readings));
    }
    panel.can_relaunch_admin = page == Page::EfficiencyMode
        && runtime
            .feature_status
            .efficiency_mode
            .access_denied_processes
            > 0
        && !crate::privilege::is_running_as_admin();
    Some(panel)
}

fn adaptive_restraint_section(
    snapshot: &AdaptiveEngineProcessSnapshot,
    configured: bool,
    verified_available: bool,
    idle_pause: Option<RestraintIdlePause>,
) -> Option<StatusSection> {
    let mut rows = snapshot
        .restraint_processes
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter(|row| {
            verified_available
                || !matches!(
                    row.state,
                    AdaptiveRestraintState::Verified | AdaptiveRestraintState::PlacementVerified
                )
        })
        .peekable();
    let mut details = Vec::new();
    if let Some(pause) = idle_pause {
        let key = match pause {
            RestraintIdlePause::Idle => "adaptive_engine_process.restraint_paused_idle",
            RestraintIdlePause::Unavailable => {
                "adaptive_engine_process.restraint_paused_input_unavailable"
            }
        };
        details.push(StatusRow::Muted(t!(key).into_owned()));
    } else if rows.peek().is_none() {
        if !configured {
            return None;
        }
        let key = if verified_available {
            "adaptive_engine_process.restraint_none"
        } else {
            "common.unknown"
        };
        details.push(StatusRow::Muted(t!(key).into_owned()));
    }
    for row in rows {
        let key = match row.state {
            AdaptiveRestraintState::Verified => "adaptive_engine_process.restraint_verified",
            AdaptiveRestraintState::PlacementVerified => {
                "adaptive_engine_process.restraint_placement_verified"
            }
            AdaptiveRestraintState::RestorationPending => {
                "adaptive_engine_process.restraint_restoration_pending"
            }
            AdaptiveRestraintState::ConfirmationPending => {
                "adaptive_engine_process.restraint_confirmation_pending"
            }
        };
        details.push(StatusRow::Pair {
            title: format!("{} ({})", row.process.name, row.process.id),
            detail: t!(key).into_owned(),
        });
    }
    Some(section("adaptive_engine.cpu_pressure", details))
}

fn adaptive_processor_power_panel(
    settings: &Settings,
    runtime: &RuntimeStatusSnapshot,
    plans: &[PowerPlan],
) -> StatusPanel {
    let enabled =
        settings.general.enabled && settings.adaptive_engine.adaptive_processor_power_enabled;
    let (state, error) = adaptive_processor_power_state(enabled, runtime, plans);
    let plan_status = &runtime.power_plan_status;
    let (label, mut detail, color) = state.status_keys();
    if state == FeatureRunState::Waiting {
        if plan_status.adaptive_processor_power_waiting_for_source {
            detail = "adaptive_processor_power.waiting_for_power_source";
        } else if !enabled {
            detail = "adaptive_processor_power.releasing_plan";
        }
    }
    let mut overview = status_rows(label, t!(detail).into_owned(), color);
    if let Some(error) = error {
        overview.push(detail_row(
            "sidebar_status.current_error",
            error.into_owned(),
        ));
    }
    StatusPanel {
        overview,
        sections: vec![section(
            "common.current_power_plan",
            vec![StatusRow::Text(current_plan_name(plan_status, plans))],
        )],
        ..StatusPanel::default()
    }
}

fn adaptive_processor_power_state<'a>(
    enabled: bool,
    runtime: &'a RuntimeStatusSnapshot,
    plans: &[PowerPlan],
) -> (FeatureRunState, Option<Cow<'a, str>>) {
    let plan = &runtime.power_plan_status;
    let managed = managed_by_adaptive_processor_power(plan, plans);
    let waiting_for_source = plan.adaptive_processor_power_waiting_for_source;
    let error = plan
        .adaptive_processor_power_error
        .as_ref()
        .map(adaptive_error_message)
        .or_else(|| {
            plan.active_plan_read_error
                .as_deref()
                .filter(|_| managed || (enabled && !waiting_for_source))
                .map(Cow::Borrowed)
        });
    let state = if error.is_some() {
        FeatureRunState::Error
    } else if waiting_for_source {
        FeatureRunState::Waiting
    } else if !enabled {
        if managed {
            FeatureRunState::Waiting
        } else {
            FeatureRunState::Inactive
        }
    } else if managed {
        FeatureRunState::Running
    } else if runtime.generation == 0 || current_plan_guid(plan, plans).is_none() {
        FeatureRunState::Unknown
    } else {
        FeatureRunState::Waiting
    };
    (state, error)
}

fn status_rows(label: &'static str, detail: String, color: &'static str) -> Vec<StatusRow> {
    vec![StatusRow::Badge { label, color }, StatusRow::Muted(detail)]
}

pub(crate) fn saved_rail_settings<'a>(
    editor: &'a SettingsEditor,
    page: Page,
    runtime: &RuntimeStatusSnapshot,
    plugged_in: Option<bool>,
) -> &'a Settings {
    let plugged_in = plugged_in.or_else(|| {
        if page != Page::AdaptiveEngine {
            return None;
        }
        runtime
            .feature_status
            .adaptive_engine_process
            .source
            .map(|source| source == PowerSourceProfile::PluggedIn)
    });
    saved_runtime_settings(editor, plugged_in)
}

fn saved_runtime_settings(editor: &SettingsEditor, plugged_in: Option<bool>) -> &Settings {
    let saved = editor.persisted();
    if plugged_in == Some(false) {
        saved.battery_profile()
    } else {
        saved
    }
}

fn waiting_for_power_source(page: Page, runtime: &RuntimeStatusSnapshot) -> bool {
    match page {
        Page::AdaptiveEngine => {
            runtime
                .feature_status
                .adaptive_engine_process
                .waiting_for_power_source
        }
        Page::ProcessPriority => {
            runtime
                .feature_status
                .process_priority
                .waiting_for_power_source
        }
        Page::ThreadPriority => {
            runtime
                .feature_status
                .thread_priority
                .waiting_for_power_source
        }
        Page::DynamicPriorityBoost => {
            runtime
                .feature_status
                .dynamic_priority_boost
                .waiting_for_power_source
        }
        Page::IoPriority => runtime.feature_status.io_priority.waiting_for_power_source,
        Page::GpuPriority => runtime.feature_status.gpu_priority.waiting_for_power_source,
        Page::MemoryPriority => {
            runtime
                .feature_status
                .memory_priority
                .waiting_for_power_source
        }
        Page::EfficiencyMode => {
            runtime
                .feature_status
                .efficiency_mode
                .waiting_for_power_source
        }
        Page::TimerResolution => {
            runtime
                .feature_status
                .timer_resolution
                .waiting_for_power_source
        }
        Page::CpuSetsSoft => {
            runtime
                .feature_status
                .cpu_sets_soft
                .waiting_for_power_source
        }
        Page::ProcessorAffinityHard => {
            runtime
                .feature_status
                .processor_affinity_hard
                .waiting_for_power_source
        }
        _ => false,
    }
}

fn sidebar_state(
    page: Page,
    settings: &Settings,
    runtime: &RuntimeStatusSnapshot,
    summary: &FeatureStatusSummary<'_>,
    observed_state: Option<FeatureRunState>,
) -> FeatureRunState {
    if waiting_for_power_source(page, runtime) {
        return if runtime.worker_error.is_some() || summary.last_error.is_some() {
            FeatureRunState::Error
        } else {
            FeatureRunState::Paused
        };
    }
    if page == Page::TimerResolution {
        let timer = &runtime.feature_status.timer_resolution;
        if !timer.enabled && timer.requested_100ns.is_some() && timer.last_error.is_some() {
            return FeatureRunState::Error;
        }
    } else if page == Page::ProcessPriority {
        let priority = &runtime.feature_status.process_priority;
        if !priority.enabled && priority.last_error.is_some() {
            return FeatureRunState::Error;
        }
    }
    if page == Page::CpuLimiter {
        let limiter = &runtime.feature_status.cpu_limiter;
        if limiter.release_pending && summary.last_error.is_some() {
            return FeatureRunState::Error;
        }
        if limiter.waiting_for_power_source {
            return if runtime.worker_error.is_some() || summary.last_error.is_some() {
                FeatureRunState::Error
            } else {
                FeatureRunState::Paused
            };
        }
    }
    if !settings.general.enabled || feature_page_enabled(settings, page) == Some(false) {
        return FeatureRunState::Inactive;
    }
    if runtime.worker_error.is_some() {
        return FeatureRunState::Error;
    }
    if runtime.generation == 0 {
        return FeatureRunState::Unknown;
    }
    if summary.last_error.is_some() {
        return FeatureRunState::Error;
    }
    if let Some(state) = observed_state {
        return state;
    }
    let plan = &runtime.power_plan_status;
    let plan_applied = plan
        .target_guid
        .as_deref()
        .zip(plan.current_guid.as_deref())
        .is_some_and(|(target, current)| target.eq_ignore_ascii_case(current));
    let power_state = match page {
        Page::ByActivity => Some(matches!(
            plan.decision_state,
            Some(DecisionState::ByActivityIdle | DecisionState::ByActivityActive)
        )),
        Page::ByFocus => Some(plan.decision_state == Some(DecisionState::ByFocus)),
        Page::ByRunningApp => Some(plan.decision_state == Some(DecisionState::ByRunningApp)),
        Page::ByCpuLoad => Some(plan.decision_state == Some(DecisionState::ByCpuLoad)),
        Page::ByTime => Some(plan.decision_state == Some(DecisionState::ByTime)),
        _ => None,
    };
    if let Some(selected) = power_state {
        if plan.current_guid.is_none() {
            return FeatureRunState::Unknown;
        }
        if plan.owner == Some(PowerPlanOwner::AdaptiveProcessorPower)
            || matches!(
                plan.decision_state,
                Some(DecisionState::PausedWhilePluggedIn | DecisionState::WaitingForObservation)
            )
        {
            return FeatureRunState::Paused;
        }
        if selected && plan.apply_failed {
            return FeatureRunState::Error;
        }
        return if selected
            && plan_applied
            && !plan.restoring_previous
            && plan.owner == Some(PowerPlanOwner::OrdinaryAutomation)
        {
            FeatureRunState::Running
        } else {
            FeatureRunState::Waiting
        };
    }
    let features = &runtime.feature_status;
    if page == Page::InstanceBalancing
        && (!features.instance_balancing.enabled || features.instance_balancing.detail.is_none())
    {
        return FeatureRunState::Unknown;
    }
    if page == Page::EfficiencyMode && features.efficiency_mode.unsupported {
        return FeatureRunState::Blocked;
    }
    let process_observation = match page {
        Page::EfficiencyMode => Some((
            features.efficiency_mode.enabled,
            features.efficiency_mode.observation_paused,
        )),
        Page::ProcessPriority => Some((
            features.process_priority.enabled,
            features.process_priority.observation_paused,
        )),
        Page::ThreadPriority => Some((
            features.thread_priority.enabled,
            features.thread_priority.observation_paused,
        )),
        Page::DynamicPriorityBoost => Some((
            features.dynamic_priority_boost.enabled,
            features.dynamic_priority_boost.observation_paused,
        )),
        Page::IoPriority => Some((
            features.io_priority.enabled,
            features.io_priority.observation_paused,
        )),
        Page::MemoryPriority => Some((
            features.memory_priority.enabled,
            features.memory_priority.observation_paused,
        )),
        _ => None,
    };
    if let Some((enabled, paused)) = process_observation {
        if paused {
            return FeatureRunState::Paused;
        }
        if !enabled {
            return FeatureRunState::Unknown;
        }
    }
    if page == Page::GpuPriority {
        if features.gpu_priority.observation_paused {
            return FeatureRunState::Paused;
        }
        if !features.gpu_priority.enabled {
            return FeatureRunState::Unknown;
        }
    }
    if (page == Page::CpuLimiter
        && super::cpu_limiter_status::observations_paused(&features.cpu_limiter))
        || (page == Page::TimerResolution && features.timer_resolution.observation_paused)
        || (page == Page::CpuSetsSoft && features.cpu_sets_soft.observation_paused)
        || (page == Page::ProcessorAffinityHard
            && features.processor_affinity_hard.observation_paused)
    {
        return FeatureRunState::Paused;
    }
    let active = summary.adjusted.is_some_and(|count| count > 0)
        || (page == Page::TimerResolution && features.timer_resolution.requested_100ns.is_some());
    if active {
        FeatureRunState::Running
    } else if summary.protected_or_denied.is_some_and(|count| count > 0) {
        FeatureRunState::Blocked
    } else {
        FeatureRunState::Waiting
    }
}

fn count(value: Option<usize>) -> String {
    value
        .map(|v| v.to_string())
        .unwrap_or_else(|| "\u{2014}".to_owned())
}
fn percent(value: Option<u16>) -> String {
    value
        .map(|v| format!("{}.{:01}%", v / 10, v % 10))
        .unwrap_or_else(|| "\u{2014}".to_owned())
}
fn log(label: &'static str, entry: Option<&ActionLogEntry>) -> StatusRow {
    let value = entry
        .map(|e| {
            format!(
                "[{}] {} - {}",
                action_log_time_label(e.timestamp_epoch_ms),
                action_log_process_label(e),
                e.reason
            )
        })
        .unwrap_or_else(|| t!("common.none").to_string());
    detail_row(label, value)
}

fn feature_status_summary(
    page: Page,
    runtime: &RuntimeStatusSnapshot,
) -> Option<FeatureStatusSummary<'_>> {
    let summary = match page {
        Page::EfficiencyMode => {
            let status = &runtime.feature_status.efficiency_mode;
            let observed = status.enabled && !status.observation_paused;
            FeatureStatusSummary {
                scanned: observed.then_some(status.scanned_processes),
                adjusted: observed.then_some(status.throttled_processes),
                protected_or_denied: observed.then_some(status.access_denied_processes),
                skipped: observed.then_some(status.skipped_processes),
                last_error: status.last_error.as_deref(),
            }
        }
        Page::ProcessPriority => {
            let status = &runtime.feature_status.process_priority;
            let observed = status.enabled && !status.observation_paused;
            FeatureStatusSummary {
                scanned: observed.then_some(status.scanned_processes),
                adjusted: observed.then_some(status.adjusted_processes),
                protected_or_denied: None,
                skipped: observed.then_some(status.skipped_processes),
                last_error: status.last_error.as_deref(),
            }
        }
        Page::ThreadPriority => {
            let status = &runtime.feature_status.thread_priority;
            let observed = status.enabled && !status.observation_paused;
            FeatureStatusSummary {
                scanned: observed.then_some(status.scanned_processes),
                adjusted: observed.then_some(status.adjusted_processes),
                protected_or_denied: None,
                skipped: observed.then_some(status.skipped_processes),
                last_error: status.last_error.as_deref(),
            }
        }
        Page::DynamicPriorityBoost => {
            let status = &runtime.feature_status.dynamic_priority_boost;
            let observed = status.enabled && !status.observation_paused;
            FeatureStatusSummary {
                scanned: observed.then_some(status.scanned_processes),
                adjusted: observed.then_some(status.adjusted_processes),
                protected_or_denied: None,
                skipped: observed.then_some(status.skipped_processes),
                last_error: status.last_error.as_deref(),
            }
        }
        Page::IoPriority => {
            let status = &runtime.feature_status.io_priority;
            let observed = status.enabled && !status.observation_paused;
            FeatureStatusSummary {
                scanned: observed.then_some(status.scanned_processes),
                adjusted: observed.then_some(status.adjusted_processes),
                protected_or_denied: None,
                skipped: observed.then_some(status.skipped_processes),
                last_error: status.last_error.as_deref(),
            }
        }
        Page::GpuPriority => {
            let status = &runtime.feature_status.gpu_priority;
            let observed = status.enabled && !status.observation_paused;
            FeatureStatusSummary {
                scanned: observed.then_some(status.scanned_processes),
                adjusted: observed.then_some(status.adjusted_processes),
                protected_or_denied: observed.then_some(status.denied_processes),
                skipped: observed.then_some(status.skipped_processes),
                last_error: status.last_error.as_deref(),
            }
        }
        Page::MemoryPriority => {
            let status = &runtime.feature_status.memory_priority;
            let observed = status.enabled && !status.observation_paused;
            FeatureStatusSummary {
                scanned: None,
                adjusted: observed.then_some(status.adjusted_processes),
                protected_or_denied: None,
                skipped: observed.then_some(status.skipped_processes),
                last_error: status.last_error.as_deref(),
            }
        }
        Page::CpuLimiter => {
            let status = &runtime.feature_status.cpu_limiter;
            let observed = !super::cpu_limiter_status::observations_paused(status);
            FeatureStatusSummary {
                scanned: observed.then_some(status.scanned_processes),
                adjusted: observed.then_some(status.limited_processes),
                protected_or_denied: None,
                skipped: observed.then_some(status.skipped_processes),
                last_error: status.last_error.as_deref(),
            }
        }
        Page::CpuSetsSoft | Page::ProcessorAffinityHard => {
            let status = if page == Page::CpuSetsSoft {
                &runtime.feature_status.cpu_sets_soft
            } else {
                &runtime.feature_status.processor_affinity_hard
            };
            let observed = !status.observation_paused;
            FeatureStatusSummary {
                scanned: observed.then_some(status.scanned_processes),
                adjusted: observed.then_some(status.adjusted_processes),
                protected_or_denied: None,
                skipped: observed.then_some(status.skipped_processes),
                last_error: status.last_error.as_deref(),
            }
        }
        Page::InstanceBalancing => {
            let status = &runtime.feature_status.instance_balancing;
            let observed = status.enabled && status.process_activity_known;
            let adjusted_known = observed || (status.enabled && status.adjusted_processes > 0);
            FeatureStatusSummary {
                scanned: observed.then_some(status.scanned_processes),
                adjusted: adjusted_known.then_some(status.adjusted_processes),
                protected_or_denied: None,
                skipped: observed.then_some(status.skipped_processes),
                last_error: status.last_error.as_deref(),
            }
        }
        Page::TimerResolution => {
            let status = &runtime.feature_status.timer_resolution;
            FeatureStatusSummary {
                scanned: None,
                adjusted: None,
                protected_or_denied: None,
                skipped: None,
                last_error: status.last_error.as_deref(),
            }
        }
        _ => return None,
    };
    Some(summary)
}

#[cfg(test)]
mod tests;

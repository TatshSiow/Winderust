use super::dashboard_values::usage_percentage_label;
use super::navigation::Page;
use crate::activity::ActivityState;
use crate::backend::automation::{RuntimeFeatureStatus, RuntimeStatusSnapshot};
use crate::backend::dashboard_metrics::{PowerSourceReading, Sample, MAX_SAMPLE_GAP};
use crate::config::{PowerSourceProfile, Settings};
use crate::cpu_allocation::CpuAllocationSnapshot;
use crate::features::watchdog::memory_trim::MemoryTrimStatus;
use rust_i18n::t;
use std::time::Instant;

#[cfg(feature = "iced-ui")]
pub(crate) const RECENT_LOG_LIMIT: usize = 5;

pub(crate) struct DashboardStatus {
    pub source_label: &'static str,
    pub enabled_features: Option<Vec<(Page, String)>>,
}

pub(crate) fn dashboard_status(
    settings: &Settings,
    runtime: &RuntimeStatusSnapshot,
    sample: Sample,
    now: Instant,
) -> DashboardStatus {
    let (source, source_label, profile) = match sample.power_source {
        PowerSourceReading::Available(PowerSourceProfile::PluggedIn) => (
            PowerSourceProfile::PluggedIn,
            "power_source.plugged_in",
            settings,
        ),
        PowerSourceReading::Available(PowerSourceProfile::OnBattery) => (
            PowerSourceProfile::OnBattery,
            "power_source.on_battery",
            settings.battery_profile(),
        ),
        reading => {
            return DashboardStatus {
                source_label: match reading {
                    PowerSourceReading::Unavailable => "dashboard.power_source_unavailable",
                    _ => "dashboard.collecting",
                },
                enabled_features: None,
            };
        }
    };
    let activity = if settings.general.enabled {
        runtime.by_activity_state(source, &profile.by_activity, now)
    } else {
        ActivityState::Unknown
    };
    let sample = if sample
        .captured_at
        .is_some_and(|at| now.saturating_duration_since(at.instant) > MAX_SAMPLE_GAP)
    {
        Sample::default()
    } else {
        sample
    };
    DashboardStatus {
        source_label,
        enabled_features: Some(enabled_features(
            profile,
            source,
            &runtime.feature_status,
            &sample,
            activity,
        )),
    }
}

fn observation_pause_detail(failed: bool) -> String {
    t!(if failed {
        "common.error"
    } else {
        "sidebar_status.paused"
    })
    .into_owned()
}

fn cpu_allocation_detail(status: &CpuAllocationSnapshot) -> String {
    if status.observation_paused {
        observation_pause_detail(status.last_error.is_some())
    } else {
        t!(
            "dashboard.adjusted_count",
            count = status.adjusted_processes
        )
        .into_owned()
    }
}

fn priority_observation_detail(
    enabled: bool,
    paused: bool,
    failed: bool,
    adjusted: usize,
) -> String {
    if paused {
        observation_pause_detail(failed)
    } else if enabled {
        t!("dashboard.adjusted_count", count = adjusted).to_string()
    } else {
        t!("common.unknown").to_string()
    }
}

fn enabled_features(
    settings: &Settings,
    source: PowerSourceProfile,
    status: &RuntimeFeatureStatus,
    sample: &Sample,
    activity: ActivityState,
) -> Vec<(Page, String)> {
    let mut entries = Vec::new();
    macro_rules! feature {
        ($page:ident, $field:ident, $detail:expr) => {
            if settings.$field.enabled {
                entries.push((Page::$page, $detail));
            }
        };
    }
    feature!(
        ByFocus,
        by_focus,
        t!("common.rule_count", count = settings.by_focus.rules.len()).to_string()
    );
    feature!(
        ByRunningApp,
        by_running_app,
        status
            .by_running_app
            .active_process
            .clone()
            .unwrap_or_else(|| {
                t!(
                    "common.rule_count",
                    count = settings.by_running_app.rules.len()
                )
                .to_string()
            })
    );
    feature!(
        ByCpuLoad,
        by_cpu_load,
        usage_percentage_label(sample.cpu.percent)
    );
    feature!(
        ByActivity,
        by_activity,
        t!(match activity {
            ActivityState::Active => "dashboard.activity_active",
            ActivityState::Idle => "dashboard.activity_idle",
            ActivityState::Unknown => "dashboard.activity_unknown",
        })
        .to_string()
    );
    feature!(
        ByTime,
        by_time,
        t!("common.rule_count", count = settings.by_time.rules.len()).to_string()
    );
    if settings.adaptive_engine.adaptive_processor_power_enabled {
        entries.push((
            Page::AdaptiveProcessorPower,
            t!("common.enabled").into_owned(),
        ));
    }
    let cpu_limiter = &status.cpu_limiter;
    feature!(
        CpuLimiter,
        cpu_limiter,
        if cpu_limiter.observation_paused {
            observation_pause_detail(cpu_limiter.last_error.is_some())
        } else {
            t!(
                "dashboard.limited_count",
                count = cpu_limiter.limited_processes
            )
            .into_owned()
        }
    );
    feature!(
        CpuSetsSoft,
        cpu_sets_soft,
        cpu_allocation_detail(&status.cpu_sets_soft)
    );
    feature!(
        ProcessorAffinityHard,
        processor_affinity_hard,
        cpu_allocation_detail(&status.processor_affinity_hard)
    );
    feature!(
        InstanceBalancing,
        instance_balancing,
        t!(
            "dashboard.adjusted_count",
            count = status.instance_balancing.adjusted_processes
        )
        .to_string()
    );
    let efficiency = &status.efficiency_mode;
    feature!(
        EfficiencyMode,
        efficiency_mode,
        if efficiency.last_error.is_some() {
            t!("common.error").into_owned()
        } else if efficiency.unsupported
            || (efficiency.throttled_processes == 0 && efficiency.access_denied_processes > 0)
        {
            t!("sidebar_status.blocked").into_owned()
        } else if efficiency.observation_paused {
            t!("sidebar_status.paused").into_owned()
        } else if efficiency.enabled {
            t!(
                "dashboard.throttled_count",
                count = efficiency.throttled_processes
            )
            .into_owned()
        } else {
            t!("common.unknown").into_owned()
        }
    );
    feature!(
        AppSuspension,
        app_suspension,
        t!(
            "dashboard.suspended_count",
            count = status.app_suspension.suspended_processes
        )
        .to_string()
    );
    let adaptive = &status.adaptive_engine_process;
    feature!(
        AdaptiveEngine,
        adaptive_engine,
        if adaptive.waiting_for_power_source {
            t!(if adaptive.last_error.is_some() {
                "common.error"
            } else {
                "dashboard.power_source_unavailable"
            })
            .into_owned()
        } else if !settings.adaptive_engine_process.has_enabled_policies() {
            t!("common.enabled").into_owned()
        } else if adaptive.source != Some(source) {
            t!("common.unknown").into_owned()
        } else if adaptive.observation_paused {
            t!(if adaptive.last_error.is_some() {
                "common.error"
            } else {
                "adaptive_engine_process.process_policies_paused"
            })
            .into_owned()
        } else if !adaptive.enabled {
            t!("common.unknown").into_owned()
        } else {
            t!(
                "dashboard.adjusted_count",
                count = adaptive.adjusted_processes
            )
            .into_owned()
        }
    );
    let process_priority = &status.process_priority;
    feature!(
        ProcessPriority,
        process_priority,
        priority_observation_detail(
            process_priority.enabled,
            process_priority.observation_paused,
            process_priority.last_error.is_some(),
            process_priority.adjusted_processes
        )
    );
    let thread_priority = &status.thread_priority;
    feature!(
        ThreadPriority,
        thread_priority,
        priority_observation_detail(
            thread_priority.enabled,
            thread_priority.observation_paused,
            thread_priority.last_error.is_some(),
            thread_priority.adjusted_processes
        )
    );
    let dynamic_priority_boost = &status.dynamic_priority_boost;
    feature!(
        DynamicPriorityBoost,
        dynamic_priority_boost,
        priority_observation_detail(
            dynamic_priority_boost.enabled,
            dynamic_priority_boost.observation_paused,
            dynamic_priority_boost.last_error.is_some(),
            dynamic_priority_boost.adjusted_processes
        )
    );
    let io_priority = &status.io_priority;
    feature!(
        IoPriority,
        io_priority,
        priority_observation_detail(
            io_priority.enabled,
            io_priority.observation_paused,
            io_priority.last_error.is_some(),
            io_priority.adjusted_processes
        )
    );
    let gpu_priority = &status.gpu_priority;
    feature!(
        GpuPriority,
        gpu_priority,
        if gpu_priority.observation_paused {
            t!(if gpu_priority.last_error.is_some() {
                "common.error"
            } else {
                "sidebar_status.paused"
            })
            .to_string()
        } else if gpu_priority.enabled {
            t!(
                "dashboard.adjusted_count",
                count = gpu_priority.adjusted_processes
            )
            .to_string()
        } else {
            t!("common.unknown").to_string()
        }
    );
    let memory_priority = &status.memory_priority;
    feature!(
        MemoryPriority,
        memory_priority,
        priority_observation_detail(
            memory_priority.enabled,
            memory_priority.observation_paused,
            memory_priority.last_error.is_some(),
            memory_priority.adjusted_processes
        )
    );
    feature!(
        ResourceThresholds,
        resource_thresholds,
        t!(
            "common.rule_count",
            count = settings.resource_thresholds.rules.len()
        )
        .to_string()
    );
    let memory_trim = &status.memory_trim;
    feature!(
        MemoryTrim,
        memory_trim,
        match memory_trim.status {
            MemoryTrimStatus::Disabled | MemoryTrimStatus::AutomationDisabled
                if settings.general.enabled =>
            {
                t!("common.unknown").into_owned()
            }
            MemoryTrimStatus::ForegroundUnknown | MemoryTrimStatus::VisibleWindowsUnknown => {
                observation_pause_detail(false)
            }
            MemoryTrimStatus::WaitingForMemoryLoad { .. } => t!("common.waiting").into_owned(),
            MemoryTrimStatus::Error(_) => observation_pause_detail(true),
            _ => t!(
                "dashboard.trimmed_count",
                count = memory_trim.trimmed_processes
            )
            .into_owned(),
        }
    );
    feature!(
        SleepPrevention,
        sleep_prevention,
        t!(
            "common.rule_count",
            count = settings.sleep_prevention.rules.len()
        )
        .to_string()
    );
    feature!(
        KeepRunning,
        keep_running,
        t!(
            "common.rule_count",
            count = settings.keep_running.rules.len()
        )
        .to_string()
    );
    feature!(
        InstanceLimits,
        instance_limits,
        t!(
            "common.rule_count",
            count = settings.instance_limits.rules.len()
        )
        .to_string()
    );
    feature!(
        TimerResolution,
        timer_resolution,
        t!(
            "common.rule_count",
            count = settings.timer_resolution.rules.len()
        )
        .to_string()
    );
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::CpuUsageSnapshot;

    #[test]
    fn adaptive_engine_card_uses_cpu_counts_for_the_sampled_power_source() {
        let mut settings = Settings::default();
        settings.adaptive_engine.enabled = true;
        settings
            .adaptive_engine_process
            .cpu_pressure_restraint_enabled = true;
        let mut runtime = RuntimeFeatureStatus::default();
        runtime.adaptive_engine_process.enabled = true;
        runtime.adaptive_engine_process.adjusted_processes = 4;
        runtime.adaptive_engine_process.source = Some(PowerSourceProfile::OnBattery);
        for (source, detail) in [
            (PowerSourceProfile::PluggedIn, t!("common.unknown")),
            (
                PowerSourceProfile::OnBattery,
                t!("dashboard.adjusted_count", count = 4),
            ),
        ] {
            let cards = enabled_features(
                &settings,
                source,
                &runtime,
                &Sample::default(),
                ActivityState::Unknown,
            );
            assert!(cards.contains(&(Page::AdaptiveEngine, detail.into_owned())));
        }

        runtime.adaptive_engine_process.source = None;
        runtime.adaptive_engine_process.waiting_for_power_source = true;
        for (error, detail) in [
            (None, "dashboard.power_source_unavailable"),
            (Some("restore failed".into()), "common.error"),
        ] {
            runtime.adaptive_engine_process.last_error = error;
            let cards = enabled_features(
                &settings,
                PowerSourceProfile::PluggedIn,
                &runtime,
                &Sample::default(),
                ActivityState::Unknown,
            );
            assert!(cards.contains(&(Page::AdaptiveEngine, t!(detail).into_owned())));
        }
    }

    #[test]
    fn enabled_features_keep_order_details_and_independent_toggles() {
        use crate::application::navigation::feature_toggle;

        let pages = [
            Page::ByFocus,
            Page::ByRunningApp,
            Page::ByCpuLoad,
            Page::ByActivity,
            Page::ByTime,
            Page::AdaptiveProcessorPower,
            Page::CpuLimiter,
            Page::CpuSetsSoft,
            Page::ProcessorAffinityHard,
            Page::InstanceBalancing,
            Page::EfficiencyMode,
            Page::AppSuspension,
            Page::AdaptiveEngine,
            Page::ProcessPriority,
            Page::ThreadPriority,
            Page::DynamicPriorityBoost,
            Page::IoPriority,
            Page::GpuPriority,
            Page::MemoryPriority,
            Page::ResourceThresholds,
            Page::MemoryTrim,
            Page::SleepPrevention,
            Page::KeepRunning,
            Page::InstanceLimits,
            Page::TimerResolution,
        ];
        let mut settings = Settings::default();
        settings.general.enabled = true;
        settings.advanced.show_advanced_controls = true;
        settings.by_time.rules.clear();
        for page in pages {
            *feature_toggle(page).unwrap()(&mut settings) = true;
        }
        let mut status = RuntimeFeatureStatus::default();
        status.by_running_app.active_process = Some("example.exe".into());
        status.cpu_sets_soft.adjusted_processes = 7;
        status.instance_balancing.adjusted_processes = 2;
        status.app_suspension.suspended_processes = 3;
        status.memory_trim.status = MemoryTrimStatus::Active;
        let sample = Sample {
            cpu: CpuUsageSnapshot {
                percent: Some(42.5),
                ..Default::default()
            },
            ..Default::default()
        };
        let visible = |settings: &Settings| {
            enabled_features(
                settings,
                PowerSourceProfile::PluggedIn,
                &status,
                &sample,
                ActivityState::Active,
            )
        };
        let expected = visible(&settings);
        assert_eq!(
            expected.iter().map(|(page, _)| *page).collect::<Vec<_>>(),
            pages
        );
        for entry in [
            (Page::ByRunningApp, "example.exe".into()),
            (Page::ByCpuLoad, "42.5%".into()),
            (
                Page::ByActivity,
                t!("dashboard.activity_active").to_string(),
            ),
            (
                Page::CpuSetsSoft,
                t!("dashboard.adjusted_count", count = 7).to_string(),
            ),
            (
                Page::InstanceBalancing,
                t!("dashboard.adjusted_count", count = 2).to_string(),
            ),
            (
                Page::AppSuspension,
                t!("dashboard.suspended_count", count = 3).to_string(),
            ),
            (
                Page::MemoryTrim,
                t!("dashboard.trimmed_count", count = 0).to_string(),
            ),
        ] {
            assert!(expected.contains(&entry));
        }
        settings.general.enabled = false;
        settings.advanced.show_advanced_controls = false;
        assert_eq!(visible(&settings), expected);
        for page in pages {
            *feature_toggle(page).unwrap()(&mut settings) = false;
            assert_eq!(
                visible(&settings),
                expected
                    .iter()
                    .filter(|(listed, _)| *listed != page)
                    .cloned()
                    .collect::<Vec<_>>()
            );
            *feature_toggle(page).unwrap()(&mut settings) = true;
        }
        for page in pages {
            *feature_toggle(page).unwrap()(&mut settings) = false;
        }
        assert!(visible(&settings).is_empty());
    }
}

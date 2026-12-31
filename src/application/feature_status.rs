use super::SettingsEditor;
use crate::{
    application::workspace::WorkspaceStatus,
    config::{PowerSourceProfile, Settings},
    features::cpu_control::adaptive_engine_process::{
        game_requires_foreground, RestraintIdlePause, ZoneStatus,
    },
    metric_values::BottleneckState,
    process_values::AdaptiveRestraintState,
    runtime::automation::adaptive_engine::AdaptiveEngineProcessSnapshot,
};
use rust_i18n::t;

pub(crate) mod power_plan;

pub(crate) struct FeatureStatus {
    pub overview: Vec<StatusRow>,
    pub sections: Vec<StatusSection>,
}

pub(crate) struct StatusSection {
    pub title: &'static str,
    pub rows: Vec<StatusRow>,
}

pub(crate) enum StatusRow {
    Badge {
        label: &'static str,
        color: &'static str,
    },
    Muted(String),
    Metric {
        label: &'static str,
        value: String,
    },
    Detail {
        label: &'static str,
        value: String,
    },
    Pair {
        title: String,
        detail: String,
    },
}

fn section(title: &'static str, rows: Vec<StatusRow>) -> StatusSection {
    StatusSection { title, rows }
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
    Error,
    Inactive,
    Unknown,
}

impl FeatureRunState {
    fn status_keys(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Running => (
                "common.running",
                "feature_status.running_help",
                "common.applied",
            ),
            Self::Waiting => (
                "common.waiting",
                "feature_status.waiting_help",
                "common.waiting",
            ),
            Self::Paused => (
                "feature_status.paused",
                "feature_status.paused_help",
                "common.waiting",
            ),
            Self::Error => ("common.error", "feature_status.error_help", "common.error"),
            Self::Inactive => (
                "common.inactive",
                "feature_status.inactive_help",
                "common.inactive",
            ),
            Self::Unknown => (
                "common.unknown",
                "feature_status.unknown_help",
                "common.unknown",
            ),
        }
    }
}

pub(crate) fn adaptive_engine_status(
    editor: &SettingsEditor,
    runtime: &WorkspaceStatus,
    current_source: Option<PowerSourceProfile>,
) -> FeatureStatus {
    let snapshot = &runtime.feature_status.adaptive_engine_process;
    let saved = editor.persisted();
    let settings = if current_source.or(snapshot.source) == Some(PowerSourceProfile::OnBattery) {
        saved.battery_profile()
    } else {
        saved
    };
    let adaptive = Some(snapshot).filter(|snapshot| {
        if snapshot.waiting_for_power_source {
            current_source.is_none() || snapshot.last_error.is_some()
        } else {
            snapshot.source.is_some()
                && current_source.is_none_or(|source| snapshot.source == Some(source))
        }
    });
    let observed = adaptive.filter(|status| status.enabled && !status.observation_paused);
    let enabled = settings.general.enabled && settings.adaptive_engine.enabled;
    let available = runtime.generation != 0;
    let game_pass = adaptive.filter(|pass| {
        available
            && enabled
            && pass.enabled
            && !pass.waiting_for_power_source
            && (!pass.observation_paused || pass.game_identity_unknown)
            && runtime.worker_error.is_none()
            && settings.adaptive_engine_process.has_enabled_policies()
            && game_requires_foreground(settings)
    });
    let state = run_state(settings, runtime, adaptive, observed);
    let (state_label, fallback, color) = state.status_keys();
    let reason = if state == FeatureRunState::Paused && snapshot.waiting_for_power_source {
        "dashboard.power_source_unavailable"
    } else if state == FeatureRunState::Paused
        && game_pass.is_some_and(|pass| pass.game_identity_unknown)
    {
        "adaptive_game.identity_unknown"
    } else {
        fallback
    };
    let mut overview = vec![
        StatusRow::Badge {
            label: state_label,
            color,
        },
        StatusRow::Muted(t!(reason).into_owned()),
    ];
    if let Some(error) = adaptive.and_then(|status| status.last_error.as_deref()) {
        overview.push(detail_row("feature_status.current_error", error.to_owned()));
    }
    let observed = observed.filter(|_| available);
    let configured = enabled
        && settings
            .adaptive_engine_process
            .cpu_pressure_restraint_enabled;
    if let Some(pass) =
        game_pass.filter(|pass| !pass.observation_paused && !pass.game_identity_unknown)
    {
        let matched = pass.game_match.filter(|_| pass.scanned_processes != 0);
        let outcome = match matched {
            Some((pid, busy, recovery)) => t!(
                "adaptive_game.last_match",
                pid = pid,
                busy = busy,
                recovery = recovery
            ),
            None if pass.scanned_processes == 0 => t!("adaptive_game.not_evaluated"),
            None => t!("adaptive_game.no_override"),
        };
        overview.push(detail_row("adaptive_game.title", outcome.into_owned()));
        if matched.is_some() && configured && pass.restraint_idle_pause.is_none() {
            let owners = match (
                pass.restraint_yielded_to_priority,
                pass.restraint_yielded_to_efficiency,
            ) {
                (true, true) => Some(format!(
                    "{} · {}",
                    t!("nav.process_priority"),
                    t!("nav.efficiency_mode")
                )),
                (true, false) => Some(t!("nav.process_priority").into_owned()),
                (false, true) => Some(t!("nav.efficiency_mode").into_owned()),
                (false, false) => None,
            };
            if let Some(owners) = owners {
                overview.push(detail_row("adaptive_game.restraint_precedence", owners));
            }
        }
    }
    let mut panel = FeatureStatus {
        overview,
        sections: vec![section(
            "common.process_activity",
            vec![
                metric(
                    "common.scanned_processes",
                    count(observed.map(|status| status.scanned_processes)),
                ),
                metric(
                    "common.adjusted_processes",
                    count(observed.map(|status| status.adjusted_processes)),
                ),
                metric("common.protected_or_denied_processes", count(None)),
                metric(
                    "common.skipped_processes",
                    count(observed.map(|status| status.skipped_processes)),
                ),
            ],
        )],
    };
    let observed = adaptive.filter(|status| available && configured && status.enabled);
    let idle_pause = observed
        .filter(|_| settings.adaptive_engine_process.pause_restraint_when_idle)
        .and_then(|status| status.restraint_idle_pause);
    let verified_available =
        idle_pause.is_none() && observed.is_some_and(|status| !status.observation_paused);
    panel.sections.extend(adaptive_restraint_section(
        snapshot,
        configured,
        verified_available,
        idle_pause,
    ));

    let zones_enabled = enabled
        && settings
            .adaptive_engine_process
            .dynamic_resource_zones_enabled;
    let zones = adaptive.map(|status| &status.zones);
    let waits_for_source =
        zones_enabled && adaptive.is_some_and(|status| status.waiting_for_power_source);
    let (key, color) = match zones.map(|zones| zones.status) {
        _ if waits_for_source => ("feature_status.paused", "common.waiting"),
        None if zones_enabled => ("common.unknown", "common.unknown"),
        None | Some(ZoneStatus::Disabled) => ("common.inactive", "common.inactive"),
        Some(ZoneStatus::Waiting) => ("common.waiting", "common.waiting"),
        Some(ZoneStatus::Applying) => ("adaptive_engine_process.zone_applying", "common.waiting"),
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
            Some(status) if status.observation_paused => "feature_status.paused",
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
        readings.push(detail_row("feature_status.current_error", error.to_owned()));
    }
    panel
        .sections
        .push(section("adaptive_engine.bottleneck_classifier", readings));
    panel
}

fn run_state(
    settings: &Settings,
    runtime: &WorkspaceStatus,
    adaptive: Option<&AdaptiveEngineProcessSnapshot>,
    observed: Option<&AdaptiveEngineProcessSnapshot>,
) -> FeatureRunState {
    let worker_error = runtime.worker_error.is_some();
    let process_error = adaptive.is_some_and(|status| status.last_error.is_some());
    if runtime
        .feature_status
        .adaptive_engine_process
        .waiting_for_power_source
    {
        return if worker_error || process_error {
            FeatureRunState::Error
        } else {
            FeatureRunState::Paused
        };
    }
    if !settings.general.enabled || !settings.adaptive_engine.enabled {
        return FeatureRunState::Inactive;
    }
    if worker_error {
        return FeatureRunState::Error;
    }
    if runtime.generation == 0 {
        return FeatureRunState::Unknown;
    }
    if process_error {
        return FeatureRunState::Error;
    }
    if settings.adaptive_engine_process.has_enabled_policies() {
        match adaptive {
            Some(status) if status.observation_paused => return FeatureRunState::Paused,
            Some(status) if status.enabled => {}
            _ => return FeatureRunState::Unknown,
        }
    }
    if observed.is_some_and(|status| status.adjusted_processes > 0) {
        FeatureRunState::Running
    } else {
        FeatureRunState::Waiting
    }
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
        let (name, pid) = row.display_identity();
        details.push(StatusRow::Pair {
            title: format!("{name} ({pid})"),
            detail: t!(key).into_owned(),
        });
    }
    Some(section("adaptive_engine.cpu_pressure", details))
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

#[cfg(test)]
mod tests;

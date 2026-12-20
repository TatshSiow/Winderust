use std::path::Path;

use rust_i18n::t;

use crate::{
    application::priority_control::{Kind, Value},
    config::{
        ProcessDynamicPriorityBoostSetting, ProcessGpuPrioritySetting, ProcessGuardSettings,
        ProcessIoPrioritySetting, ProcessMemoryPrioritySetting, ProcessPrioritySetting,
        ProcessThreadPrioritySetting,
    },
    foreground::{ProcessActionTarget, ProcessActionTargetError, ProcessInfo},
    memory_units::MEBIBYTE,
    runtime::automation::{
        ProcessControlActionReceiver, ProcessListSetting, RuntimeCommandError, RuntimeHandle,
    },
};

pub(crate) mod commands;
pub(crate) mod menu;
mod ordering;
mod priorities;
#[cfg(test)]
mod profile;
mod sampling;

pub(crate) use priorities::{PriorityRequest, PriorityState};
pub(crate) use sampling::{sample_preview, LiveSampler, LiveSnapshot, Preview, Snapshot};
#[cfg(test)]
pub(crate) use sampling::{Population, PreviewRow};

fn snapshot_target(
    p: &ProcessInfo,
    guard: &ProcessGuardSettings,
) -> Result<ProcessActionTarget, ProcessActionTargetError> {
    if protected(p, guard) || p.id == std::process::id() {
        return Err(ProcessActionTargetError::ProtectedProcess);
    }
    property_target(p)
}

fn request_priority(
    runtime: &RuntimeHandle,
    value: Value,
    restore: bool,
    targets: impl FnOnce() -> Vec<Result<ProcessActionTarget, ProcessActionTargetError>>,
) -> Result<ProcessControlActionReceiver, RuntimeCommandError> {
    let unsupported =
        || RuntimeCommandError::InvalidRequest(t!("process_list.no_action_targets").into_owned());
    let setting = match value {
        Value::Process(value) => ProcessListSetting::ProcessPriority(value),
        Value::Thread(value) => ProcessListSetting::ThreadPriority(value),
        Value::Io(value) => {
            ProcessListSetting::IoPriority(value.priority().ok_or_else(unsupported)?)
        }
        Value::Gpu(value) => {
            ProcessListSetting::GpuPriority(value.priority().ok_or_else(unsupported)?)
        }
        Value::Memory(value) => {
            ProcessListSetting::MemoryPriority(value.priority().ok_or_else(unsupported)?)
        }
        Value::DynamicBoost(value) => {
            ProcessListSetting::dynamic_priority_boost(value).ok_or_else(unsupported)?
        }
    };
    if restore {
        runtime.request_restore_process_list_setting(targets(), setting)
    } else {
        runtime.request_process_list_setting(targets(), setting)
    }
}

fn property_target(p: &ProcessInfo) -> Result<ProcessActionTarget, ProcessActionTargetError> {
    let (path, creation_time) = observed_identity(p)?;
    Ok(ProcessActionTarget {
        id: p.id,
        name: p.name.clone(),
        executable_path: path.to_owned(),
        creation_time,
        session_id: p.session_id,
        is_service_account: p.is_service_account,
    })
}
fn observed_identity(p: &ProcessInfo) -> Result<(&Path, u64), ProcessActionTargetError> {
    p.image_path
        .as_deref()
        .filter(|p| p.is_absolute())
        .zip(p.creation_time)
        .ok_or(ProcessActionTargetError::IdentityUnavailable)
}
pub(crate) fn protected(p: &ProcessInfo, guard: &ProcessGuardSettings) -> bool {
    p.is_critical == Some(true) || guard.excludes(&p.name)
}
pub(crate) fn compare_process_names(left: &str, right: &str) -> std::cmp::Ordering {
    if left.is_ascii() && right.is_ascii() {
        left.bytes()
            .map(|byte| byte.to_ascii_lowercase())
            .cmp(right.bytes().map(|byte| byte.to_ascii_lowercase()))
    } else {
        left.to_lowercase().cmp(&right.to_lowercase())
    }
}
fn inaccessible(p: &ProcessInfo, guard: &ProcessGuardSettings) -> bool {
    p.image_path.is_none()
        || p.id == 0
        || p.id == std::process::id()
        || !p.can_set_information
        || p.is_critical.is_none()
        || protected(p, guard)
}
pub(crate) fn live_action_available(p: &ProcessInfo, guard: &ProcessGuardSettings) -> bool {
    !inaccessible(p, guard) && observed_identity(p).is_ok()
}
pub(crate) fn format_memory_usage(bytes: u64, total: Option<u64>, percentage: bool) -> String {
    if percentage {
        match total.filter(|total| *total > 0) {
            Some(total) => format!("{:.1}%", bytes as f64 / total as f64 * 100.0),
            None => t!("common.unknown").to_string(),
        }
    } else {
        format_mebibytes(bytes)
    }
}

pub(crate) fn format_mebibytes(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / MEBIBYTE as f64)
}

#[cfg(test)]
#[test]
fn working_set_uses_mebibytes_or_percentage_of_physical_ram() {
    assert_eq!(format_memory_usage(MEBIBYTE, None, false), "1.0 MiB");
    assert_eq!(
        format_memory_usage(MEBIBYTE, Some(2 * MEBIBYTE), true),
        "50.0%"
    );
}

/// An unsigned key with the same order as `f32::total_cmp`, including signed zero.
pub(crate) fn percentage_sort_key(value: f32) -> u32 {
    let bits = value.to_bits();
    if value.is_sign_negative() {
        !bits
    } else {
        bits ^ (1 << 31)
    }
}

#[cfg(test)]
#[test]
fn percentage_keys_preserve_total_order() {
    let values = [
        -f32::NAN,
        f32::NEG_INFINITY,
        -1.0,
        -0.0,
        0.0,
        1.0,
        f32::INFINITY,
        f32::NAN,
        f32::from_bits(0x7fc0_0001),
    ];
    for left in values {
        for right in values {
            assert_eq!(
                percentage_sort_key(left).cmp(&percentage_sort_key(right)),
                left.total_cmp(&right)
            );
        }
    }
}

pub(crate) fn format_cpu_time(ticks_100ns: u64) -> String {
    let seconds = ticks_100ns / 10_000_000;
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

#[derive(Default)]
pub(crate) struct CurrentControls {
    pub(crate) priorities: Vec<Value>,
    pub(crate) efficiency_mode: Option<bool>,
    pub(crate) affinity_mask: Option<usize>,
}

pub(crate) fn read_current(
    processes: &[ProcessInfo],
    allow: bool,
    guard: &ProcessGuardSettings,
) -> CurrentControls {
    use crate::platform::windows::process_properties::{
        current_efficiency_mode, current_process_affinity, current_process_gpu_priority,
        ProcessProperties, ThreadInventory,
    };

    // Confirmation reopens each target. Neither Dashboard values nor its handles
    // establish command eligibility. Keep independent per-field short circuiting.
    let observed: Vec<_> = processes.iter().map(property_target).collect();
    let open = |target: &ProcessActionTarget| ProcessProperties::open(target, allow).ok();
    let priority = shared_value(&observed, |target| {
        open(target)?.priority().ok().map(Value::Process)
    });
    let efficiency_mode = shared_value(&observed, |target| {
        current_efficiency_mode(target, allow).ok()
    });
    let affinity_mask = shared_value(&observed, |target| {
        current_process_affinity(target, allow).ok()
    });
    let mut threads = ThreadInventory::default();
    let priorities = [
        priority,
        shared_value(&observed, |target| {
            open(target)?
                .thread_priority(&mut threads)
                .ok()
                .flatten()
                .map(Value::Thread)
        }),
        shared_value(&observed, |target| {
            open(target)?.io_priority().ok().map(Value::Io)
        }),
        shared_value(&observed, |target| {
            current_process_gpu_priority(target, allow, guard)
                .ok()
                .map(Value::Gpu)
        }),
        shared_value(&observed, |target| {
            open(target)?.memory_priority().ok().map(Value::Memory)
        }),
        shared_value(&observed, |target| {
            open(target)?
                .dynamic_priority_boost()
                .ok()
                .map(Value::DynamicBoost)
        }),
    ]
    .into_iter()
    .flatten()
    .collect();
    CurrentControls {
        priorities,
        efficiency_mode,
        affinity_mask,
    }
}

pub(crate) fn shared_value<T: Eq>(
    targets: &[Result<ProcessActionTarget, ProcessActionTargetError>],
    mut read: impl FnMut(&ProcessActionTarget) -> Option<T>,
) -> Option<T> {
    let (first, remaining) = targets.split_first()?;
    let first = read(first.as_ref().ok()?)?;
    for target in remaining {
        if read(target.as_ref().ok()?)? != first {
            return None;
        }
    }
    Some(first)
}

pub(crate) fn value_kind(v: Value) -> Kind {
    match v {
        Value::Process(_) => Kind::Process,
        Value::Thread(_) => Kind::Thread,
        Value::Io(_) => Kind::Io,
        Value::Gpu(_) => Kind::Gpu,
        Value::Memory(_) => Kind::Memory,
        Value::DynamicBoost(_) => Kind::DynamicBoost,
    }
}
pub(crate) fn is_default(v: Value) -> bool {
    matches!(
        v,
        Value::Process(ProcessPrioritySetting::Default)
            | Value::Thread(ProcessThreadPrioritySetting::Default)
            | Value::Io(ProcessIoPrioritySetting::Default)
            | Value::Gpu(ProcessGpuPrioritySetting::Default)
            | Value::Memory(ProcessMemoryPrioritySetting::Default)
            | Value::DynamicBoost(ProcessDynamicPriorityBoostSetting::Default)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_requests_validate_before_capture_and_keep_restore_distinct() {
        use crate::{
            application::settings::RuntimeSettingsSnapshot,
            config::{Settings, SettingsRevision},
        };
        use std::time::Duration;

        let mut settings = Settings::default();
        settings.general.enabled = false;
        let runtime = RuntimeHandle::start(&RuntimeSettingsSnapshot {
            value: settings.into(),
            persisted_revision: SettingsRevision::initial(),
            runtime_revision: SettingsRevision::initial(),
        });
        for value in [
            Value::Io(ProcessIoPrioritySetting::Default),
            Value::Gpu(ProcessGpuPrioritySetting::Default),
            Value::Memory(ProcessMemoryPrioritySetting::Default),
            Value::DynamicBoost(ProcessDynamicPriorityBoostSetting::Default),
        ] {
            for restore in [false, true] {
                let result =
                    request_priority(&runtime, value, restore, || panic!("captured targets"));
                assert!(matches!(
                    result,
                    Err(RuntimeCommandError::InvalidRequest(message))
                        if message == t!("process_list.no_action_targets")
                ));
            }
        }

        let submit = |restore| {
            request_priority(
                &runtime,
                Value::DynamicBoost(ProcessDynamicPriorityBoostSetting::Enabled),
                restore,
                Vec::new,
            )
            .expect("queue priority request")
            .recv_timeout(Duration::from_secs(2))
            .expect("priority reply")
        };
        assert!(submit(false).expect("empty batch").results.is_empty());
        assert!(matches!(
            submit(true),
            Err(RuntimeCommandError::InvalidRequest(message))
                if message == t!("process_list.no_override_to_restore")
        ));
        runtime.shutdown().expect("stop test runtime");
    }

    #[test]
    #[ignore = "profiles live Process List reads with both GPU columns enabled"]
    fn profile_live_process_list_refresh() {
        use crate::config::ProcessListColumn as Column;
        profile_priorities("hidden", &[]);
        for column in Column::PRIORITY {
            profile_priorities(&format!("{column:?}"), &[column]);
        }
        profile_priorities("all", &Column::PRIORITY);
    }

    fn profile_priorities(mode: &str, columns: &[crate::config::ProcessListColumn]) {
        let mut settings = crate::config::Settings::default();
        settings.process_list.priority_columns = columns.to_vec();
        let mut sampler = LiveSampler::default();
        for round in 0..=24 {
            let request = PriorityRequest::from_settings(&settings);
            let start = std::time::Instant::now();
            let (snapshot, timings) = profile::sample(&mut sampler, request);
            let elapsed = start.elapsed();
            let snapshot = snapshot.expect("Process List refresh");
            assert!(snapshot.priorities.keys().all(|(_, c)| columns.contains(c)));
            let population = snapshot.population;
            let usage = &population.gpu_usage;
            let memory = &population.gpu_memory;
            assert!(population.samples.contains_key(&std::process::id()));
            if round == 0 {
                assert!(usage.is_empty(), "GPU Usage is priming");
                assert!(snapshot.cpu.is_empty(), "CPU Usage has no previous sample");
            }
            assert!(usage
                .keys()
                .chain(memory.keys())
                .all(|pid| population.samples.contains_key(pid)));
            let gpu_pids = usage.len()
                + memory
                    .keys()
                    .filter(|&pid| !usage.contains_key(pid))
                    .count();
            let residual = elapsed.saturating_sub(
                timings.catalog
                    + timings.gpu_usage
                    + timings.gpu_memory
                    + timings.resources
                    + timings.cpu_delta
                    + timings.priorities,
            );
            println!(
                "refresh={round} us={} processes={} samples={} cpu={} gpu_pids={gpu_pids} \
                 catalog_us={} gpu_usage_us={} gpu_memory_us={} resources_us={} cpu_delta_us={} residual_us={} \
                 gpu_usage_pids={} gpu_memory_pids={} priorities={mode} priority_us={} readings={}",
                elapsed.as_micros(),
                population.processes.len(),
                population.samples.len(),
                snapshot.cpu.len(),
                timings.catalog.as_micros(),
                timings.gpu_usage.as_micros(),
                timings.gpu_memory.as_micros(),
                timings.resources.as_micros(),
                timings.cpu_delta.as_micros(),
                residual.as_micros(),
                usage.len(),
                memory.len(),
                timings.priorities.as_micros(),
                snapshot.priorities.len()
            );
        }
    }

    #[test]
    fn stop_rejects_an_incomplete_group_before_submitting_tree_intent_or_termination() {
        use super::commands::{Command, TestSession};
        use crate::application::SettingsEditor;

        let mut settings = crate::config::Settings::default();
        settings.general.enabled = false;
        let session = TestSession::new(&mut SettingsEditor::with_settings(settings));
        // A closed intake would report RuntimeStopped if either submission came first.
        session.shutdown().unwrap();
        let root = ProcessInfo {
            id: 42,
            name: "worker.exe".into(),
            image_path: Some(r"C:\Apps\worker.exe".into()),
            creation_time: Some(7),
            parent_id: None,
            session_id: Some(1),
            user_name: None,
            is_service_account: Some(false),
            is_critical: Some(false),
            can_set_information: true,
        };
        let mut missing = root.clone();
        missing.id += 1;
        missing.creation_time = None;
        for tree in [false, true] {
            let job = session.commands().prepare(
                Command::Stop { tree },
                vec![root.clone(), missing.clone()],
                &ProcessGuardSettings::default(),
            );
            assert_eq!(
                job(),
                Err(ProcessActionTargetError::IdentityUnavailable.to_string())
            );
        }
    }

    #[test]
    fn guarded_audio_process_exposes_only_an_identified_readback_target() {
        let mut process = ProcessInfo {
            id: 42,
            name: "audiodg.exe".into(),
            image_path: Some(r"C:\Windows\System32\audiodg.exe".into()),
            creation_time: Some(7),
            parent_id: None,
            session_id: Some(0),
            user_name: None,
            is_service_account: Some(true),
            is_critical: None,
            can_set_information: false,
        };
        assert_eq!(property_target(&process).unwrap().creation_time, 7);
        let mut guard = ProcessGuardSettings::default();
        assert!(!live_action_available(&process, &guard));
        assert!(matches!(
            snapshot_target(&process, &guard),
            Err(ProcessActionTargetError::ProtectedProcess)
        ));
        guard.set_enabled("audiodg.exe", false);
        assert!(!live_action_available(&process, &guard));
        process.can_set_information = true;
        process.is_critical = Some(false);
        assert!(live_action_available(&process, &guard));
        assert!(snapshot_target(&process, &guard).is_ok());
        process.is_critical = Some(true);
        assert!(!live_action_available(&process, &guard));
        assert!(snapshot_target(&process, &guard).is_err());
        process.creation_time = None;
        assert!(property_target(&process).is_err());
    }
}

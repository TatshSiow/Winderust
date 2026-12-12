use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::Arc,
};

use rust_i18n::t;

use crate::{
    application::priority_control::{Kind, Value},
    config::{
        ProcessDynamicPriorityBoostSetting, ProcessGpuPrioritySetting, ProcessGuardSettings,
        ProcessIoPrioritySetting, ProcessMemoryPrioritySetting, ProcessPrioritySetting,
        ProcessThreadPrioritySetting,
    },
    foreground::{
        self, ProcessActionTarget, ProcessActionTargetError, ProcessInfo, ProcessResourceSample,
    },
    memory_units::MEBIBYTE,
    platform::windows::{
        gpu_memory::{GpuMemorySample, GpuMemorySampler},
        gpu_usage::GpuUsageQuery,
    },
};

#[derive(Debug, Clone)]
pub(crate) struct Population {
    pub(crate) processes: Vec<ProcessInfo>,
    pub(crate) samples: Arc<BTreeMap<u32, ProcessResourceSample>>,
    pub(crate) gpu_memory: BTreeMap<u32, GpuMemorySample>,
    pub(crate) gpu_usage: HashMap<u32, f32>,
    pub(crate) total_memory_bytes: Option<u64>,
}

pub(crate) fn snapshot_target(
    p: &ProcessInfo,
    guard: &ProcessGuardSettings,
) -> Result<ProcessActionTarget, ProcessActionTargetError> {
    if protected(p, guard) || p.id == std::process::id() {
        return Err(ProcessActionTargetError::ProtectedProcess);
    }
    property_target(p)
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

fn sample_gpu_usage(query: &mut Option<GpuUsageQuery>) -> Option<HashMap<u32, f32>> {
    let priming = query.is_none();
    if priming {
        *query = GpuUsageQuery::open().ok();
    }
    match query.as_mut()?.sample_processes() {
        Ok(samples) if !priming => samples,
        Ok(_) => None,
        Err(_) => {
            *query = None;
            None
        }
    }
}

pub(crate) fn load_population(
    gpu_memory_sampler: Option<&mut GpuMemorySampler>,
    gpu_usage_query: Option<&mut Option<GpuUsageQuery>>,
) -> Result<Population, String> {
    let (processes, samples, gpu_memory, gpu_usage) =
        if gpu_memory_sampler.is_some() || gpu_usage_query.is_some() {
            let processes = foreground::list_processes_with_paths()?;
            let mut gpu_usage = gpu_usage_query
                .and_then(sample_gpu_usage)
                .unwrap_or_default();
            let mut gpu_memory = gpu_memory_sampler
                .and_then(GpuMemorySampler::sample)
                .unwrap_or_default();
            let samples = foreground::sample_process_resources(
                &processes,
                foreground::ProcessResourceSampling::WithEfficiencyMode,
            );
            retain_verified_gpu_samples(&samples, &mut gpu_usage, &mut gpu_memory);
            (processes, samples, gpu_memory, gpu_usage)
        } else {
            let (processes, samples) = foreground::process_list::list_processes_with_resources()?;
            (processes, samples, BTreeMap::new(), HashMap::new())
        };
    Ok(Population {
        total_memory_bytes: crate::dashboard_metrics::sample_memory_usage().total_physical_bytes,
        processes,
        samples: Arc::new(samples),
        gpu_memory,
        gpu_usage,
    })
}

fn retain_verified_gpu_samples(
    samples: &BTreeMap<u32, ProcessResourceSample>,
    gpu_usage: &mut HashMap<u32, f32>,
    gpu_memory: &mut BTreeMap<u32, GpuMemorySample>,
) {
    // Resource sampling after the GPU reads verifies the catalog's PID and creation time.
    gpu_usage.retain(|pid, _| samples.contains_key(pid));
    gpu_memory.retain(|pid, _| samples.contains_key(pid));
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
    use crate::control::dynamic_priority_boost::{
        current_dynamic_priority_boost_state, DynamicPriorityBoostState,
    };
    use crate::control::priority_efficiency::{current_efficiency_mode, current_process_priority};

    use crate::control::{
        gpu_priority::current_process_gpu_priority,
        io_priority::current_process_io_priority,
        memory_priority::current_process_memory_priority,
        thread_priority::{current_process_thread_priority, ThreadInventory},
    };

    let observed: Vec<_> = processes.iter().map(property_target).collect();
    let priority = shared_value(&observed, |target| {
        current_process_priority(target, allow)
            .ok()
            .map(Value::Process)
    });
    let efficiency_mode = shared_value(&observed, |target| {
        current_efficiency_mode(target, allow).ok()
    });
    let affinity_mask = shared_value(&observed, |target| {
        crate::control::cpu_allocation::current_process_affinity(target, allow).ok()
    });
    let mut threads = ThreadInventory::default();
    let priorities = [
        priority,
        shared_value(&observed, |target| {
            current_process_thread_priority(target, allow, &mut threads)
                .ok()
                .flatten()
                .map(Value::Thread)
        }),
        shared_value(&observed, |target| {
            current_process_io_priority(target, allow)
                .ok()
                .map(|value| Value::Io(value.into()))
        }),
        shared_value(&observed, |target| {
            current_process_gpu_priority(target, allow, guard)
                .ok()
                .map(|value| Value::Gpu(value.into()))
        }),
        shared_value(&observed, |target| {
            current_process_memory_priority(target, allow)
                .ok()
                .map(|value| Value::Memory(value.into()))
        }),
        shared_value(&observed, |target| {
            current_dynamic_priority_boost_state(target, allow)
                .ok()
                .map(|value| {
                    Value::DynamicBoost(match value {
                        DynamicPriorityBoostState::Enabled => {
                            ProcessDynamicPriorityBoostSetting::Enabled
                        }
                        DynamicPriorityBoostState::Disabled => {
                            ProcessDynamicPriorityBoostSetting::Disabled
                        }
                    })
                })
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
    use crate::cpu::ProcessCpuSample;
    use std::time::Instant;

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

    #[test]
    fn both_gpu_metrics_require_a_verified_catalog_process() {
        let current = 24;
        let unverified = 48;
        let samples = BTreeMap::from([(
            current,
            ProcessResourceSample {
                cpu: ProcessCpuSample {
                    cpu_time_100ns: 0,
                    sampled_at: Instant::now(),
                },
                creation_time: 10,
                working_set_bytes: None,
                private_commit_bytes: None,
                efficiency_mode: None,
            },
        )]);
        let memory = GpuMemorySample {
            dedicated_bytes: Some(32_768),
            shared_bytes: Some(4_096),
        };
        let mut gpu_usage = HashMap::from([(current, 12.5), (unverified, 90.0)]);
        let mut gpu_memory = BTreeMap::from([(current, memory), (unverified, memory)]);

        retain_verified_gpu_samples(&samples, &mut gpu_usage, &mut gpu_memory);

        assert_eq!(gpu_usage, HashMap::from([(current, 12.5)]));
        assert_eq!(gpu_memory, BTreeMap::from([(current, memory)]));
    }
}

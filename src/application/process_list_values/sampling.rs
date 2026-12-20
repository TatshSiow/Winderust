use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

use foldhash::fast::RandomState;

use crate::{
    cpu::{process_cpu_usage_batch, ProcessCpuSample},
    foreground::{self, ProcessInfo, ProcessResourceSample},
    platform::windows::{gpu_memory::GpuMemorySampler, gpu_usage::GpuUsageQuery},
    process_values::GpuMemorySample,
};

use super::priorities::{PriorityReadings, PriorityRequest};
#[cfg(test)]
use super::profile;

pub(crate) struct Preview(pub(crate) Result<Vec<PreviewRow>, String>);

pub(crate) struct PreviewRow {
    pub(crate) name: String,
    pub(crate) search_name: String,
    pub(crate) pid: u32,
}

impl PreviewRow {
    pub(crate) fn new(name: String, pid: u32) -> Self {
        let search_name = name.to_lowercase();
        Self {
            name,
            search_name,
            pid,
        }
    }
}

pub(crate) fn sample_preview() -> Preview {
    Preview(
        foreground::process_list::list_process_entries().map(|processes| {
            let mut rows: Vec<_> = processes
                .into_iter()
                .map(|process| PreviewRow::new(process.name, process.id))
                .collect();
            rows.sort_unstable_by(|left, right| {
                left.search_name
                    .cmp(&right.search_name)
                    .then_with(|| left.pid.cmp(&right.pid))
            });
            rows
        }),
    )
}

#[derive(Debug, Clone)]
pub(crate) struct Population {
    pub(crate) processes: Vec<ProcessInfo>,
    pub(crate) samples: Arc<BTreeMap<u32, ProcessResourceSample>>,
    pub(crate) gpu_memory: BTreeMap<u32, GpuMemorySample>,
    pub(crate) gpu_usage: HashMap<u32, f32>,
    pub(crate) total_memory_bytes: Option<u64>,
}

#[derive(Default)]
pub(crate) struct LiveSampler {
    gpu_usage_query: Option<GpuUsageQuery>,
    gpu_memory: GpuMemorySampler,
    previous: Option<Arc<BTreeMap<u32, ProcessResourceSample>>>,
}

pub(crate) type LiveSnapshot = Result<Snapshot, String>;

pub(crate) struct Snapshot {
    pub(crate) population: Population,
    pub(crate) cpu: HashMap<u32, f32, RandomState>,
    pub(crate) priority_request: PriorityRequest,
    pub(crate) priorities: PriorityReadings,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("Initial GPU Memory requires a Process List sample.")]
pub(crate) struct MissingInitialRows;

impl LiveSampler {
    pub(crate) fn sample_initial_rows(
        &mut self,
        gpu_usage: bool,
        gpu_memory: bool,
        priorities: &PriorityRequest,
    ) -> Option<LiveSnapshot> {
        (self.previous.is_none() && (gpu_usage || gpu_memory))
            .then(|| self.sample(false, false, priorities.clone()))
    }

    pub(crate) fn sample_initial_gpu_memory(
        &mut self,
        gpu_usage: bool,
        gpu_memory: bool,
    ) -> Result<BTreeMap<u32, GpuMemorySample>, MissingInitialRows> {
        let samples = self.previous.as_deref().ok_or(MissingInitialRows)?;
        if gpu_usage {
            // The first GPU Usage collection establishes the baseline for the next refresh.
            let _ = sample_gpu_usage(&mut self.gpu_usage_query);
        }
        let mut memory = if gpu_memory {
            self.gpu_memory.sample().unwrap_or_default()
        } else {
            BTreeMap::new()
        };
        retain_initial_gpu_memory(&mut memory, samples, |pid| {
            foreground::process_list::process_cpu_times(pid).map(|(created, _)| created)
        });
        Ok(memory)
    }

    pub(crate) fn sample(
        &mut self,
        gpu_usage: bool,
        gpu_memory: bool,
        priority_request: PriorityRequest,
    ) -> LiveSnapshot {
        if !gpu_usage {
            self.gpu_usage_query = None;
        }
        if !gpu_memory {
            self.gpu_memory = GpuMemorySampler::default();
        }
        let population = load_population(
            gpu_memory.then_some(&mut self.gpu_memory),
            gpu_usage.then_some(&mut self.gpu_usage_query),
        )?;
        #[cfg(test)]
        profile::start_stage();
        let cpu = self.sample_cpu(&population.samples, process_cpu_usage_batch());
        #[cfg(test)]
        profile::mark(|timings, elapsed| timings.cpu_delta = elapsed);
        let priorities = priority_request.sample(&population);
        #[cfg(test)]
        profile::mark(|timings, elapsed| timings.priorities = elapsed);
        Ok(Snapshot {
            population,
            cpu,
            priority_request,
            priorities,
        })
    }

    fn sample_cpu(
        &mut self,
        samples: &Arc<BTreeMap<u32, ProcessResourceSample>>,
        measure: impl FnMut(ProcessCpuSample, ProcessCpuSample) -> Option<f32>,
    ) -> HashMap<u32, f32, RandomState> {
        let cpu = self
            .previous
            .as_deref()
            .map_or_else(HashMap::default, |previous| {
                measure_cpu_usage(previous, samples, measure)
            });
        self.previous = Some(Arc::clone(samples));
        cpu
    }
}

fn measure_cpu_usage(
    previous: &BTreeMap<u32, ProcessResourceSample>,
    current: &BTreeMap<u32, ProcessResourceSample>,
    mut measure: impl FnMut(ProcessCpuSample, ProcessCpuSample) -> Option<f32>,
) -> HashMap<u32, f32, RandomState> {
    let mut cpu = HashMap::default();
    let mut measure_pid = |pid, old: &ProcessResourceSample, sample: &ProcessResourceSample| {
        if old.creation_time == sample.creation_time {
            if let Some(usage) = measure(old.cpu, sample.cpu) {
                cpu.insert(pid, usage);
            }
        }
    };

    // After a large drop in population, skip the departed PIDs with direct lookups.
    if current.len() <= previous.len() / 4 {
        for (pid, sample) in current {
            if let Some(old) = previous.get(pid) {
                measure_pid(*pid, old, sample);
            }
        }
        return cpu;
    }

    // Both generations are sorted by PID. Walk the previous set once.
    let mut previous = previous.iter();
    let Some((mut old_pid, mut old_sample)) = previous.next() else {
        return cpu;
    };
    for (pid, sample) in current {
        while old_pid < pid {
            let Some(next) = previous.next() else {
                return cpu;
            };
            (old_pid, old_sample) = next;
        }
        if old_pid == pid {
            measure_pid(*pid, old_sample, sample);
        }
    }
    cpu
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

fn load_population(
    gpu_memory_sampler: Option<&mut GpuMemorySampler>,
    gpu_usage_query: Option<&mut Option<GpuUsageQuery>>,
) -> Result<Population, String> {
    let (processes, samples, gpu_memory, gpu_usage) =
        if gpu_memory_sampler.is_some() || gpu_usage_query.is_some() {
            #[cfg(test)]
            profile::start_stage();
            let processes = foreground::process_list::list_processes_for_display()?;
            #[cfg(test)]
            profile::mark(|timings, elapsed| timings.catalog = elapsed);
            let mut gpu_usage = gpu_usage_query
                .and_then(sample_gpu_usage)
                .unwrap_or_default();
            #[cfg(test)]
            profile::mark(|timings, elapsed| timings.gpu_usage = elapsed);
            let mut gpu_memory = gpu_memory_sampler
                .and_then(GpuMemorySampler::sample)
                .unwrap_or_default();
            #[cfg(test)]
            profile::mark(|timings, elapsed| timings.gpu_memory = elapsed);
            let samples = foreground::sample_process_resources(
                &processes,
                foreground::ProcessResourceSampling::WithEfficiencyMode,
            );
            #[cfg(test)]
            profile::mark(|timings, elapsed| timings.resources = elapsed);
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

fn retain_initial_gpu_memory(
    memory: &mut BTreeMap<u32, GpuMemorySample>,
    samples: &BTreeMap<u32, ProcessResourceSample>,
    mut creation_time: impl FnMut(u32) -> Option<u64>,
) {
    // Reopen only GPU PIDs to verify that the earlier row still names the same process.
    memory.retain(|pid, _| {
        samples
            .get(pid)
            .is_some_and(|sample| creation_time(*pid) == Some(sample.creation_time))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::process_cpu_time_percent;
    use std::time::{Duration, Instant};

    #[test]
    fn initial_gpu_memory_distinguishes_missing_rows_from_an_empty_sample() {
        let mut sampler = LiveSampler::default();
        assert_eq!(
            sampler.sample_initial_gpu_memory(true, true).unwrap_err(),
            MissingInitialRows
        );
        assert!(sampler.gpu_usage_query.is_none());
        sampler.previous = Some(Arc::default());
        assert!(sampler
            .sample_initial_gpu_memory(false, false)
            .unwrap()
            .is_empty());
    }

    fn resource_sample(
        sampled_at: Instant,
        creation_time: u64,
        cpu_time_100ns: u64,
    ) -> ProcessResourceSample {
        ProcessResourceSample {
            cpu: ProcessCpuSample {
                cpu_time_100ns,
                sampled_at,
            },
            creation_time,
            working_set_bytes: None,
            private_commit_bytes: None,
            efficiency_mode: None,
        }
    }

    #[test]
    fn cpu_samples_share_whole_generations_without_reusing_a_replaced_pid() {
        let mut sampler = LiveSampler::default();
        let pid = 101;
        let start = Instant::now();
        let sample = |second, creation_time, cpu_time_100ns| {
            Arc::new(BTreeMap::from([(
                pid,
                resource_sample(
                    start + Duration::from_secs(second),
                    creation_time,
                    cpu_time_100ns,
                ),
            )]))
        };
        let measure = |previous, current| process_cpu_time_percent(previous, current, 4);
        let first = sample(0, 1, 1_000);
        assert!(sampler.sample_cpu(&first, |_, _| unreachable!()).is_empty());
        assert!(Arc::ptr_eq(sampler.previous.as_ref().unwrap(), &first));

        let later = sample(1, 1, 10_000);
        assert!(sampler.sample_cpu(&later, measure)[&pid] > 0.0);
        assert!(Arc::ptr_eq(sampler.previous.as_ref().unwrap(), &later));

        let replacement = sample(2, 2, 20_000);
        assert!(sampler
            .sample_cpu(&replacement, |_, _| unreachable!())
            .is_empty());
        assert!(Arc::ptr_eq(
            sampler.previous.as_ref().unwrap(),
            &replacement
        ));

        let later_replacement = sample(3, 2, 30_000);
        assert!(sampler.sample_cpu(&later_replacement, measure)[&pid] > 0.0);
        assert!(Arc::ptr_eq(
            sampler.previous.as_ref().unwrap(),
            &later_replacement
        ));
        assert_eq!(first[&pid].cpu.cpu_time_100ns, 1_000);
    }

    #[test]
    fn cpu_sample_merge_handles_process_churn_and_unavailable_measurements() {
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        let previous = BTreeMap::from([
            (2, resource_sample(start, 1, 1_000)),
            (3, resource_sample(start, 2, 6_000)),
            (5, resource_sample(start, 3, 4_000)),
            (7, resource_sample(start, 4, 20_000)),
            (9, resource_sample(start, 5, 40_000)),
        ]);
        let current = BTreeMap::from([
            (1, resource_sample(later, 6, 2_000)),
            (3, resource_sample(later, 2, 6_000)),
            (4, resource_sample(later, 7, 3_000)),
            (5, resource_sample(later, 3, 2_000)),
            (7, resource_sample(later, 8, 33_000)),
            (9, resource_sample(later, 5, 60_000)),
            (10, resource_sample(later, 9, 1_000)),
        ]);
        let mut calls = 0;
        let cpu = measure_cpu_usage(&previous, &current, |previous, current| {
            calls += 1;
            process_cpu_time_percent(previous, current, 4)
        });
        assert_eq!(calls, 3);
        assert_eq!(cpu.len(), 2);
        assert_eq!(cpu[&3], 0.0);
        assert!(cpu[&9] > 0.0);
        assert!(measure_cpu_usage(&previous, &BTreeMap::new(), |_, _| unreachable!()).is_empty());
    }

    #[test]
    fn cpu_samples_still_match_identities_after_a_large_population_drop() {
        let start = Instant::now();
        let later = start + Duration::from_secs(1);
        let previous = (1..=24)
            .map(|pid| (pid, resource_sample(start, u64::from(pid), 1_000)))
            .collect();
        let current = BTreeMap::from([
            (2, resource_sample(later, 2, 2_000)),
            (20, resource_sample(later, 99, 3_000)),
            (24, resource_sample(later, 24, 4_000)),
            (30, resource_sample(later, 30, 5_000)),
        ]);
        let mut measured = Vec::new();
        let cpu = measure_cpu_usage(&previous, &current, |previous, current| {
            measured.push(current.cpu_time_100ns);
            process_cpu_time_percent(previous, current, 4)
        });
        assert_eq!(measured, [2_000, 4_000]);
        assert_eq!(cpu.len(), 2);
        assert!(cpu[&24] > cpu[&2]);
    }

    #[test]
    fn both_gpu_metrics_require_a_verified_catalog_process() {
        let current = 24;
        let unverified = 48;
        let samples = BTreeMap::from([(current, resource_sample(Instant::now(), 10, 0))]);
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

    #[test]
    fn initial_gpu_memory_excludes_replaced_unreadable_and_absent_processes() {
        let now = Instant::now();
        let samples = (1..=3)
            .map(|pid| (pid, resource_sample(now, 42, 0)))
            .collect();
        let memory = GpuMemorySample {
            dedicated_bytes: Some(8192),
            shared_bytes: None,
        };
        let mut gpu_memory = (1..=4).map(|pid| (pid, memory)).collect();
        retain_initial_gpu_memory(&mut gpu_memory, &samples, |pid| match pid {
            1 => Some(42),
            2 => Some(43),
            3 => None,
            _ => unreachable!(),
        });
        assert_eq!(gpu_memory, BTreeMap::from([(1, memory)]));
    }
}

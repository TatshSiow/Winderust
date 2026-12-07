use std::{
    collections::{BTreeMap, BTreeSet},
    ptr,
};

use windows_sys::{
    w,
    Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhOpenQueryW,
        PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY,
    },
};

use super::pdh_counter_array::FormattedCounterArray;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct GpuMemorySample {
    pub(crate) dedicated_bytes: Option<u64>,
    pub(crate) shared_bytes: Option<u64>,
}

#[derive(Default)]
pub(crate) struct GpuMemorySampler {
    query: Option<Query>,
    storage: Vec<u64>,
}

impl GpuMemorySampler {
    pub(crate) fn sample(&mut self) -> Option<BTreeMap<u32, GpuMemorySample>> {
        let query = self.query.take().or_else(Query::open)?;
        // SAFETY: The owned query remains open and all added counters belong to it.
        if unsafe { PdhCollectQueryData(query.handle) } != 0 {
            return None;
        }
        let adapter_usage = memory_array(query.adapter, &mut self.storage)
            .map(|table| adapter_totals(memory_rows(&table, AdapterInstance::parse)));
        let no_adapter_totals = BTreeMap::new();
        let dedicated = memory_array(query.dedicated, &mut self.storage).map(|table| {
            process_totals(
                memory_rows(&table, ProcessInstance::parse),
                adapter_usage.as_ref().unwrap_or(&no_adapter_totals),
            )
        });
        let shared = memory_array(query.shared, &mut self.storage).map(|table| {
            process_totals(
                memory_rows(&table, ProcessInstance::parse),
                &no_adapter_totals,
            )
        });
        // A partial result is still useful. Reopening on the next pass retries any
        // counter that could not be added or read during this observation.
        if adapter_usage.is_some() && dedicated.is_some() && shared.is_some() {
            self.query = Some(query);
        }
        if dedicated.is_none() && shared.is_none() {
            return None;
        }

        let mut samples = BTreeMap::<u32, GpuMemorySample>::new();
        for (pid, bytes) in dedicated.into_iter().flatten() {
            samples.entry(pid).or_default().dedicated_bytes = bytes;
        }
        for (pid, bytes) in shared.into_iter().flatten() {
            samples.entry(pid).or_default().shared_bytes = bytes;
        }
        Some(samples)
    }
}

struct Query {
    handle: PDH_HQUERY,
    dedicated: Option<PDH_HCOUNTER>,
    shared: Option<PDH_HCOUNTER>,
    adapter: Option<PDH_HCOUNTER>,
}

impl Query {
    fn open() -> Option<Self> {
        let mut handle = ptr::null_mut();
        // SAFETY: PDH writes the new local query handle to this valid output pointer.
        if unsafe { PdhOpenQueryW(ptr::null(), 0, &mut handle) } != 0 || handle.is_null() {
            return None;
        }
        let mut query = Self {
            handle,
            dedicated: None,
            shared: None,
            adapter: None,
        };
        query.dedicated = query.add(w!(r"\GPU Process Memory(*)\Dedicated Usage"));
        query.shared = query.add(w!(r"\GPU Process Memory(*)\Shared Usage"));
        if query.dedicated.is_some() {
            query.adapter = query.add(w!(r"\GPU Adapter Memory(*)\Dedicated Usage"));
        }
        (query.dedicated.is_some() || query.shared.is_some()).then_some(query)
    }

    fn add(&self, path: *const u16) -> Option<PDH_HCOUNTER> {
        let mut counter = ptr::null_mut();
        // SAFETY: self owns the live query, path is static and terminated, and counter is writable.
        let status = unsafe { PdhAddEnglishCounterW(self.handle, path, 0, &mut counter) };
        (status == 0 && !counter.is_null()).then_some(counter)
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        // SAFETY: self uniquely owns the live query and all its counters.
        unsafe { PdhCloseQuery(self.handle) };
    }
}

fn memory_array(
    counter: Option<PDH_HCOUNTER>,
    storage: &mut Vec<u64>,
) -> Option<FormattedCounterArray<'_>> {
    // Defined in the Windows SDK's pdh.h and omitted by windows-sys.
    const PDH_FMT_NOSCALE: u32 = 0x1000;
    const PDH_FMT_NOCAP100: u32 = 0x8000;
    const FORMAT: u32 = PDH_FMT_LARGE | PDH_FMT_NOSCALE | PDH_FMT_NOCAP100;
    // SAFETY: the live query owns this counter throughout sampling.
    unsafe { FormattedCounterArray::read(counter?, FORMAT, storage) }
        .ok()
        .flatten()
}

fn memory_rows<'a, T: 'a>(
    table: &'a FormattedCounterArray<'_>,
    parse: fn(&str) -> Option<T>,
) -> impl Iterator<Item = (T, Option<u64>)> + 'a {
    table.rows().filter_map(move |(name, sample)| {
        let name = String::from_utf16(name).ok()?;
        let instance = parse(&name)?;
        let value = if matches!(
            sample.CStatus,
            PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
        ) {
            // SAFETY: GPU Memory reads this table with PDH_FMT_LARGE.
            u64::try_from(unsafe { sample.Anonymous.largeValue }).ok()
        } else {
            None
        };
        Some((instance, value))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct AdapterInstance {
    luid: (u32, u32),
    physical_index: u32,
}

impl AdapterInstance {
    fn parse(name: &str) -> Option<Self> {
        let (luid, physical_index) = name.strip_prefix("luid_")?.split_once("_phys_")?;
        let (high, low) = luid.split_once('_')?;
        let physical_index = match physical_index.split_once('#') {
            Some((index, suffix)) if suffix.parse::<u32>().is_ok() => index,
            Some(_) => return None,
            None => physical_index,
        };
        Some(Self {
            luid: (
                u32::from_str_radix(high.strip_prefix("0x")?, 16).ok()?,
                u32::from_str_radix(low.strip_prefix("0x")?, 16).ok()?,
            ),
            physical_index: physical_index.parse().ok()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ProcessInstance {
    pid: u32,
    adapter: AdapterInstance,
}

impl ProcessInstance {
    fn parse(name: &str) -> Option<Self> {
        let (pid, adapter) = name.strip_prefix("pid_")?.split_once('_')?;
        Some(Self {
            pid: pid.parse().ok()?,
            adapter: AdapterInstance::parse(adapter)?,
        })
    }
}

fn adapter_totals(
    instances: impl IntoIterator<Item = (AdapterInstance, Option<u64>)>,
) -> BTreeMap<AdapterInstance, Option<u64>> {
    let mut totals = BTreeMap::new();
    for (adapter, bytes) in instances {
        totals
            .entry(adapter)
            .and_modify(|total| *total = None)
            .or_insert(bytes);
    }
    totals
}

fn process_totals(
    instances: impl IntoIterator<Item = (ProcessInstance, Option<u64>)>,
    adapter_usage: &BTreeMap<AdapterInstance, Option<u64>>,
) -> BTreeMap<u32, Option<u64>> {
    let mut totals = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for (instance, value) in instances {
        let total = totals.entry(instance.pid).or_insert(Some(0u64));
        // A duplicate cannot be attributed to a distinct GPU or reliably resolved by PID.
        *total = if seen.insert(instance) {
            let adapter_bytes = adapter_usage.get(&instance.adapter).copied().flatten();
            // A conflicting adapter sample makes the process's total unavailable.
            let value = value.filter(|bytes| adapter_bytes.is_none_or(|usage| *bytes <= usage));
            total
                .zip(value)
                .and_then(|(total, value)| total.checked_add(value))
        } else {
            None
        };
    }
    totals
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_memory_groups_each_process_across_adapters_and_physical_nodes() {
        let instances = [
            ("pid_10_luid_0x00000000_0x00013E85_phys_0", Some(200)),
            ("pid_10_luid_0x00000000_0x00013E85_phys_1", Some(300)),
            ("pid_10_luid_0x00000000_0x00013A22_phys_0", Some(400)),
            ("pid_20_luid_0x00000000_0x00013A22_phys_0", Some(0)),
            ("pid_30_luid_0x00000000_0x00013E85_phys_0", Some(100)),
            ("pid_30_luid_0x00000000_0x00013A22_phys_0", None),
            ("pid_40_luid_0x00000000_0x00013E85_phys_0", Some(100)),
            ("pid_40_luid_0x00000000_0x00013E85_phys_0#1", Some(100)),
        ];
        assert_eq!(
            process_totals(
                instances
                    .into_iter()
                    .map(|(name, bytes)| (ProcessInstance::parse(name).unwrap(), bytes)),
                &BTreeMap::new(),
            ),
            BTreeMap::from([(10, Some(900)), (20, Some(0)), (30, None), (40, None)])
        );
    }

    #[test]
    fn gpu_memory_parses_counter_instances_and_duplicate_indices() {
        let adapter = "luid_0x00000000_0x00013E85_phys_0";
        let process = format!("pid_10_{adapter}");
        let instance = ProcessInstance::parse(&process).unwrap();
        assert_eq!(AdapterInstance::parse(adapter), Some(instance.adapter));
        assert_eq!(
            ProcessInstance::parse(&format!("{process}#1")),
            Some(instance)
        );
        assert!(ProcessInstance::parse(&format!("{process}_eng_0")).is_none());
    }

    #[test]
    fn dedicated_gpu_memory_rejects_conflicting_samples_per_adapter_node() {
        let adapter = |name| AdapterInstance::parse(name).unwrap();
        let process = |pid, adapter| ProcessInstance { pid, adapter };
        let discrete = adapter("luid_0x0_0x13e85_phys_0");
        let linked = adapter("luid_0x0_0x13e85_phys_1");
        let integrated = adapter("luid_0x0_0x13a22_phys_0");
        let invalid = adapter("luid_0x1_0x13e85_phys_0");
        let duplicate = adapter("luid_0x0_0x13e3e_phys_0");
        let missing = adapter("luid_0x0_0x13e3e_phys_1");
        let adapter_usage = adapter_totals([
            (discrete, Some(1_350_000_000)),
            (linked, Some(100)),
            (integrated, Some(0)),
            (invalid, None),
            (duplicate, Some(1)),
            (duplicate, Some(10)),
        ]);
        let instances = [
            (process(10, discrete), Some(7_600_000_000)),
            (process(11, discrete), Some(1_350_000_000)),
            (process(12, discrete), Some(1_000_000_000)),
            (process(12, linked), Some(100)),
            (process(13, discrete), Some(1)),
            (process(13, linked), Some(101)),
            (process(14, integrated), Some(0)),
            (process(15, integrated), Some(1)),
            (process(16, invalid), Some(10)),
            (process(17, duplicate), Some(10)),
            (process(18, missing), Some(10)),
        ];
        assert_eq!(
            process_totals(instances, &adapter_usage),
            BTreeMap::from([
                (10, None),
                (11, Some(1_350_000_000)),
                (12, Some(1_000_000_100)),
                (13, None),
                (14, Some(0)),
                (15, None),
                (16, Some(10)),
                (17, Some(10)),
                (18, Some(10)),
            ])
        );
    }

    #[test]
    #[ignore = "reads live Windows GPU Process Memory performance counters"]
    fn live_gpu_memory_query_returns_dedicated_and_shared_samples() {
        let started = std::time::Instant::now();
        let samples = GpuMemorySampler::default()
            .sample()
            .expect("GPU Process Memory counters are unavailable");
        let dedicated = samples
            .values()
            .filter(|sample| sample.dedicated_bytes.is_some())
            .count();
        let shared = samples
            .values()
            .filter(|sample| sample.shared_bytes.is_some())
            .count();
        eprintln!(
            "GPU memory collection took {:?}, {dedicated} dedicated and {shared} shared process samples",
            started.elapsed()
        );
        assert!(dedicated > 0 && shared > 0);
    }

    #[test]
    #[ignore = "reads live Windows GPU Process Memory performance counters"]
    fn incomplete_gpu_memory_query_reopens_without_hiding_available_memory() {
        let mut incomplete = Query::open().expect("GPU Process Memory counters are unavailable");
        assert!(incomplete.dedicated.is_some());
        assert!(incomplete.shared.is_some());
        assert!(incomplete.adapter.is_some());
        incomplete.dedicated = None;
        incomplete.adapter = None;

        let mut sampler = GpuMemorySampler {
            query: Some(incomplete),
            ..GpuMemorySampler::default()
        };
        let first = sampler.sample().expect("shared memory remains available");
        assert!(first
            .values()
            .all(|sample| sample.dedicated_bytes.is_none()));
        assert!(first.values().any(|sample| sample.shared_bytes.is_some()));
        assert!(sampler.query.is_none(), "incomplete query must reopen");

        let second = sampler.sample().expect("reopened GPU Memory query");
        assert!(second
            .values()
            .any(|sample| sample.dedicated_bytes.is_some()));
        let restored = sampler
            .query
            .as_ref()
            .expect("complete query must be retained")
            .handle;
        sampler.sample().expect("next GPU Memory observation");
        assert_eq!(
            sampler
                .query
                .as_ref()
                .expect("complete query remains")
                .handle,
            restored
        );
    }
}

use std::{collections::HashMap, ptr};

use windows_sys::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhOpenQueryW,
    PDH_CSTATUS_INVALID_DATA, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_DOUBLE,
    PDH_HCOUNTER, PDH_HQUERY,
};

use super::pdh_counter_array::FormattedCounterArray;

const GPU_ENGINE_COUNTER: *const u16 = windows_sys::w!(r"\GPU Engine(*)\Utilization Percentage");
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("PDH GPU Engine query failed with status 0x{0:08X}.")]
pub(crate) struct GpuUsageError(u32);

pub(crate) struct GpuUsageQuery {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    buffer: Vec<u64>,
}

impl GpuUsageQuery {
    pub(crate) fn open() -> Result<Self, GpuUsageError> {
        let mut query = ptr::null_mut();
        // SAFETY: The output pointer is valid and PDH owns the returned query handle.
        let status = unsafe { PdhOpenQueryW(ptr::null(), 0, &mut query) };
        if status != 0 {
            return Err(GpuUsageError(status));
        }

        let mut counter = ptr::null_mut();
        // SAFETY: `query` is an open PDH query and the counter path is NUL-terminated.
        let status = unsafe { PdhAddEnglishCounterW(query, GPU_ENGINE_COUNTER, 0, &mut counter) };
        if status != 0 {
            // SAFETY: `query` was successfully opened above and is not used after closing.
            unsafe { PdhCloseQuery(query) };
            return Err(GpuUsageError(status));
        }

        Ok(Self {
            query,
            counter,
            buffer: Vec::new(),
        })
    }

    pub(crate) fn sample(&mut self) -> Result<Option<f32>, GpuUsageError> {
        let Some(table) = self.formatted_table()? else {
            return Ok(None);
        };
        let mut samples = Vec::with_capacity(table.len());
        samples.extend(
            usage_rows(&table).map(|(name, value)| (String::from_utf16_lossy(name), value)),
        );
        Ok(busiest_engine(&samples))
    }

    pub(crate) fn sample_processes(&mut self) -> Result<Option<HashMap<u32, f32>>, GpuUsageError> {
        Ok(self
            .formatted_table()?
            .map(|table| busiest_engines_by_process(usage_rows(&table))))
    }

    fn formatted_table(&mut self) -> Result<Option<FormattedCounterArray<'_>>, GpuUsageError> {
        // SAFETY: `self.query` stays open for the lifetime of this object.
        let status = unsafe { PdhCollectQueryData(self.query) };
        if status == PDH_CSTATUS_INVALID_DATA {
            return Ok(None);
        }
        if status != 0 {
            return Err(GpuUsageError(status));
        }

        // SAFETY: self owns the live query that supplied the counter.
        unsafe { FormattedCounterArray::read(self.counter, PDH_FMT_DOUBLE, &mut self.buffer) }
            .map_err(GpuUsageError)
    }
}

fn usage_rows<'a>(table: &'a FormattedCounterArray<'_>) -> impl Iterator<Item = (&'a [u16], f64)> {
    table.rows().filter_map(|(name, sample)| {
        if !matches!(
            sample.CStatus,
            PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA
        ) {
            return None;
        }
        // SAFETY: GPU Usage reads this table with PDH_FMT_DOUBLE.
        let value = unsafe { sample.Anonymous.doubleValue };
        (value.is_finite() && value >= 0.0).then_some((name, value))
    })
}

fn busiest_engine(samples: &[(String, f64)]) -> Option<f32> {
    let mut engines = HashMap::<&str, f64>::new();
    for (name, value) in samples {
        let key = name
            .strip_prefix("pid_")
            .and_then(|rest| rest.find('_').map(|split| &rest[split + 1..]))
            .unwrap_or(name);
        *engines.entry(key).or_default() += value;
    }
    engines
        .values()
        .copied()
        .map(|value| value.clamp(0.0, 100.0) as f32)
        .reduce(f32::max)
}

fn busiest_engines_by_process<'a>(
    samples: impl Iterator<Item = (&'a [u16], f64)>,
) -> HashMap<u32, f32> {
    let mut processes = HashMap::<u32, f32>::new();
    for (name, value) in samples {
        let Some(pid) = process_id(name) else {
            continue;
        };
        let engine = value.clamp(0.0, 100.0) as f32;
        let busiest = processes.entry(pid).or_insert(engine);
        *busiest = busiest.max(engine);
    }
    processes
}

fn process_id(name: &[u16]) -> Option<u32> {
    const PREFIX: &[u16] = &[b'p' as u16, b'i' as u16, b'd' as u16, b'_' as u16];
    let rest = name.strip_prefix(PREFIX)?;
    let pid = &rest[..rest.iter().position(|&unit| unit == u16::from(b'_'))?];
    let digits = pid.strip_prefix(&[u16::from(b'+')]).unwrap_or(pid);
    if digits.is_empty() {
        return None;
    }
    digits.iter().try_fold(0_u32, |parsed, &unit| {
        let digit = unit
            .checked_sub(u16::from(b'0'))
            .filter(|&value| value <= 9)?;
        parsed.checked_mul(10)?.checked_add(u32::from(digit))
    })
}

impl Drop for GpuUsageQuery {
    fn drop(&mut self) {
        // SAFETY: This object uniquely owns the open query handle.
        unsafe { PdhCloseQuery(self.query) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_process_samples_are_summed_by_physical_engine() {
        let samples = vec![
            ("pid_1_luid_0_phys_0_eng_0_engtype_3D".to_owned(), 40.0),
            ("pid_2_luid_0_phys_0_eng_0_engtype_3D".to_owned(), 35.0),
            ("pid_1_luid_0_phys_0_eng_1_engtype_Copy".to_owned(), 20.0),
        ];
        assert_eq!(busiest_engine(&samples), Some(75.0));
    }

    #[test]
    fn per_process_usage_uses_the_busiest_engine_across_adapters() {
        let samples = [
            ("pid_1_luid_0_phys_0_eng_0_engtype_3D", 40.0),
            ("pid_1_luid_1_phys_0_eng_1_engtype_Copy", 55.0),
            ("pid_2_luid_0_phys_0_eng_0_engtype_3D", 101.0),
            ("pid_3_luid_0_phys_0_eng_0_engtype_3D", 0.0),
            ("pid_1x_luid_0_phys_0_eng_0_engtype_3D", 99.0),
            ("_Total", 99.0),
        ]
        .map(|(name, value)| (name.encode_utf16().collect::<Vec<_>>(), value));
        assert_eq!(
            busiest_engines_by_process(
                samples
                    .iter()
                    .map(|(name, value)| (name.as_slice(), *value))
            ),
            HashMap::from([(1, 55.0), (2, 100.0), (3, 0.0)])
        );
    }

    #[test]
    fn process_ids_accept_only_the_original_decimal_field() {
        for (name, expected) in [
            ("pid_0_", Some(0)),
            ("pid_+001_engine", Some(1)),
            ("pid_4294967295_engine", Some(u32::MAX)),
            ("pid_4294967296_engine", None),
            ("pid_-1_engine", None),
            ("pid_+_engine", None),
            ("pid_1", None),
            ("pid__engine", None),
            ("pid_１２_engine", None),
        ] {
            let units = name.encode_utf16().collect::<Vec<_>>();
            assert_eq!(process_id(&units), expected, "{name}");
        }
        let mut valid_prefix = "pid_1_".encode_utf16().collect::<Vec<_>>();
        valid_prefix.push(0xd800);
        assert_eq!(process_id(&valid_prefix), Some(1));
        valid_prefix.swap(5, 6);
        assert_eq!(process_id(&valid_prefix), None);
    }

    #[test]
    #[ignore = "reads live Windows GPU Engine performance counters"]
    fn live_gpu_engine_query_returns_a_sample() {
        let mut query = GpuUsageQuery::open().unwrap_or_else(|error| panic!("{error}"));
        let _ = query.sample().unwrap_or_else(|error| panic!("{error}"));
        std::thread::sleep(std::time::Duration::from_secs(1));
        let sample = query.sample().unwrap_or_else(|error| panic!("{error}"));
        assert!(sample.is_some(), "GPU Engine returned no valid sample");
    }

    #[test]
    #[ignore = "reads live Windows GPU Engine performance counters"]
    fn live_gpu_engine_query_returns_process_samples() {
        let mut query = GpuUsageQuery::open().unwrap();
        query.sample_processes().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(1));
        let processes = query.sample_processes().unwrap().unwrap();
        assert!(
            !processes.is_empty(),
            "GPU Engine returned no process samples"
        );
        assert!(processes
            .values()
            .all(|value| (0.0..=100.0).contains(value)));
        eprintln!(
            "Read valid GPU engine utilization for {} PIDs.",
            processes.len()
        );
    }
}

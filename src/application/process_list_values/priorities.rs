use std::collections::HashMap;

use foldhash::fast::RandomState;

use super::{property_target, sampling::Population, Snapshot};
use crate::{
    application::priority_control::Value,
    config::{
        ProcessDynamicPriorityBoostSetting, ProcessGuardSettings, ProcessListColumn as Column,
        Settings,
    },
    control::{
        dynamic_priority_boost::DynamicPriorityBoostState,
        gpu_priority::current_process_gpu_priority, process::ProcessProperties,
        thread_priority::ThreadInventory,
    },
    foreground::process_session_id,
};

#[derive(Clone, Default)]
pub(crate) struct PriorityRequest {
    queries: [Option<Column>; Column::PRIORITY.len()],
    efficiency: bool,
    gpu_guard: Option<ProcessGuardSettings>,
    allow_cross_session: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PriorityState {
    Value(Value),
    EfficiencyMode(bool),
    Mixed,
}

impl PriorityState {
    pub(crate) fn sort_key(self) -> i8 {
        // Memory Priority is declared low to high. Other priority settings run high to low.
        match self {
            Self::Value(Value::Process(v)) => -(v as i8),
            Self::Value(Value::Thread(v)) => -(v as i8),
            Self::Value(Value::Io(v)) => -(v as i8),
            Self::Value(Value::Gpu(v)) => -(v as i8),
            Self::Value(Value::Memory(v)) => v as i8,
            Self::Value(Value::DynamicBoost(v)) => -(v as i8),
            Self::EfficiencyMode(enabled) => i8::from(enabled),
            Self::Mixed => i8::MAX,
        }
    }
}

pub(super) fn boost_value(value: DynamicPriorityBoostState) -> Value {
    Value::DynamicBoost(match value {
        DynamicPriorityBoostState::Enabled => ProcessDynamicPriorityBoostSetting::Enabled,
        DynamicPriorityBoostState::Disabled => ProcessDynamicPriorityBoostSetting::Disabled,
    })
}

pub(crate) type PriorityReadings = HashMap<(u32, Column), PriorityState, RandomState>;

impl Snapshot {
    pub(crate) fn priority(&self, pid: u32, column: Column) -> Option<PriorityState> {
        self.priorities.get(&(pid, column)).copied()
    }

    pub(crate) fn discard_stale_priorities(&mut self, saved: &Settings) -> bool {
        let request = &self.priority_request;
        if self.priorities.is_empty()
            || (request.allow_cross_session == saved.general.allow_cross_session_process_control
                && request
                    .gpu_guard
                    .as_ref()
                    .is_none_or(|guard| guard == &saved.advanced.process_guard))
        {
            return false;
        }
        self.priorities.clear();
        true
    }
}

impl PriorityRequest {
    pub(crate) fn from_settings(saved: &Settings) -> Self {
        let selected = &saved.process_list.priority_columns;
        if selected.is_empty() {
            return Self::default();
        }
        Self {
            queries: Column::PRIORITY.map(|column| match column {
                Column::EfficiencyMode | Column::GpuPriority => None,
                _ => selected.contains(&column).then_some(column),
            }),
            efficiency: selected.contains(&Column::EfficiencyMode),
            gpu_guard: selected
                .contains(&Column::GpuPriority)
                .then(|| saved.advanced.process_guard.clone()),
            allow_cross_session: saved.general.allow_cross_session_process_control,
        }
    }

    pub(super) fn sample(&self, population: &Population) -> PriorityReadings {
        let mut readings = PriorityReadings::default();
        let query = self.queries.iter().any(Option::is_some);
        if !query && !self.efficiency && self.gpu_guard.is_none() {
            return readings;
        }
        let allow = self.allow_cross_session;
        let session = if allow {
            None
        } else {
            process_session_id(std::process::id())
        };
        let mut threads = ThreadInventory::default();
        for process in &population.processes {
            if !allow && (session.is_none() || process.session_id != session) {
                continue;
            }
            let pid = process.id;
            let Some(sample) = population.samples.get(&pid) else {
                continue;
            };
            if process.creation_time != Some(sample.creation_time) {
                continue;
            }
            if self.efficiency {
                if let Some(enabled) = sample.efficiency_mode {
                    readings.insert(
                        (pid, Column::EfficiencyMode),
                        PriorityState::EfficiencyMode(enabled),
                    );
                }
            }
            if !query && self.gpu_guard.is_none() {
                continue;
            }
            let Ok(target) = property_target(process) else {
                continue;
            };
            if let Some(guard) = &self.gpu_guard {
                if let Ok(gpu) = current_process_gpu_priority(&target, allow, guard) {
                    readings.insert(
                        (pid, Column::GpuPriority),
                        PriorityState::Value(Value::Gpu(gpu.into())),
                    );
                }
            }
            if !query {
                continue;
            }
            let Ok(properties) = ProcessProperties::open(&target, allow) else {
                continue;
            };
            for &column in self.queries.iter().flatten() {
                if let Some(value) = query_priority(&properties, column, &mut threads) {
                    readings.insert((pid, column), value);
                }
            }
        }
        readings
    }
}

fn query_priority(
    process: &ProcessProperties,
    column: Column,
    threads: &mut ThreadInventory,
) -> Option<PriorityState> {
    Some(PriorityState::Value(match column {
        Column::ProcessPriority => Value::Process(process.priority().ok()?),
        Column::ThreadPriority => match process.thread_priority(threads).ok()? {
            Some(value) => Value::Thread(value),
            None => return Some(PriorityState::Mixed),
        },
        Column::IoPriority => Value::Io(process.io_priority().ok()?.into()),
        Column::MemoryPriority => Value::Memory(process.memory_priority().ok()?.into()),
        Column::DynamicPriorityBoost => boost_value(process.dynamic_priority_boost().ok()?),
        _ => return None,
    }))
}

#[cfg(test)]
#[test]
#[ignore = "compares Dashboard readback with Immediate Action on WINDERUST_GPU_TEST_PID"]
fn live_priority_columns_match_immediate_action() {
    use super::{read_current, LiveSampler};
    let pid = std::env::var("WINDERUST_GPU_TEST_PID")
        .unwrap()
        .parse::<u32>()
        .unwrap();
    let mut settings = Settings::default();
    settings.process_list.priority_columns = Column::PRIORITY.to_vec();
    let mut sampler = LiveSampler::default();
    let mut snapshot = sampler
        .sample(false, false, PriorityRequest::from_settings(&settings))
        .unwrap();
    let process = snapshot
        .population
        .processes
        .iter()
        .find(|p| p.id == pid)
        .unwrap();
    let current = read_current(
        std::slice::from_ref(process),
        true,
        &settings.advanced.process_guard,
    );
    let states = Column::PRIORITY.map(|column| {
        snapshot
            .priority(pid, column)
            .unwrap_or_else(|| panic!("{column:?} unavailable"))
    });
    let values: Vec<_> = states
        .iter()
        .filter_map(|state| match state {
            PriorityState::Value(value) => Some(*value),
            _ => None,
        })
        .collect();
    assert_eq!(values, current.priorities);
    assert_eq!(
        snapshot.priority(pid, Column::EfficiencyMode),
        current.efficiency_mode.map(PriorityState::EfficiencyMode)
    );
    settings.process_list.priority_columns = vec![Column::EfficiencyMode];
    let efficiency_only = PriorityRequest::from_settings(&settings);
    let readings = efficiency_only.sample(&snapshot.population);
    assert!(readings
        .keys()
        .all(|&(_, column)| column == Column::EfficiencyMode));
    assert_eq!(
        readings[&(pid, Column::EfficiencyMode)],
        PriorityState::EfficiencyMode(current.efficiency_mode.unwrap())
    );
    snapshot.population.processes.retain(|p| p.id == pid);
    snapshot.population.processes[0].creation_time = Some(0);
    assert!(efficiency_only.sample(&snapshot.population).is_empty());
    settings.general.allow_cross_session_process_control = false;
    assert!(snapshot.discard_stale_priorities(&settings));
    assert!(snapshot.priorities.is_empty());
}

use std::collections::HashMap;

use foldhash::fast::RandomState;

use super::{property_target, sampling::Population, Snapshot};
use crate::{
    application::priority_control::Value,
    config::{ProcessGuardSettings, ProcessListColumn as Column, Settings, SettingsRevision},
    foreground::{process_session_id, ProcessActionTarget},
    platform::windows::process_properties::{
        current_process_gpu_priority, ProcessProperties, ThreadInventory,
    },
    runtime::observations::process_list::{PriorityPlan, PriorityReader, Sample},
};

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct PriorityRequest {
    plan: PriorityPlan,
    generation: SettingsRevision,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PriorityState {
    Value(Value),
    EfficiencyMode(bool),
    Mixed,
}

impl PriorityState {
    pub(crate) fn sort_key(self) -> i8 {
        super::ordering::sort_key(self)
    }
}

pub(crate) type PriorityReadings = HashMap<(u32, Column), PriorityState, RandomState>;

impl Snapshot {
    pub(crate) fn priority(&self, pid: u32, column: Column) -> Option<PriorityState> {
        self.priorities.get(&(pid, column)).copied()
    }

    pub(crate) fn discard_stale_priorities(&mut self, current: &PriorityRequest) -> bool {
        if self.priorities.is_empty() || &self.priority_request == current {
            return false;
        }
        self.priorities.clear();
        true
    }
}

impl PriorityRequest {
    pub(crate) fn from_settings(saved: &Settings) -> Self {
        Self {
            plan: PriorityPlan::from_settings(saved),
            generation: SettingsRevision::initial(),
        }
    }

    // A hide/show or permission toggle can return to the same plan while
    // the previous sample is still in flight. Ignore unrelated settings edits.
    pub(crate) fn update(&mut self, saved: &Settings) {
        let next = PriorityPlan::from_settings(saved);
        if next != self.plan {
            self.plan = next;
            self.generation = self.generation.next();
        }
    }

    pub(super) fn sample(&self, population: &Population) -> PriorityReadings {
        let mut readings = PriorityReadings::default();
        if !self.plan.enabled() {
            return readings;
        }
        let session = if self.plan.needs_session() {
            process_session_id(std::process::id())
        } else {
            None
        };
        let mut reader = WindowsPriorities::default();
        for process in &population.processes {
            let pid = process.id;
            let Some(sample) = population.samples.get(&pid) else {
                continue;
            };
            self.plan.observe(
                &mut reader,
                session,
                Sample {
                    session: process.session_id,
                    creation: process.creation_time,
                    resource_creation: sample.creation_time,
                    efficiency: sample.efficiency_mode,
                },
                || property_target(process).ok(),
                |column, value| {
                    readings.insert((pid, column), value);
                },
            );
        }
        readings
    }
}

#[derive(Default)]
struct WindowsPriorities {
    threads: ThreadInventory,
}

impl PriorityReader for WindowsPriorities {
    type Target = ProcessActionTarget;
    type Properties = ProcessProperties;
    type Reading = PriorityState;

    fn efficiency(enabled: bool) -> PriorityState {
        PriorityState::EfficiencyMode(enabled)
    }

    fn gpu(
        &mut self,
        target: &ProcessActionTarget,
        allow: bool,
        guard: &ProcessGuardSettings,
    ) -> Option<PriorityState> {
        let priority = current_process_gpu_priority(target, allow, guard).ok()?;
        Some(PriorityState::Value(Value::Gpu(priority)))
    }

    fn open(&mut self, target: &ProcessActionTarget, allow: bool) -> Option<ProcessProperties> {
        ProcessProperties::open(target, allow).ok()
    }

    fn read(&mut self, process: &ProcessProperties, column: Column) -> Option<PriorityState> {
        Some(PriorityState::Value(match column {
            Column::ProcessPriority => Value::Process(process.priority().ok()?),
            Column::ThreadPriority => match process.thread_priority(&mut self.threads).ok()? {
                Some(value) => Value::Thread(value),
                None => return Some(PriorityState::Mixed),
            },
            Column::IoPriority => Value::Io(process.io_priority().ok()?),
            Column::MemoryPriority => Value::Memory(process.memory_priority().ok()?),
            Column::DynamicPriorityBoost => {
                Value::DynamicBoost(process.dynamic_priority_boost().ok()?)
            }
            _ => return None,
        }))
    }
}

#[cfg(test)]
#[test]
fn guard_changes_only_invalidate_samples_that_requested_gpu_priority() {
    for gpu in [false, true] {
        let mut settings = Settings::default();
        settings.process_list.priority_columns = if gpu {
            vec![Column::EfficiencyMode, Column::GpuPriority]
        } else {
            vec![Column::EfficiencyMode]
        };
        let mut request = PriorityRequest::from_settings(&settings);
        let reading = (
            (42, Column::EfficiencyMode),
            PriorityState::EfficiencyMode(true),
        );
        let mut snapshot = Snapshot {
            population: Population {
                processes: Vec::new(),
                samples: Default::default(),
                gpu_memory: Default::default(),
                gpu_usage: Default::default(),
                total_memory_bytes: None,
            },
            cpu: [(42, 5.0)].into_iter().collect(),
            priority_request: request.clone(),
            priorities: [reading].into_iter().collect(),
        };
        settings.process_list.grouped = !settings.process_list.grouped;
        request.update(&settings);
        assert!(!snapshot.discard_stale_priorities(&request));

        for enabled in [false, true] {
            settings
                .advanced
                .process_guard
                .set_enabled("audiodg.exe", enabled);
            request.update(&settings);
        }
        assert_eq!(snapshot.discard_stale_priorities(&request), gpu);
        assert_eq!(snapshot.priorities.is_empty(), gpu);
        assert_eq!(snapshot.cpu[&42], 5.0);
    }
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
    // Immediate Action represents a mixed thread group by omitting its value.
    // Require every other property to be present on the disposable target.
    let mixed = snapshot.priority(pid, Column::ThreadPriority) == Some(PriorityState::Mixed);
    assert_eq!(values.len(), 6 - usize::from(mixed));
    assert_eq!(values, current.priorities);
    println!("Dashboard and Immediate Action agree: {states:?}");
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
    settings.process_list.priority_columns = Column::PRIORITY.to_vec();
    settings.general.allow_cross_session_process_control = false;
    assert!(snapshot.discard_stale_priorities(&PriorityRequest::from_settings(&settings)));
    assert!(snapshot.priorities.is_empty());
}

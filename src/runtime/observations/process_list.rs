//! Select only requested facts from one verified Process List population.
//! Readers own native resources for a single refresh. No handle enters the result.
use crate::config::{ProcessGuardSettings, ProcessListColumn as Column, Settings};

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct PriorityPlan {
    queries: [Option<Column>; Column::PRIORITY.len()],
    efficiency: bool,
    gpu_guard: Option<ProcessGuardSettings>,
    allow_cross_session: bool,
}

pub(crate) struct Sample {
    pub(crate) session: Option<u32>,
    pub(crate) creation: Option<u64>,
    pub(crate) resource_creation: u64,
    pub(crate) efficiency: Option<bool>,
}

pub(crate) trait PriorityReader {
    type Target;
    type Properties;
    type Reading;

    fn efficiency(enabled: bool) -> Self::Reading;
    fn gpu(
        &mut self,
        target: &Self::Target,
        allow: bool,
        guard: &ProcessGuardSettings,
    ) -> Option<Self::Reading>;
    fn open(&mut self, target: &Self::Target, allow: bool) -> Option<Self::Properties>;
    fn read(&mut self, properties: &Self::Properties, column: Column) -> Option<Self::Reading>;
}

impl PriorityPlan {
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

    pub(crate) fn enabled(&self) -> bool {
        self.efficiency || self.gpu_guard.is_some() || self.queries.iter().any(Option::is_some)
    }

    pub(crate) fn needs_session(&self) -> bool {
        !self.allow_cross_session
    }

    pub(crate) fn observe<R: PriorityReader>(
        &self,
        reader: &mut R,
        session: Option<u32>,
        row: Sample,
        target: impl FnOnce() -> Option<R::Target>,
        mut record: impl FnMut(Column, R::Reading),
    ) {
        let allow = self.allow_cross_session;
        if (!allow && (session.is_none() || row.session != session))
            || row.creation != Some(row.resource_creation)
        {
            return;
        }
        if self.efficiency {
            if let Some(enabled) = row.efficiency {
                record(Column::EfficiencyMode, R::efficiency(enabled));
            }
        }
        let query = self.queries.iter().any(Option::is_some);
        if !query && self.gpu_guard.is_none() {
            return;
        }
        let Some(target) = target() else { return };
        if let Some(guard) = &self.gpu_guard {
            if let Some(value) = reader.gpu(&target, allow, guard) {
                record(Column::GpuPriority, value);
            }
        }
        if !query {
            return;
        }
        let Some(properties) = reader.open(&target, allow) else {
            return;
        };
        for &column in self.queries.iter().flatten() {
            if let Some(value) = reader.read(&properties, column) {
                record(column, value);
            }
        }
    }
}

#[cfg(test)]
mod tests;

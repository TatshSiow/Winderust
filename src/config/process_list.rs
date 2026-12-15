use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessListColumn {
    Name,
    Pid,
    Status,
    Cpu,
    CpuTime,
    Gpu,
    WorkingSet,
    PrivateCommit,
    DedicatedGpuMemory,
    SharedGpuMemory,
    ProcessPriority,
    ThreadPriority,
    IoPriority,
    GpuPriority,
    MemoryPriority,
    DynamicPriorityBoost,
    EfficiencyMode,
    User,
}

impl ProcessListColumn {
    pub(crate) const PRIORITY: [Self; 7] = [
        Self::ProcessPriority,
        Self::ThreadPriority,
        Self::IoPriority,
        Self::GpuPriority,
        Self::MemoryPriority,
        Self::DynamicPriorityBoost,
        Self::EfficiencyMode,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessListStatus {
    AccessDenied,
    Active,
    EfficiencyMode,
    Suspended,
    SystemProtected,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProcessListSettings {
    pub grouped: bool,
    pub memory_percentage: bool,
    pub hidden_columns: Vec<ProcessListColumn>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub priority_columns: Vec<ProcessListColumn>,
    pub hidden_statuses: Vec<ProcessListStatus>,
}

impl ProcessListSettings {
    pub(crate) fn is_default(&self) -> bool {
        self == &Self::default()
    }

    pub(crate) fn shows_column(&self, column: ProcessListColumn) -> bool {
        if ProcessListColumn::PRIORITY.contains(&column) {
            self.priority_columns.contains(&column)
        } else {
            column == ProcessListColumn::Name || !self.hidden_columns.contains(&column)
        }
    }

    pub(crate) fn gpu_usage_visible(&self) -> bool {
        self.shows_column(ProcessListColumn::Gpu)
    }

    pub(crate) fn gpu_memory_visible(&self) -> bool {
        self.shows_column(ProcessListColumn::DedicatedGpuMemory)
            || self.shows_column(ProcessListColumn::SharedGpuMemory)
    }
}

impl Default for ProcessListSettings {
    fn default() -> Self {
        Self {
            grouped: true,
            memory_percentage: false,
            hidden_columns: Vec::new(),
            priority_columns: Vec::new(),
            hidden_statuses: vec![
                ProcessListStatus::AccessDenied,
                ProcessListStatus::Unavailable,
            ],
        }
    }
}

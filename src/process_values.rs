//! Shared catalog and sample values. A row alone never authorizes a process operation.
use std::{collections::BTreeSet, path::PathBuf, sync::Arc, time::Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub id: u32,
    pub creation_time: Option<u64>,
    pub parent_id: Option<u32>,
    pub session_id: Option<u32>,
    pub user_name: Option<Arc<str>>,
    pub is_service_account: Option<bool>,
    pub is_critical: Option<bool>,
    pub can_set_information: bool,
    pub name: String,
    pub image_path: Option<PathBuf>,
}

impl ProcessInfo {
    pub(crate) fn is_interactive_non_service(&self, service_ids: &BTreeSet<u32>) -> bool {
        self.session_id.is_some_and(|id| id != 0)
            && self.is_service_account == Some(false)
            && !service_ids.contains(&self.id)
    }

    pub(crate) fn from_entry(id: u32, parent_id: u32, name: String) -> Self {
        Self {
            id,
            creation_time: None,
            parent_id: (parent_id != 0).then_some(parent_id),
            session_id: None,
            user_name: None,
            is_service_account: None,
            is_critical: None,
            can_set_information: false,
            name,
            image_path: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ProcessResourceSample {
    pub cpu: ProcessCpuSample,
    pub creation_time: u64,
    pub working_set_bytes: Option<u64>,
    pub private_commit_bytes: Option<u64>,
    pub efficiency_mode: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForegroundProcess {
    pub id: u32,
    pub name: String,
    pub executable_path: PathBuf,
    pub(crate) is_critical: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessCpuSample {
    pub cpu_time_100ns: u64,
    pub sampled_at: Instant,
}

pub fn same_process_name(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

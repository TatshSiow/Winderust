//! Read verified process properties. No native handle escapes to the caller.
use std::collections::BTreeMap;

use super::{
    verified_process::{
        open_gpu_query, open_property_query, retained_process_error, VerificationError,
    },
    ProcessOperationError,
};
use crate::{
    config::{
        ProcessDynamicPriorityBoostSetting, ProcessGpuPrioritySetting, ProcessGuardSettings,
        ProcessIoPrioritySetting, ProcessMemoryPrioritySetting, ProcessPrioritySetting,
        ProcessThreadPrioritySetting,
    },
    foreground::ProcessActionTarget,
    win_util::WinHandle,
};

pub(super) mod affinity;
pub(super) mod dynamic_priority_boost;
pub(crate) mod gpu_priority;
pub(crate) mod io_priority;
pub(crate) mod memory_priority;
pub(crate) mod priority_efficiency;
pub(crate) mod thread_priority;

/// Holds the same verified process object across the five property queries.
pub(crate) struct ProcessProperties {
    id: u32,
    handle: WinHandle,
}

impl ProcessProperties {
    pub(crate) fn open(
        target: &ProcessActionTarget,
        allow: bool,
    ) -> Result<Self, VerificationError> {
        Ok(Self {
            id: target.id,
            handle: open_property_query(target, allow)?,
        })
    }

    pub(crate) fn priority(&self) -> Result<ProcessPrioritySetting, VerificationError> {
        let raw = read_priority(&self.handle)?;
        priority_efficiency::priority_setting(raw).ok_or_else(|| {
            VerificationError::Unavailable(format!(
                "Windows returned unsupported Process Priority value {raw}."
            ))
        })
    }

    pub(crate) fn io_priority(&self) -> Result<ProcessIoPrioritySetting, VerificationError> {
        let raw = io_priority::query(&self.handle).map_err(|error| {
            retained_process_error(&self.handle, io_priority::io_priority_error(error))
        })?;
        io_priority::io_priority_from_raw(raw)
            .map(Into::into)
            .ok_or_else(|| {
                VerificationError::Unavailable(format!(
                    "Windows returned unsupported I/O priority value {raw}."
                ))
            })
    }

    pub(crate) fn memory_priority(
        &self,
    ) -> Result<ProcessMemoryPrioritySetting, VerificationError> {
        let raw = memory_priority::query(&self.handle).map_err(|error| {
            retained_process_error(&self.handle, memory_priority::process_error(error))
        })?;
        memory_priority::memory_priority_from_raw(raw)
            .map(Into::into)
            .ok_or_else(|| {
                VerificationError::Unavailable(format!(
                    "Windows reported unsupported Memory Priority value {raw}."
                ))
            })
    }

    pub(crate) fn dynamic_priority_boost(
        &self,
    ) -> Result<ProcessDynamicPriorityBoostSetting, VerificationError> {
        let disabled = dynamic_priority_boost::query_disabled(&self.handle)
            .map_err(|error| retained_process_error(&self.handle, error.into()))?;
        Ok(if disabled {
            ProcessDynamicPriorityBoostSetting::Disabled
        } else {
            ProcessDynamicPriorityBoostSetting::Enabled
        })
    }

    /// None means that two verified threads had different priorities.
    pub(crate) fn thread_priority<E: Clone + From<VerificationError>>(
        &self,
        inventory: &mut ThreadCache<E>,
    ) -> Result<Option<ProcessThreadPrioritySetting>, E> {
        let ids = inventory.ids(self.id, || {
            thread_priority::thread_inventory()
                .map_err(|error| thread_priority::map_thread_priority_error(error).into())
        })?;
        if ids.is_empty() {
            return Err(VerificationError::ProcessExited.into());
        }
        let mut current = None;
        for &thread_id in ids {
            let priority = thread_priority::query_thread_for_process(thread_id, self.id)
                .map_err(thread_priority::map_thread_priority_error)?;
            if current.is_some_and(|existing| existing != priority) {
                return Ok(None);
            }
            current = Some(priority);
        }
        current
            .map(thread_priority::thread_priority_setting_from_value)
            .transpose()
            .map_err(|error| VerificationError::Unavailable(error).into())
    }
}

fn read_priority(process: &WinHandle) -> Result<u32, VerificationError> {
    priority_efficiency::query_priority(process)
        .map_err(|error| retained_process_error(process, error.into()))
}

pub(crate) fn current_efficiency_mode(
    target: &ProcessActionTarget,
    allow: bool,
) -> Result<bool, VerificationError> {
    let process = open_property_query(target, allow)?;
    let priority = read_priority(&process)?;
    let power = priority_efficiency::query_power(&process).map_err(|error| {
        retained_process_error(&process, priority_efficiency::power_throttling_error(error))
    })?;
    Ok(priority_efficiency::efficiency_mode_enabled(
        priority, power,
    ))
}

pub(crate) fn current_process_affinity(
    target: &ProcessActionTarget,
    allow: bool,
) -> Result<usize, VerificationError> {
    let process = open_property_query(target, allow)?;
    affinity::validate_group_zero_affinity(&process)?;
    Ok(affinity::query_affinity(&process)?.0)
}

pub(crate) fn current_process_gpu_priority(
    target: &ProcessActionTarget,
    allow: bool,
    guard: &ProcessGuardSettings,
) -> Result<ProcessGpuPrioritySetting, VerificationError> {
    let process = open_gpu_query(target, allow, guard)?;
    let raw = gpu_priority::query(&process).map_err(|error| {
        retained_process_error(&process, gpu_priority::gpu_error("query", error))
    })?;
    gpu_priority::gpu_priority_from_raw(raw)
        .map(Into::into)
        .ok_or_else(|| {
            VerificationError::Unavailable(format!(
                "Windows returned unsupported GPU priority value {raw}."
            ))
        })
}

pub(crate) type ThreadInventory = ThreadCache<VerificationError>;

/// Cache discovery once, including a failed attempt. Each reader or controller
/// owns its own operation-scoped cache and retains its own error type.
pub(crate) struct ThreadCache<E>(Option<Result<BTreeMap<u32, Vec<u32>>, E>>);

impl<E> Default for ThreadCache<E> {
    fn default() -> Self {
        Self(None)
    }
}

impl<E: Clone> ThreadCache<E> {
    pub(crate) fn failed(&self) -> bool {
        matches!(self.0, Some(Err(_)))
    }

    pub(crate) fn requested(&self) -> bool {
        self.0.is_some()
    }

    pub(crate) fn ids(
        &mut self,
        process_id: u32,
        discover: impl FnOnce() -> Result<BTreeMap<u32, Vec<u32>>, E>,
    ) -> Result<&[u32], E> {
        match self.0.get_or_insert_with(discover) {
            Ok(inventory) => Ok(inventory.get(&process_id).map_or(&[], Vec::as_slice)),
            Err(error) => Err(error.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_discovery_is_lazy_and_retries_only_in_a_new_operation() {
        let mut first = ThreadInventory::default();
        assert!(!first.requested());
        let error = VerificationError::Unavailable("snapshot unavailable".into());
        assert_eq!(first.ids(7, || Err(error.clone())), Err(error.clone()));
        assert!(first.failed());
        assert_eq!(
            first.ids(8, || panic!("retried failed discovery")),
            Err(error)
        );

        let mut next = ThreadInventory::default();
        assert!(!next.requested());
        let discover = || Ok(BTreeMap::from([(7, vec![71, 72]), (8, vec![81])]));
        assert_eq!(next.ids(7, discover), Ok([71, 72].as_slice()));
        assert!(next.requested());
        assert!(!next.failed());
        assert_eq!(
            next.ids(8, || panic!("repeated discovery")),
            Ok([81].as_slice())
        );
    }
}

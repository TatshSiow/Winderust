use crate::{
    action_log::{ActionLog, ActionLogFeature, ActionLogResult},
    control::process::ProcessControlError,
    cpu::ProcessCpuSample,
    foreground::process_list::process_cpu_times,
};
use std::time::Instant;

pub(super) fn process_cpu_sample(process_id: u32) -> Option<(ProcessCpuSample, u64)> {
    let (creation_time, cpu_time_100ns) = process_cpu_times(process_id)?;
    Some((
        ProcessCpuSample {
            cpu_time_100ns,
            sampled_at: Instant::now(),
        },
        creation_time,
    ))
}

#[derive(Default)]
pub(super) struct PriorityFailures {
    pub(super) count: usize,
    pub(super) last_error: Option<String>,
}

impl PriorityFailures {
    pub(super) fn record_control_error(
        &mut self,
        action: &str,
        process_id: u32,
        process_name: &str,
        error: ProcessControlError,
        action_log: &mut ActionLog,
    ) {
        if error == ProcessControlError::ProcessExited {
            return;
        }
        self.record_message(
            action,
            process_id,
            process_name,
            error.to_string(),
            action_log,
        );
    }

    pub(super) fn record_message(
        &mut self,
        action: &str,
        process_id: u32,
        process_name: &str,
        message: String,
        action_log: &mut ActionLog,
    ) {
        self.count += 1;
        if self.last_error.is_none() {
            self.last_error = Some(process_failure_message(
                action,
                process_id,
                process_name,
                &message,
            ));
        }
        action_log.record(
            ActionLogFeature::AdaptiveEngine,
            Some(process_id),
            process_name.to_owned(),
            ActionLogResult::Failed,
            message,
        );
    }
}

pub(super) fn process_failure_message(
    action: &str,
    process_id: u32,
    process_name: &str,
    message: &str,
) -> String {
    let name = if process_name.is_empty() {
        "process"
    } else {
        process_name
    };
    format!("{action} {name} ({process_id}): {message}")
}

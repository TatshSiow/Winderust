//! Keep confirmed restrictions and retryable warnings in separate capture windows.
use std::{
    collections::{btree_map::Entry, BTreeMap},
    path::Path,
    time::Instant,
};

use super::{
    gpu_priority_summary_log_due, process_count_label, ActionLog, ActionLogFeature,
    ActionLogResult, GpuPriorityApplyOutcome, GpuPriorityManager, GpuPrioritySkip,
    ProcessControlError, ProcessInstance,
};

// Keep accurate counts for the whole window. Only the first instances need
// names and error strings, even during heavy process churn.
pub(super) const MAX_SKIP_DETAILS: usize = 32;

pub(super) struct PendingSkip {
    pub(super) kind: GpuPrioritySkip,
    details: Option<Box<SkipDetails>>,
}

struct SkipDetails {
    name: String,
    cause: String,
    observed: Instant,
}

impl GpuPriorityManager {
    pub(super) fn observe_skip_result(
        &mut self,
        instance: ProcessInstance,
        executable_path: &str,
        result: &Result<GpuPriorityApplyOutcome, ProcessControlError>,
        log: &ActionLog,
    ) {
        let (kind, cause) = match result {
            Ok(GpuPriorityApplyOutcome::Win32kRestricted(cause)) => {
                self.pending_skips.remove(&instance);
                self.restriction_log.queue(
                    log.info_skip_capture_generation(),
                    instance,
                    executable_path,
                    GpuPrioritySkip::Win32kRestricted,
                    cause,
                );
                return;
            }
            Err(
                ProcessControlError::Unavailable(cause)
                | ProcessControlError::IdentityUnavailable(cause),
            ) => (GpuPrioritySkip::Unavailable, cause),
            Err(ProcessControlError::AccessDenied(cause)) => {
                self.failure_suppression
                    .suppress_process_failure(executable_path);
                (GpuPrioritySkip::AccessDenied, cause)
            }
            _ => {
                self.pending_skips.remove(&instance);
                return;
            }
        };
        if self.pending_skips.insert(instance, kind) == Some(kind) {
            return;
        }

        self.warning_log.queue(
            log.skip_capture_generation(),
            instance,
            executable_path,
            kind,
            cause,
        );
    }

    pub(super) fn record_pending_skip_summary(&mut self, now: Instant, log: &mut ActionLog) {
        self.warning_log.flush(
            now,
            log,
            log.skip_capture_generation(),
            ActionLogResult::Skipped,
        );
        self.restriction_log.flush(
            now,
            log,
            log.info_skip_capture_generation(),
            ActionLogResult::SkippedInfo,
        );
    }
}

#[derive(Default)]
pub(super) struct SkipWindow {
    pub(super) pending: BTreeMap<ProcessInstance, PendingSkip>,
    generation: Option<u64>,
    last_logged_at: Option<Instant>,
}

impl SkipWindow {
    fn sync_capture(&mut self, generation: Option<u64>) -> bool {
        if self.generation != generation {
            // Forget unpublished names, but preserve retry and suppression state.
            self.pending.clear();
            self.last_logged_at = None;
            self.generation = generation;
        }
        generation.is_some()
    }

    fn queue(
        &mut self,
        generation: Option<u64>,
        instance: ProcessInstance,
        executable_path: &str,
        kind: GpuPrioritySkip,
        cause: &str,
    ) {
        if !self.sync_capture(generation) {
            return;
        }
        let include_detail = self.pending.len() < MAX_SKIP_DETAILS;
        match self.pending.entry(instance) {
            Entry::Vacant(slot) => {
                let details = include_detail.then(|| {
                    let name = Path::new(executable_path)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or_default()
                        .to_owned();
                    Box::new(SkipDetails {
                        name,
                        cause: cause.to_owned(),
                        observed: Instant::now(),
                    })
                });
                slot.insert(PendingSkip { kind, details });
            }
            Entry::Occupied(mut slot) => {
                // A denial takes precedence even if the same instance is
                // temporarily unavailable again before we publish the row.
                let previous = slot.get_mut();
                if kind == GpuPrioritySkip::AccessDenied && previous.kind != kind {
                    previous.kind = kind;
                    if let Some(detail) = &mut previous.details {
                        cause.clone_into(&mut detail.cause);
                        detail.observed = Instant::now();
                    }
                }
            }
        }
    }

    fn flush(
        &mut self,
        now: Instant,
        log: &mut ActionLog,
        generation: Option<u64>,
        result: ActionLogResult,
    ) {
        if !self.sync_capture(generation)
            || self.pending.is_empty()
            || !gpu_priority_summary_log_due(self.last_logged_at, now)
        {
            return;
        }
        self.last_logged_at = Some(now);
        let pending = std::mem::take(&mut self.pending);
        let total = pending.len();
        let mut reason = if result == ActionLogResult::SkippedInfo {
            format!(
                "Skipped GPU priority for {} with restricted Windows graphics calls.",
                process_count_label(total)
            )
        } else {
            let denied = pending
                .values()
                .filter(|skip| skip.kind == GpuPrioritySkip::AccessDenied)
                .count();
            gpu_priority_skip_summary_message(total - denied, denied)
        };
        let mut process_id = None;
        let mut process_name = String::new();
        for ((pid, created), skip) in pending {
            let Some(detail) = skip.details else { continue };
            let started = process_start_label(created);
            if total == 1 {
                process_id = Some(pid);
                process_name = detail.name;
                reason.push_str(&format!(" {} Process started {started}.", detail.cause));
            } else {
                reason.push_str(&format!(
                    " {} (PID {pid}, started {started}) — {}",
                    detail.name, detail.cause
                ));
            }
            let delay = now.saturating_duration_since(detail.observed).as_secs();
            if delay > 0 {
                reason.push_str(&format!(" Observed {delay} s before this summary."));
            }
        }
        if total > MAX_SKIP_DETAILS {
            reason.push_str(&format!(
                " Details omitted for {}.",
                process_count_label(total - MAX_SKIP_DETAILS)
            ));
        }
        log.record(
            ActionLogFeature::GpuPriority,
            process_id,
            process_name,
            result,
            reason,
        );
    }
}

fn process_start_label(creation_time: u64) -> String {
    // Windows FILETIME uses 100 ns ticks since 1601. Keep full precision
    // so two generations of the same PID remain distinguishable on export.
    const UNIX_EPOCH_FILETIME: i128 = 116_444_736_000_000_000;
    let nanos = (i128::from(creation_time) - UNIX_EPOCH_FILETIME) * 100;
    jiff::Timestamp::from_nanosecond(nanos)
        .map(|time| time.to_string())
        .unwrap_or_else(|_| format!("at FILETIME {creation_time}"))
}

fn gpu_priority_skip_summary_message(
    unavailable_count: usize,
    access_denied_count: usize,
) -> String {
    let total = unavailable_count + access_denied_count;
    match (unavailable_count, access_denied_count) {
        (unavailable, 0) => format!(
            "GPU priority was unavailable for {}.",
            process_count_label(unavailable)
        ),
        (0, denied) => format!(
            "Skipped GPU priority for {} because access was denied.",
            process_count_label(denied)
        ),
        (unavailable, denied) => format!(
            "Skipped GPU priority for {}. GPU priority was unavailable for {}, and access was denied for {}.",
            process_count_label(total),
            process_count_label(unavailable),
            process_count_label(denied)
        ),
    }
}

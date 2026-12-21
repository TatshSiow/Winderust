use super::*;

pub(super) fn wait_for_wake(
    shared: &SharedAutomationState,
    wait_for: Option<Duration>,
    observed_generation: u64,
) -> bool {
    let next_pass = wait_for.and_then(|delay| Instant::now().checked_add(delay));
    wait_for_work(shared, observed_generation, WorkerWait::Active(next_pass))
}

pub(super) fn commit_worker_exit(shared: &SharedAutomationState, observed_generation: u64) -> bool {
    wait_for_work(shared, observed_generation, WorkerWait::Retiring)
}

enum WorkerWait {
    Active(Option<Instant>),
    Retiring,
}

// A failed settings save needs an application update, not a new policy pass.
// Keep the original pass deadline across retry notifications and spurious wakes.
fn wait_for_work(
    shared: &SharedAutomationState,
    observed_generation: u64,
    mode: WorkerWait,
) -> bool {
    let mut state = shared.lock_state();
    // A retiring worker has already released its controllers. Tray visibility
    // and clearing the parked log need no new pass, even during the callback.
    let retry_only =
        matches!(mode, WorkerWait::Retiring) && state.pending_auto_exclusions_retry_at.is_some();
    loop {
        if state.stop_requested {
            if matches!(mode, WorkerWait::Retiring) {
                state.worker_accepting_work = false;
            }
            return true;
        }
        let now = Instant::now();
        let retry = state.pending_auto_exclusions_retry_at;
        if retry.is_some_and(|deadline| now >= deadline) {
            // Disarm exactly once. The patch remains queued until the workspace takes it.
            state.pending_auto_exclusions_retry_at = None;
            drop(state);
            wake_auto_exclusions(shared);
            state = shared.lock_state();
            continue;
        }
        if state.change_generation != observed_generation
            && (!retry_only
                || state.pending_events.settings_changed
                || !state.process_control_commands.is_empty())
        {
            return false;
        }
        let deadline = match mode {
            WorkerWait::Retiring if retry.is_none() => {
                state.worker_accepting_work = false;
                return true;
            }
            WorkerWait::Retiring | WorkerWait::Active(None) => retry,
            WorkerWait::Active(Some(next)) => Some(retry.map_or(next, |at| at.min(next))),
        };
        let waited = if let Some(deadline) = deadline {
            let remaining = deadline.saturating_duration_since(now);
            if remaining.is_zero() {
                return false;
            }
            shared
                .changed
                .wait_timeout(state, remaining)
                .map(|(state, _)| state)
                .map_err(|poisoned| poisoned.into_inner().0)
        } else {
            shared
                .changed
                .wait(state)
                .map_err(std::sync::PoisonError::into_inner)
        };
        #[cfg(test)]
        super::tests::idle_profile::record_wake();
        state = waited.unwrap_or_else(|mut state| {
            shared.stop_after_state_failure(&mut state);
            state
        });
    }
}

pub(super) fn input_hook_should_check_activity(
    settings: &Settings,
    events: InputHookEvents,
) -> bool {
    std::iter::once(settings)
        .chain(settings.on_battery.as_deref())
        .any(|settings| {
            settings.general.enabled
                && activity_power_plan_required(settings)
                && ((events.keyboard && settings.by_activity.input_detection.keyboard)
                    || (events.mouse && settings.by_activity.input_detection.mouse))
        })
}

pub(super) fn input_hook_should_check_app_switch(
    settings: &Settings,
    events: InputHookEvents,
) -> bool {
    app_suspension_focus_hooks_required(settings) && events.app_switch
}

pub(super) fn input_hook_should_check_app_switch_mouse_click(
    settings: &Settings,
    events: InputHookEvents,
) -> bool {
    app_suspension_focus_hooks_required(settings) && events.mouse_click
}

pub(super) fn process_ids_have_new_entries(
    known_process_ids: &mut Vec<u32>,
    current_ids: &mut Vec<u32>,
) -> bool {
    current_ids.retain(|&id| id != 0);
    current_ids.sort_unstable();
    current_ids.dedup();
    if current_ids == known_process_ids {
        return false;
    }
    let has_new_entries = !known_process_ids.is_empty()
        && current_ids
            .iter()
            .any(|id| known_process_ids.binary_search(id).is_err());
    std::mem::swap(known_process_ids, current_ids);
    has_new_entries
}

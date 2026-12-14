use super::*;

pub(super) fn wait_for_wake(
    shared: &SharedAutomationState,
    wait_for: Option<Duration>,
    observed_generation: u64,
) -> bool {
    let state = shared.lock_state();
    if state.stop_requested {
        return true;
    }
    if state.change_generation != observed_generation {
        return false;
    }

    let state = match wait_for {
        Some(wait_for) => shared
            .changed
            .wait_timeout(state, wait_for)
            .map(|(state, _)| state)
            .map_err(|poisoned| poisoned.into_inner().0),
        None => shared
            .changed
            .wait(state)
            .map_err(std::sync::PoisonError::into_inner),
    };
    #[cfg(test)]
    super::tests::idle_profile::record_wake();
    match state {
        Ok(state) => state.stop_requested,
        Err(mut state) => {
            shared.stop_after_state_failure(&mut state);
            true
        }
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

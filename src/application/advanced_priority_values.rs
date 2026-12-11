use crate::config::Settings;

pub(crate) fn sanitize_advanced(settings: &mut Settings) {
    if let Some(battery) = &mut settings.on_battery {
        sanitize_advanced(battery);
    }
    sanitize_visible_window_priority_values(settings);
    settings.process_priority.background_priority = settings
        .process_priority
        .background_priority
        .safe_when_advanced_disabled();
    settings.process_priority.foreground_priority = settings
        .process_priority
        .foreground_priority
        .safe_when_advanced_disabled();
    settings.thread_priority.background_priority = settings
        .thread_priority
        .background_priority
        .safe_when_advanced_disabled();
    settings.thread_priority.foreground_priority = settings
        .thread_priority
        .foreground_priority
        .safe_when_advanced_disabled();
    settings.io_priority.background_priority = settings
        .io_priority
        .background_priority
        .safe_when_advanced_disabled();
    settings.io_priority.foreground_priority = settings
        .io_priority
        .foreground_priority
        .safe_when_advanced_disabled();
    settings.gpu_priority.background_priority = settings
        .gpu_priority
        .background_priority
        .safe_when_advanced_disabled();
    settings.gpu_priority.foreground_priority = settings
        .gpu_priority
        .foreground_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .io_priority
        .background_priority = settings
        .adaptive_engine_process
        .io_priority
        .background_priority
        .safe_when_advanced_disabled();
    settings.adaptive_engine_process.background_priority = settings
        .adaptive_engine_process
        .background_priority
        .safe_when_advanced_disabled();
    settings.adaptive_engine_process.focus_process_priority = settings
        .adaptive_engine_process
        .focus_process_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .io_priority
        .foreground_priority = settings
        .adaptive_engine_process
        .io_priority
        .foreground_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .thread_priority
        .background_priority = settings
        .adaptive_engine_process
        .thread_priority
        .background_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .thread_priority
        .foreground_priority = settings
        .adaptive_engine_process
        .thread_priority
        .foreground_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .gpu_priority
        .background_priority = settings
        .adaptive_engine_process
        .gpu_priority
        .background_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .gpu_priority
        .foreground_priority = settings
        .adaptive_engine_process
        .gpu_priority
        .foreground_priority
        .safe_when_advanced_disabled();
    for rule in &mut settings.process_priority.exclusions {
        let foreground = rule
            .process_priority_override(true, false)
            .safe_when_advanced_disabled();
        let visible_window = rule
            .process_priority_override(false, true)
            .safe_when_advanced_disabled();
        let background = rule
            .process_priority_override(false, false)
            .safe_when_advanced_disabled();
        rule.set_process_priority_override(true, false, foreground);
        rule.set_process_priority_override(false, true, visible_window);
        rule.set_process_priority_override(false, false, background);
    }
    for rule in &mut settings.thread_priority.exclusions {
        let foreground = rule
            .thread_priority_override(true, false)
            .safe_when_advanced_disabled();
        let visible_window = rule
            .thread_priority_override(false, true)
            .safe_when_advanced_disabled();
        let background = rule
            .thread_priority_override(false, false)
            .safe_when_advanced_disabled();
        rule.set_thread_priority_override(true, false, foreground);
        rule.set_thread_priority_override(false, true, visible_window);
        rule.set_thread_priority_override(false, false, background);
    }
    for rule in &mut settings.io_priority.exclusions {
        let foreground = rule
            .io_priority_override(true, false)
            .safe_when_advanced_disabled();
        let visible_window = rule
            .io_priority_override(false, true)
            .safe_when_advanced_disabled();
        let background = rule
            .io_priority_override(false, false)
            .safe_when_advanced_disabled();
        rule.set_io_priority_override(true, false, foreground);
        rule.set_io_priority_override(false, true, visible_window);
        rule.set_io_priority_override(false, false, background);
    }
    for rule in &mut settings.gpu_priority.exclusions {
        let foreground = rule
            .gpu_priority_override(true, false)
            .safe_when_advanced_disabled();
        let visible_window = rule
            .gpu_priority_override(false, true)
            .safe_when_advanced_disabled();
        let background = rule
            .gpu_priority_override(false, false)
            .safe_when_advanced_disabled();
        rule.set_gpu_priority_override(true, false, foreground);
        rule.set_gpu_priority_override(false, true, visible_window);
        rule.set_gpu_priority_override(false, false, background);
    }
}
fn sanitize_visible_window_priority_values(settings: &mut Settings) {
    settings.process_priority.visible_window_priority = settings
        .process_priority
        .visible_window_priority
        .safe_when_advanced_disabled();
    settings.thread_priority.visible_window_priority = settings
        .thread_priority
        .visible_window_priority
        .safe_when_advanced_disabled();
    settings.io_priority.visible_window_priority = settings
        .io_priority
        .visible_window_priority
        .safe_when_advanced_disabled();
    settings.gpu_priority.visible_window_priority = settings
        .gpu_priority
        .visible_window_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .io_priority
        .visible_window_priority = settings
        .adaptive_engine_process
        .io_priority
        .visible_window_priority
        .safe_when_advanced_disabled();
    settings.adaptive_engine_process.visible_window_priority = settings
        .adaptive_engine_process
        .visible_window_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .thread_priority
        .visible_window_priority = settings
        .adaptive_engine_process
        .thread_priority
        .visible_window_priority
        .safe_when_advanced_disabled();
    settings
        .adaptive_engine_process
        .gpu_priority
        .visible_window_priority = settings
        .adaptive_engine_process
        .gpu_priority
        .visible_window_priority
        .safe_when_advanced_disabled();
}

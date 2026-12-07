mod action_log;
mod adaptive_engine;
mod adaptive_processor_power;
mod advanced_power_plan_tuning;
mod animated_controls;
mod app_picker;
mod app_suspension;
mod by_activity;
mod cpu_allocation;
mod cpu_limiter;
mod dashboard;
mod design;
mod efficiency_mode;
mod feature_tabs;
mod hotkeys;
mod instance_balancing;
mod instance_limits;
mod interrupt_timing;
mod keep_running;
mod keyboard_focus;
mod memory_trim;
mod modal;
mod motion;
mod navigation;
mod pickers;
mod popover;
mod power_plan_control;
mod power_rules;
mod priority_control;
mod process_list;
mod process_power_plans;
mod resource_thresholds;
mod scrolling;
mod select;
mod settings_pages;
mod sleep_prevention;
mod status_rail;
mod tasks;
mod timer_resolution;
mod widgets;
mod win32_priority_separation;
mod window_frame;

pub(crate) mod app;
pub(crate) mod assets;
pub(crate) mod process_rules;

pub(crate) use crate::application::navigation::Page;
fn load_process_icon(
    path: &std::path::Path,
) -> Option<std::sync::Arc<iced::widget::image::Handle>> {
    crate::process_icon::load_process_icon_bmp(path)
        .map(|bytes| std::sync::Arc::new(iced::widget::image::Handle::from_bytes(bytes)))
}

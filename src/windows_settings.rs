//! Host wires the two persistent Windows actions into the settings save lifecycle.
use crate::{
    application::settings::WindowsSettings,
    backend::startup,
    config::{startup::StartupRegistrationError, Settings},
    control::process_priority_at_launch,
};
use std::collections::BTreeSet;

#[derive(Debug, Default)]
pub(crate) struct SystemWindowsSettings;

impl WindowsSettings for SystemWindowsSettings {
    fn set_startup_enabled(&self, enabled: bool) -> Result<(), StartupRegistrationError> {
        startup::set_startup_with_windows(enabled)
    }
    fn reconcile_launch_priority(
        &self,
        settings: &Settings,
        previous_paths: &BTreeSet<String>,
    ) -> Result<(), String> {
        process_priority_at_launch::reconcile(settings, previous_paths)
    }
}

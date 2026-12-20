//! Submission from a live Process List selection. A row is never proof of authority.
use rust_i18n::t;
use std::{path::Path, sync::Arc};

use super::{live_action_available, menu::SettingAction, snapshot_target};
use crate::{
    application::{settings::SettingsResult, SettingsEditor},
    config::{ProcessGuardSettings, ProcessListSettings},
    foreground,
    process_values::ProcessInfo,
    runtime::automation::{RuntimeFeatureStatus, RuntimeHandle},
};

pub(crate) struct Selection {
    pub(crate) name: String,
    pub(crate) processes: Vec<ProcessInfo>,
    nested: bool,
}

impl Selection {
    pub(crate) fn new(processes: Vec<ProcessInfo>, nested: bool) -> Option<Self> {
        Some(Self {
            name: processes.first()?.name.clone(),
            processes,
            nested,
        })
    }

    pub(crate) fn path(&self) -> Option<&Path> {
        self.processes
            .first()?
            .image_path
            .as_deref()
            .filter(|path| !path.as_os_str().is_empty())
    }

    pub(crate) fn refresh(&mut self, population: &[ProcessInfo]) -> bool {
        self.processes.iter_mut().all(|selected| {
            let Some(current) = population.iter().find(|current| {
                current.id == selected.id && current.creation_time == selected.creation_time
            }) else {
                return false;
            };
            selected.clone_from(current);
            true
        })
    }

    pub(crate) fn can_act(&self, guard: &ProcessGuardSettings) -> bool {
        self.processes
            .iter()
            .any(|p| live_action_available(p, guard))
    }

    pub(crate) fn can_stop(&self, guard: &ProcessGuardSettings) -> bool {
        self.can_act(guard)
            && self
                .processes
                .iter()
                .all(|process| snapshot_target(process, guard).is_ok())
    }

    pub(crate) fn has_tree(&self, population: &[ProcessInfo]) -> bool {
        self.nested
            || self.processes.len() > 1
            || self.processes.iter().any(|parent| {
                population.iter().any(|child| {
                    child.id != parent.id
                        && child.parent_id == Some(parent.id)
                        && parent
                            .creation_time
                            .zip(child.creation_time)
                            .is_none_or(|(p, c)| c >= p)
                })
            })
    }
}

pub(crate) fn suspended(process: &ProcessInfo, status: &[(u32, u64)]) -> bool {
    process
        .creation_time
        .is_some_and(|creation| status.binary_search(&(process.id, creation)).is_ok())
}

pub(crate) fn suspend_options(
    selection: &Selection,
    status: &[(u32, u64)],
    eligible: bool,
    guard: &ProcessGuardSettings,
) -> (bool, bool) {
    let resume = selection.processes.iter().any(|p| suspended(p, status));
    let allowed = eligible
        && (resume
            || selection.processes.iter().any(|p| {
                live_action_available(p, guard)
                    && p.session_id.is_some_and(|session| session != 0)
                    && p.is_service_account == Some(false)
            }));
    (resume, allowed)
}

pub(crate) enum Command {
    Setting(SettingAction),
    Suspend(bool),
    Trim,
    Location,
    Properties,
    Stop { tree: bool },
}

#[derive(Clone, Copy)]
pub(crate) struct Commands<'a>(&'a Arc<RuntimeHandle>);

impl<'a> Commands<'a> {
    pub(crate) fn new(runtime: &'a Arc<RuntimeHandle>) -> Self {
        Self(runtime)
    }

    pub(crate) fn set_preferences(
        self,
        settings: &mut SettingsEditor,
        preferences: ProcessListSettings,
    ) -> SettingsResult<()> {
        if settings.set_process_list_settings(preferences)? {
            self.0
                .replace_settings(&settings.runtime_settings_snapshot());
        }
        Ok(())
    }

    // Only the existing UI job owns the request and waits for its result.
    pub(crate) fn prepare(
        self,
        command: Command,
        processes: Vec<ProcessInfo>,
        guard: &ProcessGuardSettings,
    ) -> impl FnOnce() -> Result<(), String> + Send + 'static {
        let runtime = Arc::clone(self.0);
        let guard = guard.clone();
        move || {
            let result = match command {
                Command::Location | Command::Properties => {
                    let path = processes
                        .first()
                        .and_then(|p| p.image_path.as_deref())
                        .ok_or_else(|| t!("process_list.no_action_targets").to_string())?;
                    return if matches!(command, Command::Location) {
                        foreground::open_process_location(path)
                    } else {
                        foreground::open_process_properties(path)
                    };
                }
                Command::Stop { tree } => {
                    return stop(&runtime, &processes, tree, &guard);
                }
                Command::Setting(setting) => setting.submit(&runtime, &processes, &guard),
                Command::Suspend(value) => runtime.request_app_suspension_process_action(
                    processes
                        .iter()
                        .map(|p| snapshot_target(p, &guard))
                        .collect(),
                    value,
                ),
                Command::Trim => runtime.request_process_memory_trim(
                    processes
                        .iter()
                        .filter(|p| live_action_available(p, &guard))
                        .map(|p| snapshot_target(p, &guard))
                        .collect(),
                ),
            };
            result
                .map_err(|error| error.to_string())?
                .recv()
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())?
                .into_process_list_result()
        }
    }
}

pub(crate) fn suspended_instances(status: &RuntimeFeatureStatus) -> &[(u32, u64)] {
    &status.app_suspension.suspended_process_instances
}

fn stop(
    runtime: &RuntimeHandle,
    processes: &[ProcessInfo],
    tree: bool,
    guard: &ProcessGuardSettings,
) -> Result<(), String> {
    let mut targets = processes
        .iter()
        .map(|p| snapshot_target(p, guard))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    if tree {
        runtime
            .request_stop_tree_intent(&targets)
            .map_err(|error| error.to_string())?;
        targets = foreground::process_tree_action_targets(
            &targets,
            &foreground::list_processes_with_paths()?,
        )?;
    }
    runtime
        .request_process_termination(targets)
        .map_err(|error| error.to_string())?
        .recv()
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())?
        .into_termination_result()
        .map(|_| ())
}

#[cfg(test)]
pub(crate) struct TestSession(Arc<RuntimeHandle>);

#[cfg(test)]
impl TestSession {
    pub(crate) fn new(settings: &mut SettingsEditor) -> Self {
        Self(Arc::new(RuntimeHandle::start(
            &settings.runtime_settings_snapshot(),
        )))
    }
    pub(crate) fn commands(&self) -> Commands<'_> {
        Commands::new(&self.0)
    }
    pub(crate) fn shutdown(&self) -> Result<(), String> {
        self.0.shutdown()
    }
}

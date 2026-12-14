use std::{
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use cpui::{IconName, Tone, Ui, Waker};
use rust_i18n::t;

use super::{
    channel_label, notifications, open_link, readout, row_switch, setting_row, settings_card,
    settings_heading, SettingsEditor,
};
use crate::{
    backend::{
        diagnostics,
        update_checker::{self, ReleaseCheck, UpdateCheckError, UpdateManifest},
    },
    config::{GeneralSettings, UpdateChannel},
};

const MANUAL_CHECK_COOLDOWN: Duration = Duration::from_secs(60);
const RELEASES_URL: &str = "https://github.com/TatshSiow/Winderust/releases";

#[derive(Default)]
pub(super) struct Updates {
    channel: UpdateChannel,
    state: CheckState,
    manual_retry_at: Option<Instant>,
    startup_checked: bool,
}

#[derive(Default)]
enum CheckState {
    #[default]
    Idle,
    Checking {
        result: Receiver<Result<UpdateManifest, UpdateCheckError>>,
        manual: bool,
    },
    Complete(UpdateManifest),
    Failed,
}

impl Updates {
    pub(super) fn startup(&mut self, waker: Waker, saved: &GeneralSettings) {
        if !std::mem::replace(&mut self.startup_checked, true) && saved.check_for_updates {
            self.begin_check(waker, false);
        }
    }

    pub(super) fn available_update(&self) -> Option<&update_checker::AvailableUpdate> {
        self.release()?.available_update.as_ref()
    }

    fn release(&self) -> Option<&ReleaseCheck> {
        match &self.state {
            CheckState::Complete(manifest) => manifest.for_channel(self.channel),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn with_test_update() -> Self {
        Self {
            state: CheckState::Complete(UpdateManifest {
                stable: Some(test_release()),
                pre_release: Some(test_release()),
            }),
            ..Self::default()
        }
    }

    pub(super) fn view(&mut self, ui: &mut Ui<'_>, settings: &mut SettingsEditor) {
        settings_heading(ui, &t!("about.updates"));
        let checking = matches!(self.state, CheckState::Checking { .. });
        let wait = if checking { None } else { self.manual_wait() };
        if let Some(wait) = wait {
            ui.request_repaint_after(wait);
        }
        let cooldown = wait.map(|_| t!("about.update_check_cooldown"));
        settings_card(ui).children(|ui| {
            let mut channel = settings.global().general.update_channel;
            let previous = channel;
            let label = t!("about.update_channel");
            let choices = UpdateChannel::ALL.map(|v| (v, channel_label(v)));
            let check = setting_row(ui, &label, cooldown.as_deref(), |ui| {
                ui.flow().gap(8).children(|ui| {
                    ui.select(&mut channel, &choices).aria_label(&label).w(216);
                    ui.button(t!("about.check_for_updates"))
                        .outline()
                        .disabled(checking || wait.is_some())
                        .clicked()
                })
            });
            if channel != previous {
                settings.edit_global(|draft| draft.general.update_channel = channel);
            }
            if self.channel != channel {
                self.channel = channel;
                ui.request_repaint();
            }
            if check {
                if !self.begin_check(ui.waker(), true) {
                    notifications::error(ui, t!("about.update_check_failed"));
                }
                ui.request_repaint();
            }
            let release = self.release();
            let update = self.available_update();
            let status = match self.state {
                CheckState::Idle => Some(t!("about.not_checked")),
                CheckState::Checking { .. } => Some(t!("about.checking")),
                CheckState::Failed => Some(t!("about.update_check_failed")),
                CheckState::Complete(_) if release.is_none() => {
                    Some(t!("about.no_published_release"))
                }
                CheckState::Complete(_) if update.is_none() => Some(t!("about.up_to_date")),
                CheckState::Complete(_) => None,
            };
            let link = if matches!(self.state, CheckState::Failed) {
                Some(RELEASES_URL)
            } else {
                update.map(|update| update.url.as_str())
            };
            ui.separator();
            setting_row(ui, &t!("about.update_status"), status.as_deref(), |ui| {
                if let Some(link) = link {
                    if ui
                        .button(t!("about.open_release_page"))
                        .icon(IconName::ExternalLink)
                        .primary()
                        .clicked()
                    {
                        open_link(ui, link);
                    }
                }
            });
            ui.separator();
            readout(
                ui,
                "about.latest_version",
                release.map_or("-", |check| &check.latest_version),
            );
            ui.separator();
            readout(ui, "about.current_version", env!("CARGO_PKG_VERSION"));
            ui.separator();
            let mut startup = settings.global().general.check_for_updates;
            let startup_label = t!("about.automatic_check_for_updates_on_startup");
            if setting_row(ui, &startup_label, None, |ui| {
                row_switch(ui, &mut startup, &startup_label)
            }) {
                settings.edit_global(|draft| draft.general.check_for_updates = startup);
            }
        });
    }

    fn manual_wait(&self) -> Option<Duration> {
        self.manual_retry_at
            .and_then(|retry_at| retry_at.checked_duration_since(Instant::now()))
            .filter(|wait| !wait.is_zero())
    }

    fn begin_check(&mut self, waker: Waker, manual: bool) -> bool {
        if matches!(self.state, CheckState::Checking { .. })
            || (manual && self.manual_wait().is_some())
        {
            return false;
        }
        let (send, result) = mpsc::channel();
        match thread::Builder::new()
            .name("winderust-update-check".into())
            .spawn(move || {
                if send.send(update_checker::check()).is_ok() {
                    waker.wake();
                }
            }) {
            Ok(_) => {
                self.state = CheckState::Checking { result, manual };
                self.manual_retry_at = Instant::now().checked_add(MANUAL_CHECK_COOLDOWN);
                true
            }
            Err(error) => {
                diagnostics::error("settings.update_worker.start_failed", &error);
                self.state = CheckState::Failed;
                false
            }
        }
    }

    pub(super) fn poll(&mut self, ui: &mut Ui<'_>, selected: UpdateChannel) {
        self.channel = selected;
        let CheckState::Checking { result, manual } = &self.state else {
            return;
        };
        let manual = *manual;
        self.state = match result.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(Ok(manifest)) => {
                if let Some(release) = manifest
                    .for_channel(selected)
                    .filter(|release| release.available_update.is_some())
                {
                    let message = format!(
                        "{}\n{} {}",
                        t!("about.update_available"),
                        t!("about.latest_version"),
                        release.latest_version,
                    );
                    notifications::report(ui, &message, Tone::Accent);
                }
                CheckState::Complete(manifest)
            }
            Ok(Err(error)) => {
                diagnostics::error("settings.update_check.failed", &error);
                CheckState::Failed
            }
            Err(TryRecvError::Disconnected) => {
                diagnostics::error(
                    "settings.update_check.failed",
                    "The update worker exited without replying.",
                );
                CheckState::Failed
            }
        };
        if manual && matches!(self.state, CheckState::Failed) {
            notifications::error(ui, t!("about.update_check_failed"));
        }
    }
}

#[cfg(test)]
fn test_release() -> ReleaseCheck {
    ReleaseCheck {
        latest_version: "9.0.0".into(),
        available_update: Some(update_checker::AvailableUpdate {
            url: "https://example.invalid/release".into(),
        }),
    }
}

#[cfg(test)]
mod tests;

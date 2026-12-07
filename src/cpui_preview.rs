//! CPUI workspace and read-only preview for Winderust.

mod action_log;
mod adaptive_processor_power;
mod advanced_controls;
mod advanced_power_plan;
mod cpu_pages;
mod dashboard;
mod feature_status;
mod icons;
mod lifecycle;
mod power_pages;
mod priority_pages;
mod process_list;
mod search;
mod settings_pages;
mod table;
mod watchdog;
mod workspace;

pub(super) use workspace::run_workspace;

use table::fitted_table;

use crate::application::SettingsEditor;
use crate::backend::dashboard_metrics::{DashboardMetrics, Sample};
use crate::config::{AppLanguage, AppThemeMode, Settings};
use cpui::{App, Appearance, Locale, Options, Ui, Waker};
use rust_i18n::t;
use std::{
    io,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread,
    time::{Duration, Instant},
};

fn editor_tabs<T: Clone + PartialEq>(
    ui: &mut Ui<'_>,
    selected: &mut T,
    tabs: &[(T, impl std::fmt::Display)],
    compact: bool,
) {
    if compact {
        ui.select(selected, tabs)
            .w(172)
            .aria_label(t!("nav.feature_view"));
    } else {
        ui.tabs(selected, tabs);
    }
}

enum ReadRequest {
    Preview,
    Dashboard { gpu_usage: bool, gpu_memory: bool },
    Status,
}

enum Reading {
    Preview {
        metrics: Sample,
        processes: process_list::Snapshot,
    },
    Dashboard {
        metrics: Sample,
        processes: process_list::LiveSnapshot,
    },
    Status,
}

struct Reader {
    request: Sender<(ReadRequest, Waker)>,
    readings: Receiver<Reading>,
    in_flight: bool,
}

impl Reader {
    fn start() -> io::Result<Self> {
        let (request, requests) = mpsc::channel::<(ReadRequest, Waker)>();
        let (readings, response) = mpsc::channel();
        thread::Builder::new()
            .name("winderust-cpui-readings".into())
            .spawn(move || {
                let mut metrics = DashboardMetrics::default();
                let mut live_processes = process_list::LiveSampler::default();
                let mut next = Instant::now();
                for (request, waker) in requests {
                    thread::sleep(next.saturating_duration_since(Instant::now()));
                    next = Instant::now() + Duration::from_secs(1);
                    let reading = match request {
                        ReadRequest::Preview => Reading::Preview {
                            metrics: metrics.sample(),
                            processes: process_list::sample(),
                        },
                        ReadRequest::Dashboard {
                            gpu_usage,
                            gpu_memory,
                        } => Reading::Dashboard {
                            metrics: metrics.sample(),
                            processes: live_processes.sample(gpu_usage, gpu_memory),
                        },
                        ReadRequest::Status => Reading::Status,
                    };
                    if readings.send(reading).is_err() {
                        break;
                    }
                    waker.wake();
                }
            })?;
        Ok(Self {
            request,
            readings: response,
            in_flight: false,
        })
    }

    fn refresh(
        &mut self,
        request: ReadRequest,
        waker: Waker,
    ) -> Result<Option<Reading>, TryRecvError> {
        let reading = match self.readings.try_recv() {
            Ok(reading) => {
                self.in_flight = false;
                Some(reading)
            }
            Err(TryRecvError::Empty) => None,
            Err(error) => return Err(error),
        };
        // Only a UI frame can renew the request. When CPUI stops drawing a minimized
        // window, a final response may arrive, then the worker waits without sampling.
        if !self.in_flight {
            self.request
                .send((request, waker))
                .map_err(|_| TryRecvError::Disconnected)?;
            self.in_flight = true;
        }
        Ok(reading)
    }
}

struct Preview {
    dashboard: dashboard::Dashboard,
    process_list: process_list::ProcessList,
    reader: Option<Reader>,
    settings_unavailable: bool,
}

impl Preview {
    fn refresh(&mut self, ui: &Ui<'_>) {
        let Some(reader) = &mut self.reader else {
            return;
        };
        match reader.refresh(ReadRequest::Preview, ui.waker()) {
            Ok(Some(Reading::Preview { metrics, processes })) => {
                self.dashboard.record(metrics);
                self.process_list.record(processes);
            }
            Ok(Some(Reading::Dashboard { .. } | Reading::Status) | None) => {}
            Err(_) => self.reader = None,
        }
    }
}

impl App for Preview {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        ui.column().w_fill().h_fill().p(20).gap(12).children(|ui| {
            self.refresh(ui);
            if self.settings_unavailable {
                ui.alert(t!("cpui_preview.settings_unavailable")).warning();
            }
            if self.reader.is_none() {
                ui.alert(t!("cpui_preview.readings_unavailable")).danger();
            }
            self.dashboard.view(ui);
            ui.heading(t!("process_list.title"));
            self.process_list.view(ui);
        });
    }
}

pub(super) fn run() -> Result<(), cpui::Error> {
    let settings = SettingsEditor::saved_general();
    let settings_unavailable = settings.is_err();
    let settings = settings.unwrap_or_else(|_| Settings::default().general);
    rust_i18n::set_locale(settings.language.locale());
    let locale = match settings.language {
        AppLanguage::English => Locale::en(),
        AppLanguage::ZhTw => Locale::zh_tw(),
    };
    let appearance = match settings.theme_mode {
        AppThemeMode::System => Appearance::System,
        AppThemeMode::Light => Appearance::Light,
        AppThemeMode::Dark | AppThemeMode::Amoled => Appearance::Dark,
    };
    let title = format!("{} · {}", t!("app.name"), t!("cpui_preview.label"));

    let mut options = Options::new(title)
        .size(1040, 700)
        .min_size(520, 420)
        .locale(locale)
        .appearance(appearance);
    if let Some(logo) = icons::APP_LOGO.as_ref() {
        options = options.icon(logo.clone());
    }
    cpui::run(
        options,
        Preview {
            dashboard: dashboard::Dashboard::default(),
            process_list: process_list::ProcessList::default(),
            reader: Reader::start().ok(),
            settings_unavailable,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_frames_allow_only_one_outstanding_reading() {
        let (request, requests) = mpsc::channel();
        let (samples, readings) = mpsc::channel();
        let mut reader = Reader {
            request,
            readings,
            in_flight: false,
        };
        let waker = Waker::new(|| {});
        assert!(reader
            .refresh(ReadRequest::Status, waker.clone())
            .unwrap()
            .is_none());
        assert!(matches!(requests.try_recv(), Ok((ReadRequest::Status, _))));

        let dashboard = || ReadRequest::Dashboard {
            gpu_usage: false,
            gpu_memory: true,
        };
        assert!(reader
            .refresh(dashboard(), waker.clone())
            .unwrap()
            .is_none());
        assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
        assert!(samples.send(Reading::Status).is_ok());

        assert!(matches!(
            reader.refresh(dashboard(), waker),
            Ok(Some(Reading::Status))
        ));
        assert!(matches!(
            requests.try_recv(),
            Ok((
                ReadRequest::Dashboard {
                    gpu_usage: false,
                    gpu_memory: true
                },
                _
            ))
        ));
    }
}

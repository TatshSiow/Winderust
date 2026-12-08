//! CPUI workspace and read-only preview for Winderust.

mod action_log;
mod adaptive_processor_power;
mod advanced_controls;
mod advanced_power_plan;
mod cpu_pages;
mod dashboard;
mod feature_status;
mod icons;
mod inputs;
mod interrupt_timing;
mod job;
mod lifecycle;
mod notifications;
mod power_pages;
mod priority_pages;
mod process_list;
mod rule_picker;
mod search;
mod settings_pages;
mod table;
mod watchdog;
mod widgets;
mod workspace;

pub(super) use workspace::run_workspace;

use table::rule_table;

use crate::application::SettingsEditor;
use crate::backend::automation::RuntimeHandle;
use crate::backend::dashboard_metrics::{DashboardMetrics, Sample};
use crate::config::{AppLanguage, AppThemeMode, Settings};
use cpui::{App, Appearance, Locale, Options, Ui, Waker};
use rust_i18n::t;
use std::{
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
        Arc, Weak,
    },
    thread,
    time::{Duration, Instant},
};

const READ_INTERVAL: Duration = Duration::from_secs(1);
// A fallback also refreshes system observations that have no runtime generation.
const STATUS_REFRESH_FALLBACK: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
enum ReadRequest {
    Preview,
    Metrics,
    Dashboard { gpu_usage: bool, gpu_memory: bool },
    Status { generation: u64 },
}

enum Reading {
    Preview(process_list::Snapshot),
    Metrics(Sample),
    Dashboard(process_list::LiveSnapshot),
    Status,
}

struct Reader {
    request: Sender<(ReadRequest, Waker)>,
    readings: Receiver<Reading>,
    in_flight: Option<ReadRequest>,
    status_urgent: Arc<AtomicBool>,
}

impl Reader {
    fn start(runtime: Option<Weak<RuntimeHandle>>) -> io::Result<Self> {
        let (request, requests) = mpsc::channel::<(ReadRequest, Waker)>();
        let (readings, response) = mpsc::channel();
        let status_urgent = Arc::new(AtomicBool::new(false));
        let worker_status_urgent = Arc::downgrade(&status_urgent);
        thread::Builder::new()
            .name("winderust-cpui-readings".into())
            .spawn(move || {
                let mut metrics = DashboardMetrics::default();
                let mut live_processes = process_list::LiveSampler::default();
                let mut next_sample = Instant::now();
                let mut next_status = next_sample;
                for (request, waker) in requests {
                    // Status waits must not delay the first Dashboard reading when navigating back.
                    let status_request = matches!(request, ReadRequest::Status { .. });
                    let next = if status_request {
                        &mut next_status
                    } else {
                        &mut next_sample
                    };
                    thread::sleep(next.saturating_duration_since(Instant::now()));
                    if worker_status_urgent.strong_count() == 0 {
                        break;
                    }
                    let started = Instant::now();
                    *next = started + READ_INTERVAL;
                    let mut wake = true;
                    let reading = match request {
                        ReadRequest::Preview => Reading::Preview(process_list::sample()),
                        ReadRequest::Metrics => Reading::Metrics(metrics.sample()),
                        ReadRequest::Dashboard {
                            gpu_usage,
                            gpu_memory,
                        } => Reading::Dashboard(live_processes.sample(gpu_usage, gpu_memory)),
                        ReadRequest::Status { generation } => {
                            let fallback = started + (STATUS_REFRESH_FALLBACK - READ_INTERVAL);
                            wake = wait_for_status(fallback, || {
                                let Some(urgent) = worker_status_urgent.upgrade() else {
                                    return StatusPoll::Hidden;
                                };
                                if crate::backend::tray::is_hidden_to_tray() {
                                    StatusPoll::Hidden
                                } else if urgent.load(Ordering::Relaxed)
                                    || runtime.as_ref().and_then(Weak::upgrade).is_none_or(
                                        |runtime| runtime.status_generation() != generation,
                                    )
                                {
                                    StatusPoll::Ready
                                } else {
                                    StatusPoll::Unchanged
                                }
                            });
                            *next = Instant::now() + READ_INTERVAL;
                            Reading::Status
                        }
                    };
                    if readings.send(reading).is_err() {
                        break;
                    }
                    if wake && (!status_request || !crate::backend::tray::is_hidden_to_tray()) {
                        waker.wake();
                    }
                }
            })?;
        Ok(Self {
            request,
            readings: response,
            in_flight: None,
            status_urgent,
        })
    }

    fn refresh(
        &mut self,
        request: ReadRequest,
        waker: Waker,
    ) -> Result<Option<Reading>, TryRecvError> {
        let reading = match self.readings.try_recv() {
            Ok(reading) => {
                self.in_flight = None;
                Some(reading)
            }
            Err(TryRecvError::Empty) => None,
            Err(error) => return Err(error),
        };
        // Only a UI frame can renew the request. When CPUI stops drawing a minimized
        // window, a final response may arrive, then the worker waits without sampling.
        if self.in_flight.is_none() {
            if matches!(request, ReadRequest::Status { .. }) {
                self.status_urgent.store(false, Ordering::Relaxed);
            }
            self.request
                .send((request, waker))
                .map_err(|_| TryRecvError::Disconnected)?;
            self.in_flight = Some(request);
        }
        Ok(reading)
    }

    fn expedite_status(&self) {
        if matches!(self.in_flight, Some(ReadRequest::Status { .. })) {
            self.status_urgent.store(true, Ordering::Relaxed);
        }
    }
}

enum ReaderState {
    Parked,
    Active(Reader),
    Unavailable,
}

impl ReaderState {
    fn refresh(
        &mut self,
        ui: &mut Ui<'_>,
        request: ReadRequest,
        runtime: Option<Weak<RuntimeHandle>>,
    ) -> Option<Reading> {
        if matches!(self, Self::Parked) {
            match Reader::start(runtime) {
                Ok(reader) => *self = Self::Active(reader),
                Err(error) => {
                    crate::backend::diagnostics::error("ui.readings.start_failed", &error);
                    *self = Self::Unavailable;
                    notifications::error(ui, t!("cpui_preview.readings_unavailable"));
                }
            }
        }
        let Self::Active(reader) = self else {
            return None;
        };
        match reader.refresh(request, ui.waker()) {
            Ok(reading) => reading,
            Err(_) => {
                *self = Self::Unavailable;
                notifications::error(ui, t!("cpui_preview.readings_unavailable"));
                None
            }
        }
    }

    fn park(&mut self) {
        if matches!(self, Self::Active(_)) {
            *self = Self::Parked;
        }
    }
}

enum StatusPoll {
    Unchanged,
    Ready,
    Hidden,
}

fn wait_for_status(fallback: Instant, mut poll: impl FnMut() -> StatusPoll) -> bool {
    loop {
        match poll() {
            StatusPoll::Ready => return true,
            StatusPoll::Hidden => return false,
            StatusPoll::Unchanged => {}
        }
        let wait = fallback.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            return true;
        }
        thread::sleep(wait.min(READ_INTERVAL));
    }
}

struct Preview {
    dashboard: dashboard::Dashboard,
    process_list: process_list::ProcessList,
    process_reader: ReaderState,
    metrics_reader: ReaderState,
    settings_unavailable: bool,
}

impl Preview {
    fn refresh(&mut self, ui: &mut Ui<'_>) {
        if let Some(Reading::Metrics(sample)) =
            self.metrics_reader.refresh(ui, ReadRequest::Metrics, None)
        {
            self.dashboard.record(sample);
        }
        if let Some(Reading::Preview(processes)) =
            self.process_reader.refresh(ui, ReadRequest::Preview, None)
        {
            self.process_list.record(processes);
        }
    }
}

impl App for Preview {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if std::mem::take(&mut self.settings_unavailable) {
            notifications::warning(ui, t!("cpui_preview.settings_unavailable"));
        }
        self.refresh(ui);
        ui.column().w_fill().h_fill().p(20).gap(12).children(|ui| {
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
            process_reader: ReaderState::Parked,
            metrics_reader: ReaderState::Parked,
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
            in_flight: None,
            status_urgent: Arc::new(AtomicBool::new(false)),
        };
        let waker = Waker::new(|| {});
        assert!(reader
            .refresh(ReadRequest::Status { generation: 7 }, waker.clone())
            .unwrap()
            .is_none());
        assert!(matches!(
            requests.try_recv(),
            Ok((ReadRequest::Status { generation: 7 }, _))
        ));

        let dashboard = || ReadRequest::Dashboard {
            gpu_usage: false,
            gpu_memory: true,
        };
        assert!(reader
            .refresh(dashboard(), waker.clone())
            .unwrap()
            .is_none());
        reader.expedite_status();
        assert!(reader.status_urgent.load(Ordering::Relaxed));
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

    #[test]
    fn unchanged_status_waits_but_a_change_wakes_before_the_fallback() {
        let started = Instant::now();
        let fallback = started + STATUS_REFRESH_FALLBACK;
        let mut polls = 0;
        assert!(wait_for_status(fallback, || {
            polls += 1;
            if polls == 1 {
                StatusPoll::Unchanged
            } else {
                StatusPoll::Ready
            }
        }));
        assert_eq!(polls, 2);
        assert!(started.elapsed() >= READ_INTERVAL);
    }

    #[test]
    fn status_fallback_wakes_a_visible_workspace_and_skips_a_tray_window() {
        let fallback = Instant::now();
        assert!(wait_for_status(fallback, || StatusPoll::Unchanged));
        assert!(!wait_for_status(fallback, || StatusPoll::Hidden));
    }
}

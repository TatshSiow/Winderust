//! CPUI workspace and read-only preview for Winderust.

mod action_log;
mod adaptive_processor_power;
mod advanced_controls;
mod advanced_power_plan;
mod colors;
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
mod preview;
mod priority_pages;
mod process_list;
mod rule_picker;
mod search;
mod settings_pages;
mod table;
mod watchdog;
mod widgets;
mod workspace;

pub(super) use preview::run_preview;
pub(super) use workspace::run_workspace;

use table::rule_table;

use crate::application::process_list_values::PriorityRequest;
use crate::backend::dashboard_metrics::DashboardMetrics;
use crate::config::AppLanguage;
use crate::metric_values::Sample;
use crate::platform::windows::gpu_memory::GpuMemorySample;
use crate::runtime::automation::RuntimeHandle;
use cpui::{Locale, Ui, Waker};
use rust_i18n::t;
use std::{
    collections::BTreeMap,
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

fn locale(language: AppLanguage) -> Locale {
    let mut locale = match language {
        AppLanguage::English => Locale::en(),
        AppLanguage::ZhTw => Locale::zh_tw(),
    };
    locale.twelve_hour_clock = false;
    locale
}

#[cfg(test)]
fn test_both_languages(run: impl FnOnce(AppLanguage)) {
    // rust-i18n changes the process-wide locale. Isolate the Chinese render from other tests.
    const CHINESE: &str = "WINDERUST_TEST_UI_ZH";
    if std::env::var_os(CHINESE).is_some() {
        rust_i18n::set_locale(AppLanguage::ZhTw.locale());
        run(AppLanguage::ZhTw);
        return;
    }
    run(AppLanguage::English);
    let current = thread::current();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", current.name().expect("named test thread")])
        .env(CHINESE, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[derive(Clone)]
enum ReadRequest {
    Preview,
    Metrics,
    Dashboard {
        gpu_usage: bool,
        gpu_memory: bool,
        priorities: PriorityRequest,
    },
    Status {
        generation: u64,
    },
}

enum Reading {
    Preview(process_list::Snapshot),
    Metrics(Sample),
    Dashboard(process_list::LiveSnapshot),
    DashboardRows(crate::application::process_list_values::Snapshot),
    DashboardGpuMemory(BTreeMap<u32, GpuMemorySample>),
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
                            priorities,
                        } => match live_processes.sample_initial_rows(
                            gpu_usage,
                            gpu_memory,
                            &priorities,
                        ) {
                            Some(Ok(snapshot)) => {
                                if readings.send(Reading::DashboardRows(snapshot)).is_err() {
                                    break;
                                }
                                waker.wake();
                                if worker_status_urgent.strong_count() == 0 {
                                    break;
                                }
                                Reading::DashboardGpuMemory(
                                    live_processes
                                        .sample_initial_gpu_memory(gpu_usage, gpu_memory)
                                        .unwrap_or_else(|missing| {
                                            crate::application::diagnostics::error(
                                                "process_list.initial_gpu_memory_missing_rows",
                                                missing,
                                            );
                                            Default::default()
                                        }),
                                )
                            }
                            Some(Err(error)) => Reading::Dashboard(Err(error)),
                            None => Reading::Dashboard(
                                live_processes.sample(gpu_usage, gpu_memory, priorities),
                            ),
                        },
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
            // Both wake notifications can be represented by the same frame.
            Ok(Reading::DashboardRows(mut snapshot)) => match self.readings.try_recv() {
                Ok(Reading::DashboardGpuMemory(memory)) => {
                    snapshot.population.gpu_memory = memory;
                    Some(Reading::Dashboard(Ok(snapshot)))
                }
                Err(TryRecvError::Empty) => Some(Reading::DashboardRows(snapshot)),
                Err(error) => return Err(error),
                Ok(_) => {
                    crate::application::diagnostics::error(
                        "ui.readings.invalid_dashboard_response",
                        "Expected the initial GPU Memory response after Process List rows.",
                    );
                    return Err(TryRecvError::Disconnected);
                }
            },
            Ok(reading) => Some(reading),
            Err(TryRecvError::Empty) => None,
            Err(error) => return Err(error),
        };
        if !matches!(reading, None | Some(Reading::DashboardRows(_))) {
            self.in_flight = None;
        }
        // Only a UI frame can renew the request. When CPUI stops drawing a minimized
        // window, a final response may arrive, then the worker waits without sampling.
        if self.in_flight.is_none() {
            if matches!(request, ReadRequest::Status { .. }) {
                self.status_urgent.store(false, Ordering::Relaxed);
            }
            self.request
                .send((request.clone(), waker))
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
                    crate::application::diagnostics::error("ui.readings.start_failed", &error);
                    *self = Self::Unavailable;
                    notifications::error(ui, t!("status.readings_unavailable"));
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
                notifications::error(ui, t!("status.readings_unavailable"));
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

#[cfg(test)]
#[test]
#[ignore = "times the first live Process List rows and GPU Memory response"]
fn profile_dashboard_start() {
    let start = Instant::now();
    let mut metrics = Reader::start(None).unwrap();
    metrics
        .refresh(ReadRequest::Metrics, Waker::new(|| {}))
        .unwrap();
    let mut dashboard = Reader::start(None).unwrap();
    dashboard
        .refresh(
            ReadRequest::Dashboard {
                gpu_usage: true,
                gpu_memory: true,
                priorities: PriorityRequest::default(),
            },
            Waker::new(|| {}),
        )
        .unwrap();
    let timeout = Duration::from_secs(8);
    let reading = dashboard.readings.recv_timeout(timeout).unwrap();
    let rows_us = start.elapsed().as_micros();
    let Reading::DashboardRows(first) = reading else {
        panic!("expected first Process List rows");
    };
    let reading = dashboard.readings.recv_timeout(timeout).unwrap();
    let gpu_us = start.elapsed().as_micros();
    let Reading::DashboardGpuMemory(memory) = reading else {
        panic!("expected initial GPU Memory response");
    };
    assert!(first.population.samples.contains_key(&std::process::id()));
    assert!(first.cpu.is_empty() && first.population.gpu_usage.is_empty());
    assert!(first.population.gpu_memory.is_empty());
    assert!(memory
        .keys()
        .all(|pid| first.population.samples.contains_key(pid)));
    assert!(matches!(
        metrics.readings.recv_timeout(timeout).unwrap(),
        Reading::Metrics(_)
    ));
    println!(
        "\nrows_us={rows_us} gpu_us={gpu_us} both_us={} processes={} samples={} gpu_pids={}",
        start.elapsed().as_micros(),
        first.population.processes.len(),
        first.population.samples.len(),
        memory.len()
    );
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
            priorities: PriorityRequest::default(),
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
                    gpu_memory: true,
                    ..
                },
                _
            ))
        ));
    }

    #[test]
    fn initial_dashboard_rows_release_the_request_only_after_gpu_memory() {
        let dashboard = ReadRequest::Dashboard {
            gpu_usage: true,
            gpu_memory: true,
            priorities: PriorityRequest::default(),
        };
        for coalesced in [false, true] {
            let next_request = if coalesced {
                dashboard.clone()
            } else {
                ReadRequest::Status { generation: 8 }
            };
            let (request, requests) = mpsc::channel();
            let (samples, readings) = mpsc::channel();
            let mut reader = Reader {
                request,
                readings,
                in_flight: Some(dashboard.clone()),
                status_urgent: Arc::new(AtomicBool::new(false)),
            };
            let waker = Waker::new(|| {});
            let rows = process_list::grouped_fixture().unwrap();
            let pid = rows.population.processes[0].id;
            assert!(samples.send(Reading::DashboardRows(rows)).is_ok());
            let memory = if coalesced {
                BTreeMap::from([(
                    pid,
                    GpuMemorySample {
                        dedicated_bytes: Some(8192),
                        shared_bytes: None,
                    },
                )])
            } else {
                assert!(matches!(
                    reader.refresh(next_request.clone(), waker.clone()).unwrap(),
                    Some(Reading::DashboardRows(_))
                ));
                assert!(matches!(requests.try_recv(), Err(TryRecvError::Empty)));
                BTreeMap::new()
            };
            assert!(samples.send(Reading::DashboardGpuMemory(memory)).is_ok());
            match reader.refresh(next_request, waker).unwrap() {
                Some(Reading::Dashboard(Ok(snapshot))) if coalesced => {
                    assert_eq!(
                        snapshot.population.gpu_memory[&pid].dedicated_bytes,
                        Some(8192)
                    );
                }
                Some(Reading::DashboardGpuMemory(memory)) if !coalesced => {
                    assert!(memory.is_empty());
                }
                _ => panic!("expected completion of the initial Dashboard request"),
            }
            match requests.try_recv() {
                Ok((ReadRequest::Dashboard { .. }, _)) if coalesced => {}
                Ok((ReadRequest::Status { generation: 8 }, _)) if !coalesced => {}
                _ => panic!("expected the current page's next request"),
            }
        }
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

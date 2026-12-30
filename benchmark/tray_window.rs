//! CPUI tray lifecycle experiment. Run each variant in a fresh process on AC.
use std::{
    mem::size_of,
    ptr::{null, null_mut},
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use cpui::{
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    App, AppControl, Options, Ui, Window,
};
use windows_sys::Win32::{
    Foundation::HWND,
    System::{
        Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
        ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
        StationsAndDesktops::*,
        Threading::{
            GetCurrentProcess, GetGuiResources, GetProcessHandleCount, GR_GDIOBJECTS,
            GR_USEROBJECTS,
        },
    },
    UI::{
        Input::KeyboardAndMouse::{MapVirtualKeyW, MAPVK_VK_TO_VSC, VK_F1},
        WindowsAndMessaging::*,
    },
};

fn private_desktop() {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let name: Vec<_> = format!("TrayProbe-{}-{stamp}\0", std::process::id())
        .encode_utf16()
        .collect();
    // SAFETY: Unique terminated name, default security, no desktop switch. This process
    // retains its own desktop until its UI thread exits.
    let desktop = unsafe {
        CreateDesktopW(
            name.as_ptr(),
            null(),
            null(),
            0,
            DESKTOP_CREATEWINDOW | DESKTOP_CREATEMENU | DESKTOP_READOBJECTS | DESKTOP_WRITEOBJECTS,
            null(),
        )
    };
    assert!(!desktop.is_null(), "{}", std::io::Error::last_os_error());
    // SAFETY: No windows or hooks exist on this thread yet. Fail before starting CPUI.
    assert_ne!(unsafe { SetThreadDesktop(desktop) }, 0);
}

fn require_ac() {
    let mut power = SYSTEM_POWER_STATUS::default();
    // SAFETY: The output is writable.
    assert_ne!(unsafe { GetSystemPowerStatus(&mut power) }, 0);
    assert_eq!(power.ACLineStatus, 1, "AC required");
}

fn placement(hwnd: HWND) -> WINDOWPLACEMENT {
    let mut p = WINDOWPLACEMENT {
        length: size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: The current CPUI window belongs to this thread and the output is sized.
    assert_ne!(unsafe { GetWindowPlacement(hwnd, &mut p) }, 0);
    p
}

fn apply(hwnd: HWND, p: &WINDOWPLACEMENT) {
    // SAFETY: The only target is our own CPUI window. Keep workspace coordinates intact.
    assert_ne!(unsafe { SetWindowPlacement(hwnd, p) }, 0);
}

fn bounds(p: &WINDOWPLACEMENT) -> [i32; 4] {
    let r = p.rcNormalPosition;
    [r.left, r.top, r.right, r.bottom]
}

fn sample(cycle: usize, phase: &str, zoomed: bool, latency: u128) {
    let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
    let mut handles = 0;
    // SAFETY: These queries only read our process into correctly sized counters.
    let (gdi, user) = unsafe {
        let process = GetCurrentProcess();
        assert_ne!(GetProcessHandleCount(process, &mut handles), 0);
        assert_ne!(
            K32GetProcessMemoryInfo(
                process,
                std::ptr::from_mut(&mut mem).cast(),
                size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32
            ),
            0
        );
        (
            GetGuiResources(process, GR_GDIOBJECTS),
            GetGuiResources(process, GR_USEROBJECTS),
        )
    };
    println!(
        "{cycle},{phase},{zoomed},{latency},{},{},{handles},{gdi},{user}",
        mem.PrivateUsage, mem.WorkingSetSize
    );
}

fn options() -> Options {
    Options::new("Tray placement probe")
        .size(1120, 760)
        .min_size(560, 470)
        .decorations(false)
}

enum Phase {
    Prepare,
    Close,
    Parked,
    Opening(Instant),
    Layout(Instant),
    Painted(Instant),
    Input(Instant, u128),
    Restored,
}

struct Probe {
    input: bool,
    destroy: bool,
    cycles: usize,
    cycle: usize,
    phase: Phase,
    clock: Option<Receiver<()>>,
    hwnd: HWND,
    saved: WINDOWPLACEMENT,
    size: (f32, f32),
    visible_size: (f32, f32),
    initial: [i32; 4],
}

impl App for Probe {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        assert!(!matches!(self.phase, Phase::Parked));
        let RawWindowHandle::Win32(handle) = ui.window_handle().unwrap().as_raw() else {
            unreachable!()
        };
        let hwnd = handle.hwnd.get() as HWND;
        if let Phase::Opening(start) = self.phase {
            if self.destroy {
                let mut p = self.saved;
                // Seed the normal rectangle without showing the new, unpainted surface.
                p.showCmd = SW_HIDE as u32;
                apply(hwnd, &p);
            }
            self.phase = Phase::Layout(start);
        }
        self.hwnd = hwnd;
        self.size = ui.window_size();
        if self.input && ui.key_pressed(cpui::Key::F1) {
            let Phase::Input(start, frame_us) = self.phase else {
                panic!("unexpected or duplicate activation")
            };
            // Keep resource queries and CSV output off the frame-to-input path.
            let input_us = start.elapsed().as_micros();
            let zoomed = self.cycle % 2 == 1;
            println!("{},frame,{zoomed},{frame_us},,,,,", self.cycle);
            sample(self.cycle, "input", zoomed, input_us);
            self.phase = Phase::Restored;
        }
        ui.column().w_fill().h_fill().gap(8).p(12).children(|ui| {
            ui.text("Dashboard");
            for _ in 0..15 {
                ui.text("Process List    •    CPU    •    Memory    •    Power Plan");
            }
        });
        if let Phase::Layout(start) = self.phase {
            if self.size != self.visible_size {
                return;
            }
            self.phase = Phase::Painted(start);
            ui.waker().wake();
        }
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        let clock = self.clock.get_or_insert_with(|| {
            let (send, recv) = mpsc::sync_channel(1);
            let wake = app.waker();
            // Only the experiment supplies tray events. The app must stay alive without a view.
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_millis(150));
                if send.send(()).is_err() {
                    break;
                }
                wake.wake();
            });
            recv
        });
        let zoomed = self.cycle % 2 == 1;
        let hwnd = self.hwnd;
        if let Phase::Painted(start) = self.phase {
            let latency = start.elapsed().as_micros();
            // SAFETY: This HWND was obtained in the just-completed first frame.
            assert_ne!(unsafe { IsWindowVisible(hwnd) }, 0);
            let now = placement(hwnd);
            assert_eq!(now.showCmd, self.saved.showCmd);
            assert_eq!(bounds(&now), bounds(&self.saved));
            if self.input {
                self.phase = Phase::Input(start, latency);
                // SAFETY: Translate a fixed virtual key without changing keyboard state.
                let scan = unsafe { MapVirtualKeyW(VK_F1.into(), MAPVK_VK_TO_VSC) };
                assert_ne!(scan, 0);
                for (message, flags) in [(WM_KEYDOWN, 0), (WM_KEYUP, 3u32 << 30)] {
                    let data = (flags | (scan << 16) | 1) as isize;
                    // SAFETY: Post only to this probe's HWND on its private desktop.
                    let posted = unsafe { PostMessageW(hwnd, message, VK_F1.into(), data) };
                    assert_ne!(posted, 0);
                }
            } else {
                sample(self.cycle, "frame", zoomed, latency);
                self.phase = Phase::Restored;
            }
            return;
        }
        if clock.try_recv().is_err() {
            return;
        }
        require_ac();
        match self.phase {
            Phase::Prepare => {
                if hwnd.is_null() {
                    return;
                }
                let mut p = placement(hwnd);
                if self.cycle == 0 {
                    self.initial = bounds(&p);
                }
                let r = &mut p.rcNormalPosition;
                let x = 18 + (self.cycle % 5) as i32 * 8;
                let y = 16 + (self.cycle % 3) as i32 * 8;
                r.right = x + self.initial[2] - self.initial[0] - (self.cycle % 4) as i32 * 40;
                r.bottom = y + self.initial[3] - self.initial[1] - (self.cycle % 4) as i32 * 25;
                r.left = x;
                r.top = y;
                p.showCmd = SW_SHOWNORMAL as u32;
                apply(hwnd, &p);
                if zoomed {
                    // SAFETY: This is our own attached view on the test desktop.
                    unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
                }
                self.phase = Phase::Close;
            }
            Phase::Close => {
                self.saved = placement(hwnd);
                self.visible_size = self.size;
                assert_eq!(
                    self.saved.showCmd,
                    if zoomed {
                        SW_SHOWMAXIMIZED
                    } else {
                        SW_SHOWNORMAL
                    } as u32
                );
                sample(self.cycle, "before", zoomed, 0);
                self.phase = Phase::Parked;
                if self.destroy {
                    app.close_window(Window::MAIN);
                } else {
                    app.hide_window(Window::MAIN);
                }
            }
            Phase::Parked => {
                assert_eq!(app.windows().is_empty(), self.destroy);
                // SAFETY: Only test for the old window's existence before any replacement.
                assert_eq!(unsafe { IsWindow(hwnd) } == 0, self.destroy);
                if !self.destroy {
                    // SAFETY: The retained window is live on this thread.
                    assert_eq!(unsafe { IsWindowVisible(hwnd) }, 0);
                }
                sample(self.cycle, "parked", zoomed, 0);
                self.phase = Phase::Opening(Instant::now());
                if self.destroy {
                    let view = if self.saved.showCmd == SW_SHOWMAXIMIZED as u32 {
                        options().maximized(true)
                    } else {
                        options().size(self.visible_size.0, self.visible_size.1)
                    };
                    app.open_window(Window::MAIN, view);
                } else {
                    app.focus_window(Window::MAIN);
                }
            }
            Phase::Restored => {
                assert_eq!(self.size, self.visible_size);
                assert_eq!(bounds(&placement(hwnd)), bounds(&self.saved));
                // SAFETY: Check native maximize state on the replacement or retained view.
                assert_eq!(unsafe { IsZoomed(hwnd) } != 0, zoomed);
                sample(self.cycle, "restored", zoomed, 0);
                if zoomed {
                    // SAFETY: Exercise Restore Down on our own view.
                    unsafe { ShowWindow(hwnd, SW_RESTORE) };
                    let normal = placement(hwnd);
                    assert_eq!(normal.showCmd, SW_SHOWNORMAL as u32);
                    assert_eq!(bounds(&normal), bounds(&self.saved));
                }
                self.cycle += 1;
                if self.cycle == self.cycles {
                    app.quit();
                }
                self.phase = Phase::Prepare;
            }
            Phase::Input(..) => panic!("restored view did not handle F1"),
            Phase::Opening(_) | Phase::Layout(_) | Phase::Painted(_) => panic!(
                "restore exceeded one probe interval, wanted {:?}, got {:?}",
                self.visible_size, self.size
            ),
        }
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let destroy = match args.next().as_deref() {
        Some("recreate") => true,
        Some("hide") => false,
        _ => panic!("expected hide or recreate"),
    };
    let cycles: usize = args.next().unwrap().parse().unwrap();
    let input = match args.next().as_deref() {
        None => false,
        Some("input") => true,
        _ => panic!("expected optional input mode"),
    };
    assert!(args.next().is_none());
    assert!((2..=500).contains(&cycles));
    require_ac();
    private_desktop();
    println!("cycle,phase,maximized,restore_us,private_bytes,working_set,handles,gdi,user");
    cpui::run(
        options(),
        Probe {
            input,
            destroy,
            cycles,
            cycle: 0,
            phase: Phase::Prepare,
            clock: None,
            hwnd: null_mut(),
            saved: Default::default(),
            size: (0.0, 0.0),
            visible_size: (0.0, 0.0),
            initial: [0; 4],
        },
    )
    .unwrap();
}

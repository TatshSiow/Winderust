// Appended only to the disposable benchmark. Sample outside the measured pass.
mod telemetry {
    use std::{io::Write, mem::size_of, ptr};
    use windows_sys::Win32::{
        Foundation::HANDLE,
        System::{
            Kernel::PROCESSOR_NUMBER,
            Performance::HardwareCounterProfiling::{
                DisableThreadProfiling, EnableThreadProfiling, QueryThreadProfiling,
                ReadThreadProfilingData, PERFORMANCE_DATA,
            },
            Power::{
                CallNtPowerInformation, GetSystemPowerStatus, ProcessorInformation,
                PROCESSOR_POWER_INFORMATION, SYSTEM_POWER_STATUS,
            },
            ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX},
            SystemServices::{
                PERFORMANCE_DATA_VERSION, READ_THREAD_PROFILING_FLAG_DISPATCHING,
                THREAD_PROFILING_FLAG_DISPATCH,
            },
            Threading::{
                GetActiveProcessorCount, GetActiveProcessorGroupCount, GetCurrentProcess,
                GetCurrentProcessorNumberEx, GetCurrentThread, GetCurrentThreadId,
                GetProcessHandleCount,
            },
        },
    };

    // Dispatch counts are cumulative from the first capture on this test thread.
    struct Dispatch(HANDLE);

    impl Dispatch {
        fn start() -> Option<Self> {
            // SAFETY: The pseudo-handle is used only by the current thread.
            let thread = unsafe { GetCurrentThread() };
            let mut enabled = 0;
            // SAFETY: enabled is writable. Leave any existing profiler alone.
            if unsafe { QueryThreadProfiling(thread, &mut enabled) } != 0 || enabled != 0 {
                return None;
            }
            let mut handle = ptr::null_mut();
            // SAFETY: Current thread only, no hardware counters, writable handle storage.
            let status = unsafe {
                EnableThreadProfiling(thread, THREAD_PROFILING_FLAG_DISPATCH, 0, &mut handle)
            };
            (status == 0).then(|| Self(handle))
        }

        fn switches(&self) -> Option<u32> {
            let mut data = PERFORMANCE_DATA {
                Size: size_of::<PERFORMANCE_DATA>() as u16,
                Version: PERFORMANCE_DATA_VERSION as u8,
                ..Default::default()
            };
            // SAFETY: The calling thread owns this live profile and initialized output.
            let status = unsafe {
                ReadThreadProfilingData(self.0, READ_THREAD_PROFILING_FLAG_DISPATCHING, &mut data)
            };
            (status == 0).then_some(data.ContextSwitchCount)
        }
    }

    impl Drop for Dispatch {
        fn drop(&mut self) {
            // SAFETY: Thread-local ownership pairs disable with a successful enable on this thread.
            let status = unsafe { DisableThreadProfiling(self.0) };
            if status != 0 {
                eprintln!("DisableThreadProfiling failed with Windows error {status}");
            }
        }
    }

    fn frequency(cpu: PROCESSOR_NUMBER) -> Option<PROCESSOR_POWER_INFORMATION> {
        // SAFETY: This query takes no pointers. Power records lack processor group IDs.
        if cpu.Group != 0 || unsafe { GetActiveProcessorGroupCount() } != 1 {
            return None;
        }
        // SAFETY: Group zero exists on a single-group system.
        let count = unsafe { GetActiveProcessorCount(0) } as usize;
        let unknown = PROCESSOR_POWER_INFORMATION {
            Number: u32::MAX,
            ..Default::default()
        };
        let mut buffer = [unknown; 64];
        let records = buffer.get_mut(..count)?;
        if records.is_empty() {
            return None;
        }
        // SAFETY: No input. The byte length covers the writable record slice exactly.
        let status = unsafe {
            CallNtPowerInformation(
                ProcessorInformation,
                ptr::null(),
                0,
                records.as_mut_ptr().cast(),
                std::mem::size_of_val(records) as u32,
            )
        };
        if status != 0 {
            return None;
        }
        records
            .iter()
            .find(|r| r.Number == u32::from(cpu.Number))
            .copied()
    }

    pub(super) fn header() -> &'static str {
        ",thread_id,cpu_group,cpu_number,reported_mhz,limit_mhz,ac_online,thread_switches,private_bytes,working_set_bytes,page_faults,handles"
    }

    pub(super) fn capture(out: &mut impl Write) {
        thread_local! { static PROFILE: Option<Dispatch> = Dispatch::start(); }
        let mut cpu = PROCESSOR_NUMBER::default();
        // SAFETY: cpu is a writable processor number for the calling thread.
        unsafe { GetCurrentProcessorNumberEx(&mut cpu) };
        let switches = PROFILE.with(|p| p.as_ref().and_then(Dispatch::switches));
        let clock = frequency(cpu);
        let mut power = SYSTEM_POWER_STATUS::default();
        // SAFETY: A writable system status structure is supplied.
        let power_ok = unsafe { GetSystemPowerStatus(&mut power) } != 0;
        // SAFETY: Reads the calling thread's numeric ID.
        let thread_id = unsafe { GetCurrentThreadId() };
        // SAFETY: The process pseudo-handle remains valid throughout these queries.
        let process = unsafe { GetCurrentProcess() };
        let mut handles = 0;
        // SAFETY: The output is a writable DWORD.
        let handles_ok = unsafe { GetProcessHandleCount(process, &mut handles) } != 0;
        let mut memory = PROCESS_MEMORY_COUNTERS_EX {
            cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        // SAFETY: The extended counter buffer matches the supplied byte length.
        let memory_ok = unsafe {
            K32GetProcessMemoryInfo(process, ptr::from_mut(&mut memory).cast(), memory.cb)
        } != 0;

        for value in [
            Some(u64::from(thread_id)),
            Some(u64::from(cpu.Group)),
            Some(u64::from(cpu.Number)),
            clock.map(|p| u64::from(p.CurrentMhz)).filter(|&v| v > 0),
            clock.map(|p| u64::from(p.MhzLimit)).filter(|&v| v > 0),
            (power_ok && power.ACLineStatus <= 1).then_some(u64::from(power.ACLineStatus)),
            switches.map(u64::from),
            memory_ok.then_some(memory.PrivateUsage as u64),
            memory_ok.then_some(memory.WorkingSetSize as u64),
            memory_ok.then_some(u64::from(memory.PageFaultCount)),
            handles_ok.then_some(u64::from(handles)),
        ] {
            out.write_all(b",").unwrap();
            if let Some(value) = value {
                write!(out, "{value}").unwrap();
            }
        }
    }
}

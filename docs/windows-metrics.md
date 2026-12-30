# Process List and Dashboard APIs

[Windows API reference](windows-api-reference.md) · [Runtime contracts](runtime-contracts.md)

## Process List resource usage

Implementation entry points: `src/foreground/process_list.rs` for read-side
tree capture and `src/control/process_termination.rs` for the sole mutation
adapter. Sampling runs on
the existing Process List background refresh and treats inaccessible or exited
processes as unavailable rather than failing the complete refresh.
Process List display and runtime observations share the basic snapshot when
available. An empty or unavailable snapshot triggers a fresh Toolhelp read.
Runtime observations enrich the rows with creation time and policy metadata
through the existing process-handle queries. Confirmed tree actions always
enumerate with Toolhelp independently of these catalogs.

The [Priority Control columns](../src/application/process_list_values/priorities.rs) use the same Dashboard refresh.
They reuse the Efficiency Mode sample, one verified query handle per process for the five query-only priorities
and one [thread inventory](windows-priority.md#shared-thread-priority-inventory) per refresh. GPU Priority keeps its
separate guarded access check. Hidden priority columns request no extra reads.
The [observation plan](../src/runtime/observations/process_list.rs) checks session and creation time
before using a sample. A change to the saved selection, session permission or applicable GPU guard
expires outstanding priority readings, even if the setting changes back before the reply arrives.
The table clears those values and their sort order while retaining resource samples.

With GPU columns off, `list_processes_with_resources` samples CPU, memory,
and Efficiency Mode on the same limited-query handle as the catalog entry.
One `GetProcessTimes` call supplies creation time and CPU counters. When a
reader starts with GPU columns visible, it sends these rows first and primes
the requested GPU counters on the same worker. The first GPU Memory update
rechecks creation times for PIDs in both the early rows and the GPU readings.
Missing or replaced PIDs stay unavailable. Subsequent GPU refreshes verify
the captured process generation after collecting the GPU counters.
The image path query starts with a stack buffer and grows on
`ERROR_INSUFFICIENT_BUFFER` up to the Windows extended-path limit.

| API | Used for | Reference |
| --- | --- | --- |
| `GetProcessTimes` | Samples per-process kernel and user time in 100-nanosecond units. Consecutive samples report total-system CPU percentage, and their raw totals supply the optional CPU Time column without another query. Creation time prevents PID-reuse comparisons and binds path-enriched automatic process-control observations to the exact process instance. | [GetProcessTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes) |
| `K32EnumProcesses` | `src/foreground/process_list.rs` enumerates IDs for process appearance detection and Adaptive Processor Power's process I/O sampling. A full buffer triggers a larger read because Windows can report success for a partial list. Appearance uses IDs only. The I/O sampler retains limited-query handles for IDs in the current sample. Each handle keeps its PID and creation time bound to the same process. The sampler closes handles when a process drops out of the sample or demand sampling stops. | [EnumProcesses](https://learn.microsoft.com/en-us/windows/win32/api/psapi/nf-psapi-enumprocesses), [process ID lifetime](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ns-processthreadsapi-process_information) |
| `NtQuerySystemInformation(SystemBasicProcessInformation)` | `src/platform/windows/basic_snapshot.rs` reads the process ID, parent ID, and image name for Process List display, runtime observations and foreground ancestry without collecting system-wide timing data. The adapter uses information class 252 and validates record and name bounds. Windows builds before 26100.4770, failed queries and invalid records fall back to Toolhelp. Process identity checks still use creation times from `GetProcessTimes`. | [Microsoft layout and availability](https://learn.microsoft.com/en-us/windows/win32/api/winternl/nf-winternl-ntquerysysteminformation#systembasicprocessinformation), [class value](https://ntdoc.m417z.com/system_information_class) |
| `K32GetProcessMemoryInfo` | `src/foreground/process_list.rs` reads `WorkingSetSize` and `PrivateUsage` in one `PROCESS_MEMORY_COUNTERS_EX` query on the sampled process handle. Process List requests the query. Resource Thresholds skips it when no enabled rule monitors Memory. `PrivateUsage` reports the process's private commit charge. A failed query leaves both memory counters unavailable. | [GetProcessMemoryInfo](https://learn.microsoft.com/en-us/windows/win32/api/psapi/nf-psapi-getprocessmemoryinfo), [PROCESS_MEMORY_COUNTERS_EX](https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-process_memory_counters_ex) |
| `GetProcessInformation(ProcessPowerThrottling)` | Reads the execution-speed control and state masks used to report Efficiency mode where supported. The query is unavailable before Windows 11 22H2 even though `SetProcessInformation` can still apply the state. Query failure leaves status unavailable and blocks a reversible mutation because Winderust cannot capture the original state for clean-exit or crash recovery. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocessinformation |
| `TerminateProcess` | `src/platform/windows/process_termination.rs` is the sole raw adapter for Stop Process, Stop Process Tree, and Resource Thresholds. `ProcessTerminationController` retains the selected exact roots through confirmation, requires PID, creation time, name, and path to match, and opens every exact, critical/PPL-safe `PROCESS_TERMINATE` handle before requesting termination. Tree discovery rejects unknown timestamps and stale numeric parent links. Preflight failure sends no requests. An execution failure preserves later attempts and the typed partial result. A successful call records acceptance of an asynchronous termination request. | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-terminateprocess |
| `GetSystemWindowsDirectoryW` | Resolves the shared Windows directory and launches its absolute `explorer.exe` path for Open Process Location, avoiding executable-name search through application-controlled directories. | [Microsoft](https://learn.microsoft.com/en-us/windows/win32/api/sysinfoapi/nf-sysinfoapi-getsystemwindowsdirectoryw) / [Rust `Command`](https://doc.rust-lang.org/stable/std/process/struct.Command.html#method.new) |
| Process security and access rights | Defines the minimal `PROCESS_TERMINATE` right required by `TerminateProcess`; inaccessible processes remain unavailable rather than triggering privilege escalation. | https://learn.microsoft.com/en-us/windows/win32/procthread/process-security-and-access-rights |

Windows exposes no documented process-wide suspension query. The Process List
therefore reports suspension only for process IDs currently suspended and
tracked by Winderust; it does not infer suspension from undocumented NT thread
state.

### Dedicated GPU Memory and Shared GPU Memory

`src/platform/windows/gpu_memory.rs` reads `\GPU Process Memory(*)\Dedicated Usage`,
`\GPU Process Memory(*)\Shared Usage`, and `\GPU Adapter Memory(*)\Dedicated Usage`
in one local PDH query. The Process List requests the query only when a GPU
memory column is visible. The query uses
[PdhAddEnglishCounterW](https://learn.microsoft.com/en-us/windows/win32/api/pdh/nf-pdh-pdhaddenglishcounterw),
[PdhCollectQueryData](https://learn.microsoft.com/en-us/windows/win32/api/pdh/nf-pdh-pdhcollectquerydata),
and [PdhGetFormattedCounterArrayW](https://learn.microsoft.com/en-us/windows/win32/api/pdh/nf-pdh-pdhgetformattedcounterarrayw)
to read byte counts without opening GPU memory handles or enabling debug privilege.
A single aligned buffer holds each formatted array in turn. The sampler
aggregates each array before reusing the buffer for the next counter.
The reader retains the query after all three formatted arrays are available.
A partial reading reports available metrics and reopens the query at the next
sample. Hiding both GPU memory columns drops the query. A focused Windows
fixture confirmed the retained wildcard includes a process when it first uses
GPU memory after the query opens.

The provider's instance convention, observed with `typeperf -qx "GPU Process Memory"`,
is `pid_<pid>_luid_<high>_<low>_phys_<index>`. The sampler totals distinct
adapter and physical GPU entries per process. Missing or invalid process readings
stay unavailable. Windows can attribute the same allocation to more than one
process, so Process List omits a total for grouped apps.
[Microsoft's GPU memory breakdown](https://devblogs.microsoft.com/directx/gpus-in-the-task-manager/#details-tab)

The adapter counter names use `luid_<high>_<low>_phys_<index>`. A process
reading above its corresponding adapter's dedicated usage in the same collection
makes that PID's Dedicated GPU Memory unavailable for that refresh. The check
uses a single matching valid adapter sample and applies before summing across
GPUs. Shared GPU Memory is evaluated independently. Microsoft documents similar
inflation in per-process dedicated memory counters on affected Windows 10 systems,
including Task Manager's Details pane.
[Microsoft KB 4490156](https://learn.microsoft.com/en-us/troubleshoot/windows-client/performance/gpu-process-memory-counters-report-wrong-value)

## GPU Engine utilization

`src/platform/windows/gpu_usage.rs` owns the English PDH wildcard query for
`\GPU Engine(*)\Utilization Percentage` and query cleanup. PDH uses successive
collections to calculate a rate. GPU Usage and GPU Memory share the reader in
`src/platform/windows/pdh_counter_array.rs`. Each read starts with a zero-byte
sizing call, then clears and reuses aligned storage. The reader bounds item
counts and only borrows NUL-terminated names after the returned item array.
Per-process GPU Usage reads the decimal PID directly from each UTF-16 name.
[PdhAddEnglishCounterW](https://learn.microsoft.com/windows/win32/api/pdh/nf-pdh-pdhaddenglishcounterw),
[PdhCollectQueryData](https://learn.microsoft.com/windows/win32/api/pdh/nf-pdh-pdhcollectquerydata),
[PdhGetFormattedCounterArrayW](https://learn.microsoft.com/windows/win32/api/pdh/nf-pdh-pdhgetformattedcounterarrayw)

The observed provider instance convention is
`pid_<pid>_luid_<high>_<low>_phys_<index>_eng_<index>_engtype_<type>`.
For the system bottleneck observation the GPU reader sums contributions with the same physical-engine
suffix, clamps each engine to 100% and reports the busiest engine. The [runtime sampler](../src/runtime/bottleneck.rs)
owns query warmup, retry and reset. The [classifier](../src/bottleneck_classifier.rs) stabilizes the observed
CPU and GPU readings without opening a query.

Process List requests per-process GPU Usage only while the page and column
are visible. It associates readings only with processes whose creation times
are verified. Each process reports its busiest engine across all GPUs, matching
Task Manager's aggregation. Grouped parents have no usage total. The column
shows a dash while the rate is warming up or when no valid reading is available.
[Microsoft's per-process GPU utilization model](https://devblogs.microsoft.com/directx/gpus-in-the-task-manager/#processes-tab)

## Dashboard disk I/O

Each Dashboard reader owns its own [sample history](../src/runtime/observations/dashboard_samples.rs).
An interval longer than the [gap limit](../src/metric_values.rs) discards network history and
causes the Windows provider to reopen and prime its CPU and disk queries. An interval exactly
at the limit remains valid. PDH provides formatted rates and owns the interval inside the query.
Observe preserves either valid direction and reports a total only when both are available.

- `src/backend/dashboard_metrics.rs::DiskUsageMonitor` uses PDH English counters `\PhysicalDisk(_Total)\Disk Read Bytes/sec` and `\PhysicalDisk(_Total)\Disk Write Bytes/sec`. Dashboard reports total physical-disk throughput across all disks. Adaptive Processor Power samples process I/O separately through `IoUsageMonitor`. The Dashboard worker owns and closes the PDH query, primes rate counters, and rejects invalid samples.
- Official references: https://learn.microsoft.com/en-us/windows-server/storage/storage-spaces/performance-history-for-drives and https://learn.microsoft.com/en-us/windows/win32/perfctrs/displaying-performance-data . No undocumented contract.

## Dashboard memory usage

`src/backend/dashboard_metrics.rs::sample_memory_usage` uses [K32GetPerformanceInfo](https://learn.microsoft.com/en-us/windows/win32/api/psapi/nf-psapi-getperformanceinfo) once per visible Dashboard sample. Convert `PhysicalTotal` and `PhysicalAvailable` to physical bytes and `CommitTotal` and `CommitLimit` to system committed bytes and its current limit. All four fields count pages. Use checked multiplication by `PageSize` from [PERFORMANCE_INFORMATION](https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-performance_information). The current commit limit can change as paging files grow. No undocumented contract is used.

## Dashboard network rates

[Winread](../src/backend/dashboard_metrics.rs) copies `InOctets` and `OutOctets` by
`MIB_IF_ROW2.InterfaceLuid.Value` and releases the table. It excludes loopback, down and
disconnected interfaces. Windows can change the interface index when an adapter is disabled
and re-enabled. [Observe](../src/runtime/observations/dashboard_samples.rs) sums comparable
per-interface deltas. A new or reset interface establishes a baseline. Missing interfaces and
failed or empty samples discard stale baselines. See [MIB_IF_ROW2](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/ns-netioapi-mib_if_row2).

[GetIfTable2](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/nf-netioapi-getiftable2)
returns an owned [MIB_IF_TABLE2](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/ns-netioapi-mib_if_table2)
allocation. The adapter reads the reported number of rows through the native
flexible array and releases the allocation with
[FreeMibTable](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/nf-netioapi-freemibtable).

## Process icons

`src/backend/process_icon.rs` draws extracted icons into a private DIB section.
It calls [GdiFlush](https://learn.microsoft.com/en-us/windows/win32/api/wingdi/nf-wingdi-gdiflush)
and checks drawing and flush success before copying the pixels. This
synchronizes direct pixel access with GDI drawing as required by
[CreateDIBSection](https://learn.microsoft.com/en-us/windows/win32/api/wingdi/nf-wingdi-createdibsection).
The selected object is restored before releasing the bitmap and device context.
The [32-bit top-down BI_RGB format](https://learn.microsoft.com/en-us/previous-versions/dd183376(v=vs.85))
stores pixels in BGR byte order with an unused high byte. The backend converts
the copy to opaque RGBA for direct use in a CPUI bitmap.

## Process icon extraction

`src/ui/icons.rs` chooses the smallest 32, 48 or 64 pixel source that covers the
scaled display width, capped at 64 pixels. Process List, Details and rule tables
use 18 logical pixels. The rule picker and its match preview use 20.
`src/backend/process_icon.rs` passes the width in the low word of the
[SHDefExtractIconW](https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shdefextracticonw)
size argument, renders to a matching bitmap and releases the HICON with
DestroyIcon. No undocumented contract is used.

Each view caches one bitmap per requested path and up to 48 alternate sizes
across those paths (at most 768 KiB of extra RGBA pixels). On a scale change,
visible rows reuse a matching image or keep the last image while the existing
background job loads a replacement. Removing a path discards its alternates.
A late image at the wrong size cannot replace the current image. Failed lookups
stay cached, and a failed resize keeps the previous image without a repaint retry.
The picker and preview load icons for visible rows independently of process discovery.

## Executable properties

- `src/foreground/process_list.rs::open_process_properties` validates the executable path
  and invokes [SHObjectProperties](https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shobjectproperties)
  with SHOP_FILEPATH and the default page on a background STA thread. Successful
  CoInitializeEx calls are balanced with CoUninitialize; failure returns an error.
  No undocumented contract is used.

## Adaptive Processor Power process I/O

`src/backend/dashboard_metrics.rs::IoUsageMonitor` reads transfer counts with
[GetProcessIoCounters](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getprocessiocounters)
on a query-only handle. Each PID entry holds that handle and a
[process I/O baseline](../src/runtime/observations/dashboard_samples.rs).
When a power-source wait releases the handle, the next sample supplies
the process creation time from
[GetProcessTimes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getprocesstimes)
to Observe before reusing the counters. A missing process, failed read or changed
creation time requires a fresh baseline. Decreasing counters invalidate only
that process's interval. Observe uses the elapsed time between usable batches.

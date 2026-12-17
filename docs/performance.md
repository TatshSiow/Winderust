# Performance engineering

Runtime efficiency and dependency retirement have independent acceptance criteria.
A disabled feature should add no work beyond detecting a relevant change or finishing
an owned operation. See [runtime safety](runtime-contracts.md#restoration-and-process-safety)
and [component dependencies](architecture.md#component-dependencies).

## Design review

- Specify what wakes the feature, which deadlines it shares and when it becomes dormant.
  Prefer reliable events. Bound polling to missing coverage or required samples. Coalesce
  compatible deadlines, retry failed operations with backoff and preserve verification,
  cleanup and recovery deadlines. Reevaluate only affected rules when measurements justify
  keeping the extra state.
- Identify the observation owner, freshness window, generation and invalidation events.
  Reuse compatible immutable evidence within that window. Distinguish stale, unavailable and
  confirmed results. Avoid duplicate catalogs, thread inventories, path lookups and native
  opens. Defer discovery until needed. A display or policy cache cannot authorize a write.
- Preserve one controller per resource. Verify live identity and rights, avoid redundant
  setters after verified readback, and keep policy expiration separate from compensation
  and recovery ownership. Check external changes, overlapping owners and both withdrawal
  orders. Never remove a required journal transition to improve a benchmark.
- Track work per pass and retained state per process. Bound histories, failed targets and
  pending work. Prefer borrowed paths and compact values over repeated conversions, clones
  or rebuilt collections. Measure before adding buffers, indexes or incremental caches.
  Show why any new worker, queue, broadcast, lock, dynamic dispatch or service is necessary.
- Park hidden readers and rendering where possible. Invalidate only affected presentation
  data. Avoid repeated layout, sorting, filtering and formatting of unchanged rows. Verify
  normal input, keyboard navigation, accessibility and both locales.

## Measurements

For a performance-sensitive change, use the same workload on the verified base and candidate.
Record full Git revisions, harness and binary hashes, Rust version, optimized profile, features,
OS, hardware, power plan and source, settings, input, visibility and competing load. Run each
build on the same machine. Verify the expected result, native readback and cleanup first.

Separate cold startup from warm startup and steady state. Warm each workload. Alternate order
across repeated pairs (for example A/B then B/A). Retain raw samples and uninstrumented control
runs. Report sample counts, median, spread, P95 and P99 where supported. Report individual
rounds when the sample is small. Count allocations in a separate build. State unavailable
counters, instrumentation effects and any differences between the workloads. Keep local
captures in ignored paths and publish sanitized summaries and reproduction steps in the PR.

| Scope | Evidence |
| --- | --- |
| CPU and responsiveness | Process CPU time, thread or process cycles, elapsed latency per full and incremental pass, tail latency and throughput. Separate native reads, selection, control and rendering. |
| Memory and resources | Allocations per pass and second, cumulative requested bytes, peak live heap, private bytes, working set, open handles and trends across sustained runs and repeated activation. |
| Scheduling and native cost | Wakes by cause, deadlines, scans, context switches, process and thread enumerations, handle acquisitions, identity queries, setters, journal operations and retries. |
| UI | Callbacks, actual draws, layout passes, repaint requests and reader responses. Record focus continuity, logical width and visibility. |
| Lifecycle and power | Time to readiness, restoration latency, shutdown time and pending operations. Measure energy and idle residency directly when available. CPU time alone cannot establish battery savings. |

Use the [benchmark runners](../benchmark/README.md) for the applicable rows. Test missing
observations and failed native queries as well as successful paths. Compare CPU and P95
per active pass against a provisional 5% regression threshold only when repeatability supports
it. Investigate reproducible increases beyond that threshold. Document causes, uncertainty
and justified exceptions. A noisy or missing measurement stays unresolved.

## Workload matrix

| Scenario | Acceptance checks |
| --- | --- |
| Sustained tray idle, automation off and on, repeated show/hide | Zero draws when fully parked and zero unnecessary periodic wakes from inactive features. No unexplained private-memory growth or handle leak. |
| Visible idle Dashboard with Search open and closed | Compare compact, wide and nested navigation. No self-sustaining repaint or layout loop. Repeat the [foreground checks](https://github.com/TatshSiow/Winderust/issues/76) when changing CPUI. |
| Process List with minimal and all columns, sorting, filtering and search | Zero additional queries for unused priority columns. Preserve mixed, missing and stale row behavior. |
| Focus switches, process bursts, changing membership, 100 / 500 / 1,000 processes and increasing rule counts | Zero duplicate compatible enumeration within a shared cycle. Check full and reused decisions, including temporary Thread Priority paths. Keep simulated catalogs distinct from live processes. |
| CPU Limiter, Adaptive Engine, Instance Balancing and overlapping policies | Exercise incompatible jobs and shared suspension. Verify exact suspend counts, handoff, no redundant setters on verified state and original baselines. |
| Repeated enable/disable, failed observations, restoration retries and exit | Check bounded work and retained state, clean release and crash recovery. Repeat on AC and battery where available. |
| Cold launch, warm launch and clean shutdown | Record readiness separately from creation and ensure cleanup completes or reports pending ownership. |

## Certification

Before Milestone 9, run a dedicated profiling and optimization review. Compare the original
pre-restructuring release, the intermediate integration and the final release candidate
under equivalent conditions. Use these two fixed source references and record the final SHA.

| Checkpoint | Source |
| --- | --- |
| Original | `v0.14.0-alpha` at `070f534031b329ceec1c1e00f72d4f590b7866c3`. Its tree matches the approved architecture baseline `a07b63db`. |
| Intermediate | `e4c1f818f38ef2a000da74a4a5eb0722b015c568` after shared CPU Allocation reconciliation and before CPU Limiter. |

Mark incompatible features explicitly.
Prioritize frequent, costly work by measured user impact. Keep each optimization independently
reviewable and rerun its controls.

Report dependency retirement separately from CPU, memory, allocations, idle and wake behavior,
responsiveness, Windows calls, scalability, energy, startup, shutdown and recovery. For each,
record improvements, regressions, unchanged results and gaps. Isolated measurements do not
establish application-wide gains. Unverified acceptance cases remain open.

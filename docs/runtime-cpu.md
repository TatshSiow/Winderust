# CPU allocation and monitoring

[Runtime contracts](runtime-contracts.md) · [Windows API reference](windows-api-reference.md)

## CPU allocation and Adaptive Engine

### Allocation ownership and recovery

- `src/control/cpu_allocation.rs` alone owns exact identities, mutually exclusive assignments, baselines,
  arbitration, verification, compensation and restoration. Log the actual owner. Features define policy only,
  including on `Drop`. See [precedence](architecture.md#safety-invariants) and
  [pass-end handoffs](windows-cpu.md#handoffs-and-verification).
- After confirmed helper exit, restore verified baselines on the same handle. Failures remain pending. A third
  readback value permanently blocks further release writes even if the previous assignment returns. Observed
  baseline or confirmed exit settles ownership. New assignments require acknowledged intent.

### Adaptive Engine placement rules

- The master switch gates three independently enabled policies. Limit Background Processors applies the app
  threshold and a percentage of least-used All/P/E processors, fixed P/E/no-SMT selection or custom mask.
  Foreground launch grace can defer placement while restraint evaluates existing load.
- Only during CPU Pressure Restraint defaults off. When selected require same-pass verified priority restraint,
  releasing on loss or end. Disabling restraint makes scoped limiting dormant.
- Processor placement only automatically scopes the limiter without overwriting standalone preferences. Start holds
  only on verified exact scoped placement, never existing assignments or zones. Higher owners invalidate the claim
  until fresh evaluation.
- Reduce affinity (Hard) removes a configured count from the captured group-0 mask. Keep a stable subset with at
  least one processor. Respect external default Sets. Both hard methods can preserve narrowed external masks.
  Restore or relinquish prior assignments on blocked handoffs.
- Restore child process affinity defaults off. Require a verified Adaptive hard assignment, newer direct child,
  matching known session, single group 0 and live inherited mask. Defer to existing owners, explicit rules, default
  Sets or differing masks. Restore and journal the parent's original mask for the child alone. Independently chosen
  identical masks are indistinguishable from inheritance.
- Require consecutive valid samples per exact instance. Missing data, invalid deltas or ineligibility reset only
  that target's qualification and recovery.

### CPU selections and topology

- Share editable custom and read-only Core presets (All/P/E with or without SMT). Multi-group CPU Sets also offers
  each verified group. Copy full membership and signature independently into Focus, Visible Window and Background
  tiers, in that precedence order. Later preset changes never propagate.
- For Soft, Hard and CPU Limiter, resolve exact paths before enabled names then wildcards. Disabled exact paths
  block broader matches for that installation.
- Soft, Hard and CPU Limiter request foreground events when their active rules differ across tiers, even
  with Adaptive Engine enabled. Fixed policies keep their deadlines. Pending CPU Limiter releases still run on
  focus changes.
- Pause Soft/Hard on missing required observations. Unknown power with differing profiles restores explicit
  assignments. Compare even inactive Soft exclusions and path spelling. Reserve both profiles' targets against
  Adaptive and Instance Balancing. Equivalent policies continue.
- Report restoration failures while owned. After cleanup retain independent observation errors and preserve
  failures in Action Log.
- Rules, custom presets and Adaptive custom selections persist `{ group, number }` with optional exact layout
  signature. Fixed-width hexadecimal masks preserve processor 63. Reject malformed data without rewriting or
  migrating scalar masks or arrays. Preserve missing signatures, drift and unsupported members through save/import
  without implicit binding.
- Validate current topology before activation, including cached claims and handoffs. Require complete verified L3
  data/unified domains without inferred CCDs. No synthetic topology. Restore unresolved allocations independently
  of other Adaptive controls.
- Preserve unavailable bits. Block preset Save after topology changes until explicit replacement or full review
  with every member representable. Reject incomplete or ambiguous Soft mappings. Require full Hard masks within
  system affinity and single group 0 for new claims only. See
  [native validation](windows-cpu.md#cpu-allocation-apis).

#### Processor group support

Processor numbers are local to their group. G0:CPU 63 and G1:CPU 63 identify different processors.
The editor checks a layout snapshot. The [placement controller](windows-cpu.md#cpu-sets-soft-and-processor-affinity-hard)
rechecks the request against current Windows state before a handoff.

| Operation | Supported scope | When the scope cannot be verified |
| --- | --- | --- |
| Explicit CPU Sets (Soft) | Selections and presets can span groups. Resolve every selected processor to a current CPU Set ID. | Reject partial or ambiguous mappings. Windows may still restrict effective scheduling. |
| Processor Affinity (Hard) and CPU Limiter load-triggered affinity | Group 0 mask only. Verify the target belongs to group 0 alone and the mask fits the system. | Decline the new claim. Never reinterpret another group’s bits or substitute Soft. |
| Adaptive Engine fixed placement | Group 0 processors, including for Soft. Hard also requires the target group check. | An unresolved selection cannot authorize placement. |
| Adaptive Engine least-used placement and load-based zones | One group 0 with consecutive processor numbers from 0 and one reading per processor. | Skip the per-processor query on unsupported layouts. A partial or oversized array cannot select or retain a mask. |
| Reduce affinity and Dynamic Resource Zones | A single group 0 with at least two logical processors. | No reduction or partition on multi-group layouts. |
| [Instance Balancing](#instance-balancing-eligibility-and-pools) | Single group 0, whole eligible cores across the cohort. | No partial shares or fallback pool. |
| [Interrupt Timing](#interrupt-timing) per-CPU breakdown | Verified single group with contiguous processor numbers at both ends of capture. | Omit per-CPU attribution rather than guessing group identity. |

**CPU Control → Processor Groups** reads a layout on entry or Refresh. Expand **Check custom presets**
to compare the current settings draft with that layout. The preview cannot rebind a selection,
verify per-app access or change placement. Leaving the page discards the layout. Ideal Processor
remains disabled pending thread-level verification and restoration.

On multi-group layouts, **Check CPU Set mappings** reads the system inventory once per click for
the entire displayed layout. It lists missing and allocated processors by group and number.
Duplicate IDs or processor entries, an unexpected processor or a failed query make the result
unavailable. The last check can become stale. Refresh or leave the page to discard it.
The check does not prove per-app eligibility or change how presets are validated.

The same click previews **Adaptive Engine → Limit Background Processors** for the Plugged In and
On Battery drafts, including disabled profiles. The preview projects fixed Soft selections across
all groups. Each result lists exact group and processor numbers with missing and allocated counts
from that one inventory. A no-SMT choice uses the first logical processor of each verified core.
Empty and unrestricted choices, changed custom layouts, affinity methods and least-used selections
explain why no subset is shown. A failed recheck replaces both previews. Live Adaptive Engine
placement remains limited to group 0 and verifies the target independently.

The picker identifies processors by group and number. On multi-group systems, opening a valid
CPU Sets (Soft) preset preview reads the [system mappings](windows-cpu.md#cpu-sets-soft-and-processor-affinity-hard)
once. It lists missing and allocated members separately. An ambiguous mapping makes the result unavailable.
The preview cannot establish target access. The coordinator resolves IDs independently at handoff.

The CPU load reader supplies an indexed vector without group labels. Adaptive placement cannot
attribute those loads on sparse or multi-group layouts, even for a subset of cores.
Explicit CPU Sets use group-qualified identities independently. ID changes, handoff and
restoration still need verification on physical multi-group hardware.

### Instance Balancing eligibility and pools

- Instance Balancing has a guarded backend claim, below explicit CPU Sets (Soft) and Processor Affinity (Hard) and
  above Adaptive Engine. Its global configuration defaults off and is shared across power sources. It uses the same
  selector resolution and native observation scope as Instance Limits. Each verified executable path forms a
  separate cohort, even under the same name rule. Duplicate targets are rejected even in disabled rules. Claims
  require a rule generation and a topology-bound Soft CPU Set request, one group-0 topology, complete current CPU
  Set mappings, and whole physical cores with no allocated siblings. Every selected CPU must fit the original
  allowed hard mask and the current system mask; no partial share or All fallback is substituted.
- One-second visible/tray observations qualify two identical complete actionable cohorts at least one second apart.
  Previously retained live members missing from a new catalog make the rule incomplete; absence alone never proves
  exit. Fresh SID/session and liveness queries use the retained handles, while mutation still reopens the exact
  target through shared safety and cross-session checks. Loss of full Windows event coverage withdraws balancing
  claims and pauses observations until coverage returns. The CPU allocation coordinator keeps retrying unresolved
  restoration.
- Each rule partitions the common eligible whole-core pool, balancing core counts within each numeric efficiency
  class. Survivor order and prior shares use PID, creation time and a path key with normalized separators and
  ASCII case folding. Qualification also compares the original path, image name, Process Guard state and each
  member's allowed processors. A change restarts qualification even when the common pool and keys still match.
  Previous shares guide placement only. New accepted plans are at least five seconds apart.
  Fewer than two eligible members or insufficient whole cores yields the entire rule;
  no overlapping or empty share substitutes for insufficient capacity.
- Explicit CPU selections, known denied control, unmanaged defaults and drift suppression exclude members visibly
  in Action Log. Incomplete observations or unavailable eligibility withdraw that rule's claims. A fresh catalog,
  topology and eligibility pass must match before group application. Settings, session and watcher changes cancel
  subsequent work; an admitted native operation may finish. Status discards new observations superseded by saved
  settings or a change in the observation context. Native writes are not atomic across members. Any failed or
  shadowed share stops the plan and withdraws every balancing claim for the rule, retaining failed cleanup. A
  failed target operation records Failed in Action Log. Context and eligibility changes that prevent application
  remain Skipped. The live Status panel translates waiting reasons, assignments, and explicit CPU selection
  exclusions in the current UI language from the existing observation. The main table reads each exact saved rule's
  result from the same published snapshot. An edited selector waits for its own observation after Save. Relevant
  settings, session, watcher and placement-context changes clear row results before the next observation. Worker
  exit also clears these results. The live observation is shared across both editor power profiles. Scanned and
  skipped totals require complete coverage of enabled rules. Verified adjustments remain visible when another
  rule's observation is unavailable. Explicit CPU selection exclusions remain visible across rules during
  assignment.

### Balancing claims and changes in membership

- Observed cohort, pool or control-context changes withdraw current preferences before qualifying again. Topology
  changes remain paused until explicit rearm. Rule/feature/master edits preserve reset intents even when reversed
  between worker passes; power-source changes alone do not rearm drift suppression or discard hints. Different
  executable rules may prefer the same cores. Readback confirms accepted scheduling preferences, not core
  exclusivity, thread residency or faster execution.
- For managed properties, balancing uses the original baseline only while coordinator ownership is confirmed and
  the live value matches its expected value. Unowned properties use their current native values. Unowned nonempty
  CPU Sets, unavailable facts, uncertain recovery state, and external drift block placement. Rebalances do not
  shrink from a prior managed share. A final native read checks the expected affinity/default Sets before applying;
  the read/write sequence is optimistic, not atomic against another controller.
- A balancing claim's generation identifies an explicit rearm for an exact process. Observed drift suppresses that
  generation across release and retries; an older generation cannot rearm it. Other CPU features retain their own
  reapplication contracts. Guard failure withdraws balancing ownership through the existing
  reconciliation/restoration paths without losing pending cleanup.

### CPU Pressure Restraint

- Require foreground identity, aggregate pressure, two valid hot samples per exact instance and Busy time before
  restraint. Sampling cadence is separate. System, foreground, either or both signals use five-point release bands.
  Separate thresholds apply only to combined sources. Zero cannot sustain pressure.
- Focus and child protections default on. Disabling either admits only that group to restraint, including
  placement-only. Protect other visible groups, active audio and exclusions. Require Normal baseline by default.
  Disabling non-Normal protection permits lowering known non-Realtime classes to Below Normal or Idle. Restore
  captured values. External changes end ownership for the episode. Efficiency Mode and saved Process Priority
  prevail.
- Optional Low/Very Low I/O requires verified priority restraint. Dedicated policy reserves even no-op targets.
  Manual choices win. Keep producers' release and retry state separate. Verified restraint may hint execution speed
  without changing timer bits. Saved Efficiency Mode, manual or external control wins. Restore raw state. Thread,
  GPU, Memory and boost use dedicated settings.
- Store hold limits as fractional seconds at millisecond precision. Edit in milliseconds up to one hour. Zero
  disables each bound. Positive maximum must cover minimum. Requalify after expiration or
  [idle pause](adaptive-engine-implementation.md#power-and-process-policies).
- Status uses controller transitions without extra queries. Show verified placement/priority, pending restoration
  and unconfirmed ownership by instance. Retain pending and uncertain records through pause or disable.

### Policy pauses, exclusions, and status

- Missing focus PID or creation time releases process claims only. Preserve manual ownership, settings and
  processor power. Dashboard and Status distinguish policy pause from plan verification. Counts require
  observations.
- Exclude service hosts covers observable active hosts, known service accounts and zero or unknown sessions.
  Unavailable inventory pauses and restores. Name and wildcard exclusions match basenames case-insensitively across
  paths. Exact and auto-excluded paths retain scope. Always verify scheduling identity separately.
- [Presets](adaptive-engine-implementation.md#presets) stage selected-source tuning. Tray enable applies
  immediately.

## Dynamic Resource Zones

- CPU Pressure Restraint, Limit Background Processors, and Dynamic Resource Zones are independent Adaptive Engine
  producers. Zones-only work must keep AC/Battery automation alive without enabling priority/efficiency assists.
- The limiter owns its existing percentage, selector, custom mask, and soft/hard method.
  `dynamic_resource_zone_settings` owns the separate zone share, selector, and custom mask. Speed defaults zoning
  off; Performance retains zoning on.
- Zones require fresh eligible foreground and hot background competition outside startup grace. One combined
  Adaptive generation applies background first, requires verified effective placement, then applies foreground.
  Loss of competition withdraws foreground immediately on reconciliation; partial failure resolves to the
  independently eligible limiter or no allocation, retaining controller cleanup/backoff.
- When enabled Adaptive Engine tuning or its ordered By Running App exclusion selectors differ between A/C and
  battery, unknown power source pauses Adaptive Engine's process policies and releases only their CPU placement and
  priority claims. Restoration keeps the controllers' existing retry cadence.
- By Running App refreshes its selection after manual commands and CPU reconciliation. Adaptive process
  policies wait for that result before acquiring new claims. A healthy refresh preserves active restraints
  and core parking. The exclusion follows the winner's PID, creation time and verified image. Identifiable
  earlier candidates still awaiting verification remain ineligible without displacing the power-rule winner.
  If Adaptive reads the first full process list and finds the winner gone or replaced, it defers candidate
  sampling and inherited placement until By Running App has checked the new list.
- If the required selection is unknown, Adaptive pauses its process claims once and starts fresh pressure
  qualification after recovery. By Running App retries after 1, 2, 4 and 8 seconds, then every 15 seconds
  while the dependency remains active. Earlier regular checks and relevant events take precedence.
  System Bottleneck and Adaptive Processor Power keep their own observation and ownership rules.
- The existing CPU allocation coordinator remains the only owner of baselines and recovery. CPU Sets (Soft),
  Processor Affinity (Hard), Instance Balancing, and CPU Limiter all take precedence over zoning.
  Unsupported/multiple processor groups or invalid/empty partitions make zoning unavailable, never a silent All
  fallback.
- Disabled zoning may deserialize a missing zone block into inactive defaults without rewriting input. Enabled
  zoning with a missing block fails at deserialization for root, Battery, and presets. Do not infer zone values
  from the limiter or add a migration.

## Interrupt Timing

[Host](../src/main.rs) supplies the same start operation to Desktop and the benchmark.
[Application](../src/application/interrupt_timing.rs) owns the pending result and cancellation signal,
reports cleanup progress and exports completed reports. It reads the local date only when choosing a
filename. [Control](../src/platform/windows/interrupt_timing.rs) reserves the capture slot, supervises
the helper and owns native trace cleanup. Host receives failures when the result receiver is gone.
[Model](../src/metric_values/interrupt_timing.rs) holds the report, errors and shared timeout values.

- Run diagnostic in Settings → Diagnostics starts a five-second, in-memory trace even
  when Adaptive Engine is off. It changes no settings or scheduling rules. The result shows up to five rows by
  routine module and interrupt type, ranked by inclusive time. Event loss, buffer loss, and invalid timings are
  shown above the results with an incomplete capture warning. An affected capture without reportable rows shows
  that no usable samples were retained. Attribution and incomplete-interval counts remain visible separately. The
  module contains the routine address recorded by ETW, which can point to a driver framework. The report includes
  intervals fully contained in the five seconds after ETW startup. Intervals crossing either boundary count as
  incomplete. Capture timeline shows inclusive DPC, ISR, and Threaded DPC time across processors for each elapsed
  second. It splits intervals crossing a second boundary between those seconds. Per-CPU shows inclusive DPC and ISR
  times in milliseconds on verified single-group systems. Both sections start collapsed for each new result. When a
  report has module rows and the CPU breakdown cannot be verified, Per-CPU shows Unavailable.
- After two successful captures, expand Compare the last two captures to see the previous and latest
  five-second totals and their difference. Winderust sums all five timeline buckets across processors,
  including routines without a known module. It keeps only totals and quality flags from the previous
  capture. Lost events, lost buffers or invalid timings in either report hide the differences. Boundary
  exclusions and incomplete attribution appear separately. Cancellation and failure leave the pair intact.
  The comparison does not match logical CPU IDs across captures or identify the cause of a change.
- A completed report can be exported as JSON to a user-selected path. The export includes module basenames,
  aggregate durations, loss and attribution counts, and per-CPU totals when available. Its `timeline` array has
  five rows in elapsed-second order, starting at 0–1 seconds. It does not include raw trace events, addresses, or
  driver paths. When available, `capture_start` includes a UTC sample for approximate log correlation and the span
  in nanoseconds between the QPC sample that starts the first bucket and the QPC sample immediately after the UTC
  read. The wall clock can change during the capture. Use elapsed seconds for timing within the report. Cancelling
  or failing an export leaves the completed report available for another attempt. Once a destination is selected,
  the Exit prompt shows export progress and enables Exit after the write finishes. Closing the prompt lets the
  export continue. A failure during an open Exit prompt also appears in the prompt.
- Cancel and app exit close the capture helper's lifetime pipe. The helper records the capture ID in an
  administrator-only, volatile Windows registry value before starting ETW. The surviving app can clean up after a
  failed helper. If both processes terminate, Winderust tries cleanup at its next startup and before another
  capture. Cleanup skips a live helper and verifies the exact capture name and logger GUID before stopping a
  remaining trace. The app gives the helper 12 seconds overall and up to four seconds after Cancel or Exit. It
  stops only its own child and confirms exit before checking the lease. The UI can report a timeout while cleanup
  continues, and another capture stays blocked until the pending exit or cleanup check completes. When the user
  cancels before the page receives the report, any queued report is discarded and cleanup errors still reach the
  page. A failed or cancelled retry leaves the previous report available. A successful retry replaces it.
- The [exit worker](../src/ui/workspace/exit.rs) receives the capture only after it starts. If startup or
  handoff fails, the editor keeps the result. The worker reports cleanup failures before signalling completion.
  Windows can end the session before the exit dialog reads that signal. When the workspace closes with a
  transferred capture still unconfirmed, it reports `interrupt_timing.capture.finish_unconfirmed` before Host
  flushes diagnostics. The worker retains the result receiver and can still report a later cleanup failure.
- Host requires a successful write and file sync for critical shutdown warnings. The primary writer has
  100 ms to acknowledge the specific record. If the queue is full, the writer is unavailable or the
  acknowledgement fails, a separate task tries `winderust-diagnostics.shutdown.log` beside the executable
  using what remains of a 200 ms budget per warning. The recovery helper uses the same rule with
  `winderust-recovery.shutdown.log`. A late write may leave copies in both files.
  An unconfirmed delivery at process exit gives a failure exit status even if another warning succeeded.
  Neither log confirms native cleanup. Ordinary diagnostics stay nonblocking and the final queue flush
  remains a separate, bounded best effort.

# Power Plan Control and Sleep Prevention

[Runtime contracts](runtime-contracts.md) · [Windows API reference](windows-api-reference.md)

## Power plans

### Plan ownership and status

- By Activity owns Idle/Active in the `power_plans` field of `ByActivitySettings`. Other rules own
  `power_plan_guid`. No global fallback or migration.
- With A/C pause or differing profiles, wait for known power. Poll at the configured interval, observe active GUID
  and external changes, retain restoration. Disable, removal of all rules or Exit can still restore.
- Visible pages refresh on focus or unknown active GUID. Refocus or plan change mid-query discards stale results
  and queues reread. Preserve tuning drafts and disable Apply for missing targets. Process Rule Details loads on
  demand with manual refresh.
- Status shows one qualified alternative per lower mode from the same pass without additional queries. Skip
  alternatives when paused or Adaptive owns the plan. Identify CPU Else, release thresholds and holds.

### Restore previous plan

- Power Plan Control owns `general.restore_previous_power_plan`, off by default across both profiles. All eligible
  selections including Else and Active take precedence.
- Capture the actual GUID before the first verified automatic switch. This episode spans ordinary handoffs,
  separate from original shutdown/recovery ownership. Restore via
  [verified transaction](windows-power.md#plan-changes-and-recovery) only after all rules yield.
- Disabling cancels the episode without switching, even if reenabled before processing. Pending journal
  acknowledgments still block mutation and cannot revive canceled baselines. External changes invalidate them.
- Missing focus, plausible process matches, CPU or activity data defer affected fallthrough. Show waiting. Known
  higher rules can preempt. Deferred CPU matches cannot acquire holds even on active targets.
- Pending restoration keeps worker and retries alive independently of enablement. Never log failed or no-op returns
  as switches. Publish last verified plan and cleanup errors before exit.
- Show read failures on landing and rule Status pages. Preserve pending restoration status or show effective
  disabled/A/C pause beside the last verified plan. Clear errors on fresh success even for unchanged GUIDs.

### By Focus and By Running App

Both use verified absolute paths and choose the first enabled matching rule with a plan. Check focused-process
protection or running-app session and protection. Read-only
[draft previews](design-settings.md#switching-rules-and-previews) use the same eligibility and ordering, including
By Focus while disabled.

When another feature reports a focus change, Power Plan Control keeps its existing deadline unless
By Focus has a usable rule or the controller still owns a focus plan.

On active-plan read failure, clear By Focus if the observed path contradicts it. Unknown paths preserve
profile-supported selections. Clear By Running App on confirmed absence or a verified earlier match. Unknown
observations or later matches may leave the prior rule unresolved.

### By Activity and By Time

Use one sample for selection and deadline. Count verification time toward the wait. On read failure retain only
profile-supported activity without contradicting input, or a time rule still selected at the sampled time.

Parse local minute clocks as `HH:MM`. Reject invalid load/import and keep incomplete edits local. Retain both
repeated boundaries. Recheck within 60 seconds for offset changes.

### By CPU Load

- Require finite percentages from 0 to 100 and ordered inclusive Between bounds. Duration accepts zero through
  `i64::MAX` seconds. Reject invalid load/import/save and retain invalid drafts.
- Start sustained timing at first match. Advance only on sampled CPU, never reused data. Missing/invalid samples,
  settings or profile changes and Adaptive deferral reset qualification and holds.
- Observe active plan before evaluating retention. After primary confirmation, inclusive release bounds extend up
  to five points beyond entry while preserving possible exits at 0 or 100. Custom bounds override defaults.
- Minimum hold defaults to zero. Start once on confirmation, even if already active. Earlier qualified rules and
  higher modes preempt. Failed, uncertain and Else applications acquire no primary hold.
- Clear holds on pause or external switch. A later verification mismatch blocks switching back on retained
  conditions. Reevaluate next pass. Yield to other rules or Else before restoration. Else participates in the
  shared episode.

### Power changes and A/C pause

Ordinary power notifications preserve qualification and holds, including self-switches. Actual source changes and
suspend/resume clear both, even across identical profiles. Discard cached CPU and prime a fresh interval, including
for zero-duration rules.

A/C pause skips ordinary CPU and focus sampling. With full events and no pending work, wake on active-plan
deadline, earlier rule deadline or event. Preserve retry cadence, independent consumers and per-source Adaptive
Processor Power enablement.

### Adaptive Processor Power

- Default off. Edit each source independently. Previously saved tuning remains readable. Only current Power Plan
  Control enablement governs processor power.
- Unknown power permits equivalent policies. For different policies retain ownership, observe active plan and defer
  profile actions. Require fresh observations before lowering demand. Disable automation or both profiles to
  release.
- With known source and verified exact CPU priority restraint, raise temporary minimum unparked floors per source
  for classes 0 and 1. Class 1 requires matching topology. Zero uses normal policy. Restore cached values on last
  release or unknown source, even during demand waits. Preserve tier hysteresis on floor-only changes.

### Manual selection and managed plan recovery

- Manual commands apply immediately using saved policy. Revalidate installed targets and verify the active GUID.
  Preserve drafts. Block manual switching during Adaptive ownership, including uncertain source waits. Reserve the
  temporary plan for Adaptive.
- Success ends the episode and rebases later automation. Rules may switch again. Report unconfirmed recovery even
  after verified switching and reconcile before further writes. Exit waits for pending commands.
- `PowerPlanController` owns clones immediately upon duplication. Keep failed setup GUIDs for bounded cleanup
  retries without replacement. A never-activated clone preserves ordinary restoration while its source remains
  active.
- Recover only matching `Winderust Adaptive` name **and** description. Startup rechecks active GUID after matching
  metadata. Preserve external choices. Restore and verify before deleting an active clone. Preserve and report
  active clones with unavailable sources.
- Crash cleanup handles inactive clones even with an empty journal or unrelated replay failure. Defer on unresolved
  Power Plan entries. See [native ownership](windows-power.md#implementation-paths).

### Advanced Power Plan Tuning

Persistent tuning bypasses automatic recovery. Optional energy preference and long/short thread policies remain
outside Adaptive Processor Power. Both preset families store concrete boost modes.

1. Exclude managed plans at selection, confirmation and write preflight. Review target GUID, live values and
   normalized draft. Match original readback before review, including optional availability and raw unknown indices
   per source.
2. Recheck review before Save or Save and Exit persists portable settings and again before writing Windows values.
   If the second check fails, distinguish saved settings from pending tuning errors.
3. Apply and Restore change only writable differences. Skip missing, unreadable and unknown options. Stale review
   requires fresh read, rebase and renewed confirmation. Missing targets or failed reads retain original GUID and
   edits.
4. Report write-stage errors plus readback mismatches by source, setting, requested and actual value. Keep writable
   differences or the whole reviewed draft if readback fails. After successful writes, later exact readback
   verifies and updates restoration without rewriting. Discard clears edits. Retry requires new review.
5. Keep one session restore point per GUID after verified changes only when all editable values are reproducible
   and unavailable options preserved. Require clean editor, unmanaged target, unchanged verified values and
   explicit confirmation. Consume only after exact prior readback including unavailable fields and raw indices.
   Clear on exit.

### Winderust self-power

`src/backend/self_power.rs` requests EcoQoS when hidden. Keep captured priority if automation and either
profile's Adaptive Engine process policies are enabled, otherwise request Idle. Showing restores execution speed
and priority. Preserve baseline across external timer changes. Adopt external speed or priority changes per
property.

Publish visibility/settings asynchronously. One independent worker captures, verifies, compensates and restores
through `src/platform/windows/self_power.rs`. Retry every five seconds even with automation off. Sleep when
settled. Report unconfirmed restoration after two seconds on shutdown. No crash journal.

## Sleep Prevention

- Watchdog rules default off and apply across sources regardless of focus. Combine eligible exact instances in one
  Windows request object. Display always includes system sleep prevention. Release only departing or disabled
  claims, all on Exit. Teardown closes the object without journaling.
- Temporary timers work independently of rules and survive power changes. Keep awake requests system only, keep
  display on requests both. Each expires independently after 1 to 1440 monotonic minutes or Stop. Cancel both on
  suspend/resume, session change, watcher loss or Exit. Shutdown rejects uncommitted starts and processes stops.
- Watch temporary requests only while active. If final display clear fails, close the shared handle.
- Report accepted requests separately from observations. Acceptance cannot guarantee inhibition. Never renew to
  defeat policy or Modern Standby expiry. Missing data cannot start requests or renew counts. Honor explicit
  removals, user sleep, lid, battery and Windows policy.
- Suspend/resume or missing/stopped watcher releases claims and suppresses observed instances until exit or
  explicit rule/feature disable and reenable. Even between-pass restarts count. Block acquisition without coverage.
  Suppression beats same-pass saves and survives power changes.
- Continuous coverage preserves up to four intermediate rearm changes per pass. Ignore unrelated and display-only
  edits. On overflow retain whole-feature disable/reenable before latest settings. Discard queued changes on
  session or watcher transitions or gaps in suspend/session coverage.
- Reconcile every second even hidden. Suspend/resume and session events wake independently. Use the current
  pass catalog only with active rules and watcher coverage. Enrich paths for enabled candidates and possible
  accepted or suppressed matches, including unknown creation times. Skip the session lookup on an empty catalog.
- Match App Suspension freezes by PID and creation time. Withdraw the frozen instance's claims even if
  another process lacks evidence. Wait for a complete post-thaw observation before rearming that instance.
  Eligible siblings and temporary timers retain their own claims. Stale generations and CPU Limiter-only
  freezes have no effect.

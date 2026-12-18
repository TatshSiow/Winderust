# Suspension and timing rules

[Runtime contracts](runtime-contracts.md) · [Windows API reference](windows-api-reference.md)

## App Suspension and CPU Limiter

### Eligibility and manual commands

- App Suspension delay and temporary-thaw interval settings accept 1–86,400 seconds; thaw, network-wake, and
  audio-wake durations accept 1–3,600 seconds. Load, import, Save, and export validate the shared policy using the
  same limits as the UI.

- App Suspension rejects Session 0, LocalSystem, LocalService, and NetworkService processes plus curated Windows
  shell/shared-host processes. Process List and the App Suspension picker keep unavailable targets visible,
  labeled, and disabled; grouped Process List actions cover every captured process in the group. Process List
  matches suspension status by PID and creation time. Other process controls are unaffected.
- Process List groups executable paths by normalized text or, for paths with unpaired UTF-16 units, by their
  original native spelling. Live actions require an exact observed identity, and Stop requires one for every
  selected root. Rule editors in Process Rule Details require an executable path representable in settings.
  Properties and Open process location use the original native path. Creation time is optional for these views and
  file commands.
- Automatic rules and Suspend on the App Suspension page require an absolute foreground image for the catalog
  process generation. An unavailable image pauses new freezes and restarts the suspension delay when observations
  return.

### Target verification and wake signals

- When a rule candidate is missing its catalog image, App Suspension verifies its process generation before
  accepting an absolute image from the fallback lookup. An unverified candidate keeps the rule's observation
  unresolved and cannot qualify for a new freeze or wake observation.
- If an enabled audio or network wake detector reports a failure, App Suspension waits for a successful observation
  before automatically suspending apps that use that detector. Affected rules show **Wake detection unavailable**
  when ready to suspend. Manual Suspend and existing resume signals remain available.
- Network wake requires usable payload counters for the same application path and TCP connection in both
  samples. A failed table read keeps the last usable snapshot and pauses new automatic freezes for affected
  rules. An intentionally skipped network read clears the baseline. An unavailable individual counter cannot
  establish activity or bridge a gap. The next usable counter starts a new baseline for that connection.
  [App Suspension replay](../benchmark/README.md#app-suspension-replay) covers observation demand and grace.
- App Suspension shares one policy across power sources. Power-source changes preserve suspension grace, rule-owned
  freezes, and active thaw holds.
- App Suspension uses the Priority Control order of Focus, Visible Window, and Background. A verified executable
  path groups instances of the same app. Visible Window defaults to keeping the app running, and Background
  defaults to suspending after the shared delay. Window enumeration is needed only when an enabled rule uses
  different actions for those two states. If visibility cannot be observed, new freezes pause and grace timers
  reset. The pass can still resume an app when its policy allows it without window visibility.
- In a non-focused state where suspension is off, App Suspension releases rule-owned freezes and resets the delay
  for matched apps. Suspend on the App Suspension page follows the same window policy and skips the delay for an
  eligible app. Process List commands retain their own explicit target policy.

### Focus, release, and reporting

- An exact path rule wins even when disabled, which lets one installation opt out of a broader rule. Otherwise, the
  most specific enabled name rule wins, with ties in configured order. The selected rule supplies its wake settings
  and, when customized, its Visible Window and Background actions. Rules using Setup defaults follow changes there.
- Focus withdraws App Suspension's freeze request. App-switch and taskbar restore can prompt a release before
  the app gains focus. Manual, scheduled and activity-based resume requests retain their own hold deadlines.
  A hold prevents App Suspension from freezing the app again while CPU Limiter can still keep the job frozen.
  The Action Log records Restored only after a successful physical thaw. Releasing a freeze request while CPU
  Limiter keeps the job frozen produces an informational skip. An unchanged job or a cleanup-only retry produces
  no restoration event.
- App Suspension releases a rule-owned freeze when its verified executable path no longer matches an enabled rule,
  even if focus, session, or process observations are unavailable. Process List freezes have separate ownership.
  User-initiated recovery preserves the saved enablement mode and reports thaw failures in the returned status.
  Process List freezes release when accounting confirms that their exact Job Object has no active processes. An
  absent root or unavailable accounting cannot establish that inherited processes have exited.
- App Suspension shows Not running only for an enabled saved rule covered by a successful scan with no unresolved
  candidate for that rule. Suspend requires a matching enabled rule in saved settings. Temporarily resume remains
  available for a matching known freeze.
- Automatic rules, Suspend on the App Suspension page, and Process List Suspend/Resume share the controller in
  `src/control/suspension.rs`. Feature code owns grace, wake, and reporting policy. Automatic rules require
  executable paths representable in settings. Foreground release and saved-rule Resume compare native paths held by
  the controller. Process List freezes keep their exact process status. Only paths representable in settings
  contribute to saved-rule indicators and grace intervals. The controller retains failed thaw/finalization state
  for bounded retry and explicit shutdown. The crash helper opens the exact named job before freeze and thaws that
  retained job even if the recorded root exits while inherited children remain. Raw Job Object creation,
  assignment, and membership live in `src/platform/windows/job.rs`; freeze/thaw and the shared undocumented layout
  live in `src/platform/windows/suspension.rs`.

### CPU Limiter methods

- Measure selection separately from the [disposable-worker comparison](development.md#cpu-limiter-mechanism-comparison).
  Verify overlapping owners, pending thaw and thread-count recovery before comparing
  wake counts or latency. A duty-cycle deadline stays active until the owner releases it.

- Efficiency Mode and CPU Limiter's CPU time rules use Focus, Visible Window, and Background columns with Focus >
  Visible Window > Background precedence. The selected power profile defines the 1% to 100% default targets. Each
  CPU time rule tier selects Profile Limit for Winderust's matching target, Custom for its own 1% to 100% target,
  or No Time Cap to turn off the cap for that tier. A 100% target also leaves the tier uncapped.
- CPU Limiter's CPU time method uses a 100 ms freeze/thaw duty cycle. It shares `SuspensionController` with App
  Suspension; independent owner phases combine into one effective frozen state, and one feature cannot thaw the
  other's claim. One native high-resolution waitable-timer worker owns all limiter schedules. Job Object control
  remains the primary backend; only `NotSupported` job assignment selects CPU Limiter's exact-thread fallback. That
  fallback owns one suspend-count increment per exact thread and never applies to App Suspension. Active limiter
  target and process-appearance refresh remain at one second even while hidden or under Adaptive Engine saver
  cadence. When CPU Limiter is disabled or the saved rules have no finite limits, automation keeps a refresh
  scheduled until the timing worker releases its remaining targets and the cleanup status and Action Log can be
  published. On Exit, the shared suspension controller's final Job cleanup determines the Job result. CPU Limiter
  reports its own thread fallback and timing worker failures separately. The applied rule's editor shows the
  worker's confirmed duty-cycle target and backend, including a parent app group's target for inherited members.
  The percentage is the configured awake share of each 100 ms cycle. Inherited Job coverage retains a child while
  the matching Job is owned and the child may still be live. A complete process census drops absent or replaced
  child generations. CPU Limiter reads the foreground only when an eligible rule's Focus cap differs from another
  tier. Required observations that are unavailable pause CPU Limiter and its eligible rule status. When A/C and
  battery limits differ, CPU Limiter pauses and releases its limits until Windows reports the power source. App
  Suspension retains its own freeze claims. Rule rows show live observations. Action Log records failed cleanup
  attempts.
- Load-triggered affinity is a separate method for an app target. Consecutive CPU samples are normalized to host
  logical processor capacity and tracked per process generation. A qualified rule requests a group-0 selection
  through the CPU allocation coordinator. It can only narrow the verified affinity mask. A verified limit stays
  active for at least 10 seconds under continuous observations. Once CPU use remains for three seconds below 70% of
  the lesser of the configured trigger and the verified restricted capacity, the limiter releases it and waits 20
  seconds before qualifying again. Missing or invalid observations, disable, and rule removal withdraw the claim.
  A missing CPU sample breaks continuity but preserves the remaining cooldown for the same process generation
  and unchanged rule. Qualification must start again once the cooldown expires. The coordinator owns recovery,
  restoration, and handoff.

## Timer Resolution

- Timer Resolution does not use process failure suppression.
- [Policy](../src/features/advanced_controls/timer_resolution.rs) compares each active profile’s enabled,
  configured selectors and requested periods in rule order. It selects the foreground rule and decides
  whether to release and refresh bounds. [Runtime](../src/runtime/automation/timer_resolution.rs) supplies
  active profiles, queries the controller, tracks the active rule for reporting and retries failures on the
  existing schedule.
  [Control](../src/control/timer_resolution.rs) pairs every successful begin with an exact end period through
  the [WinMM adapter](../src/platform/windows/timer_resolution.rs) on replacement, disable or shutdown.
  This process-lifetime state has no crash journal.
- A usable Timer Resolution rule in either power profile requests foreground events. Switching apps
  rechecks the active rule immediately, including when Adaptive Engine is enabled. With full event
  coverage, a confirmed match or nonmatch waits for a focus, settings, power, session or watcher
  change. If an unresolved identity comparison could change the selected rule, release the current
  period and report Paused. Retry on the existing observation deadline even if focus stays on the
  same app. Missing coverage, unavailable foreground and failed operations also keep periodic checks.
- If the profiles differ in whether a rule is usable, the idle worker uses power-source notifications
  or rechecks the source once a second when event coverage is unavailable. While Windows
  cannot verify the source and the saved foreground policies differ, Timer Resolution releases its request, pauses
  new requests, and rechecks the source once a second.
- Timer Resolution releases its owned request before refreshing capability bounds. A failed release keeps Timer
  Resolution scheduled while it owns the request. Status shows Paused when an enabled rule needs a foreground
  observation that is unavailable. A known nonmatch stays Waiting, and an active release or capability error takes
  precedence. The Action Log records a repeated identical release error once until the request is renewed or
  released.

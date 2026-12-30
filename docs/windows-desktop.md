# Desktop integration APIs

[Windows API reference](windows-api-reference.md) · [Runtime contracts](runtime-contracts.md)

## System tray lifecycle

`src/platform/windows/menu_theme.rs` prepares the native tray menu before each opening. It follows Windows' app light/dark preference using private UxTheme ordinals 135 (`SetPreferredAppMode`, Default=0 / AllowDark=1), 133 (`AllowDarkModeForWindow`), 104 (`RefreshImmersiveColorPolicyState`), and 136 (`FlushMenuThemes`), as used by [Microsoft PowerToys](https://github.com/microsoft/PowerToys/blob/main/src/modules/ZoomIt/ZoomIt/Utility.cpp). These are undocumented exports, not stable SDK contracts. [RtlGetVersion](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/wdm/nf-wdm-rtlgetversion) gates the changed ordinal-135 signature to Windows 10 build 18362 or later; all exports must resolve from a System32-only `LoadLibraryExW` load retained for the process lifetime. Missing support preserves the standard menu. [SystemParametersInfoW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-systemparametersinfow) with `SPI_GETHIGHCONTRAST` preserves native high-contrast rendering; failed accessibility queries also select Default. No owner-drawn menu or persistent Windows preference change is used.

`src/ui/lifecycle.rs` assigns the executable's embedded Winderust icon when the native window becomes available, independently of tray installation. `src/backend/tray.rs::set_window_icon` reuses the shared resource loaded by [LoadImageW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-loadimagew) and sets both `ICON_SMALL` (caption) and `ICON_BIG` (Alt+Tab) with [WM_SETICON](https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-seticon). Shared icon handles remain valid for the process lifetime and must not be destroyed by the caller.

`src/backend/tray.rs` uses a separate native host for tray callbacks. Each successful `NIM_ADD` is followed by `NIM_SETVERSION` with `NOTIFYICON_VERSION_4`, including after Explorer restarts. Failed version negotiation removes the incomplete registration so the existing tray retry can recover. `NIF_SHOWTIP` retains the standard tooltip. The low word of the callback's `lParam` contains the event and the high word identifies the icon. Keyboard activation (`NIN_KEYSELECT`), selection (`NIN_SELECT`), and balloon clicks request Show Winderust. Keyboard and mouse context requests both arrive as `WM_CONTEXTMENU`. See [Shell_NotifyIconW](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shell_notifyiconw) and [NOTIFYICONDATAW](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-notifyicondataw).

For `WM_CONTEXTMENU`, the callback's `wParam` has no documented coordinates. [Shell_NotifyIconGetRect](https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shell_notifyicongetrect) supplies signed screen coordinates and an exclusion rectangle for [TrackPopupMenuEx](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-trackpopupmenuex). [GetCursorPos](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getcursorpos) supplies a fallback if the shell cannot locate the icon. The tray host requests foreground before tracking and posts `WM_NULL` afterwards for normal repeated popup dismissal. `NIM_SETFOCUS` returns focus to the notification area when the menu closes without opening Winderust or its Exit prompt. See [TrackPopupMenu remarks](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-trackpopupmenu#remarks).

The hidden tray host runs the stop-event message loop in `src/platform/windows/message_loop.rs`. `src/backend/tray.rs` also sends a pointer-free stop message with [SendNotifyMessageW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendnotifymessagew) so the owner can call [EndMenu](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-endmenu) during nested popup tracking. The owner releases shortcuts and destroys its own window after tracking returns. The caller uses a bounded [WaitForSingleObject](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject) on the thread handle and records a shutdown error if the owner stalls.

Tray toggle items use native [AppendMenuW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-appendmenuw) `MF_CHECKED` flags and `MF_POPUP` submenus grouped by navigation section. Attached submenus are owned by the root menu; unattached menus are destroyed on failure. The callback queues typed actions for the UI tick instead of mutating runtime settings. The tray reads the power source when the menu opens and uses that observation for persisted checkmarks and the queued action. When Windows cannot report the source, the menu keeps the master switch and shared feature toggles available and omits profile-specific toggles. `SettingsEditor` persists only the chosen master/feature flag, preserving other drafts and the other power-source profile, and rolling back on save failure. Dashboard/process pause controls are not tray actions.

The main-window subclass in `src/ui/lifecycle.rs` and the tray's hidden top-level
window in `src/backend/tray.rs` acknowledge
[`WM_QUERYENDSESSION`](https://learn.microsoft.com/en-us/windows/win32/shutdown/wm-queryendsession)
immediately. A confirmed
[`WM_ENDSESSION`](https://learn.microsoft.com/en-us/windows/win32/shutdown/wm-endsession)
closes runtime intake and wakes the normal exit path. A canceled notification
leaves the app running. Cleanup runs outside the window callbacks and can be
interrupted by Windows ending the session.

Tray Exit publishes one quit request. The lifecycle restores the window and
`Workspace` owns confirmation and shutdown. Cancelling preserves Hide to tray
behavior.


| API | Used for | Reference |
| --- | --- | --- |
| `Shell_NotifyIconW` | Adds and removes the icon, enables version-4 callbacks, and returns focus to the notification area after tracking. | https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shell_notifyiconw |
| `GetForegroundWindow`, `IsIconic` | Route background or minimized close requests to the quit prompt and foreground close requests through Hide to tray. The decision uses the current window state. | [GetForegroundWindow](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getforegroundwindow), [IsIconic](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-isiconic) |

## Tray restoration

`src/ui/lifecycle.rs` asks CPUI to close the main view only after the
[tray safeguards](runtime-contracts.md#application-boundaries) pass.
`TrayPlacement` in `src/platform/windows/window_dpi.rs` captures the normal rectangle
and normal or maximized state with [GetWindowPlacement](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getwindowplacement).
Keep the [WINDOWPLACEMENT](https://learn.microsoft.com/en-us/windows/win32/api/winuser/ns-winuser-windowplacement)
in memory for this session. On the replacement HWND, [SetWindowPlacement](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowplacement)
uses `SW_HIDE` to set the Restore Down rectangle before CPUI shows the window in its saved state.
Windows adjusts wholly offscreen placements when monitor configuration changes.
Passing workspace coordinates directly to `SetWindowPos` can cause drift.

`src/platform/windows/window_dpi.rs::ensure_visible` checks a restored GUI window's physical
screen rectangle with [GetWindowRect](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getwindowrect)
and [MonitorFromRect](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-monitorfromrect)
on Winit's DPI-aware UI thread. A wholly off-screen window is moved to the nearest connected
monitor's work-area origin from [GetMonitorInfoW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getmonitorinfow).
[SetWindowPos](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setwindowpos)
uses `SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE`. Visible placements and window dimensions
remain unchanged. This check applies to normal windows. Failures are reported.

`src/backend/tray.rs` owns a hidden native top-level window and message thread independently of
the application window. It registers [TaskbarCreated](https://learn.microsoft.com/en-us/windows/win32/shell/taskbar#taskbar-creation-notification)
and re-adds the notification icon after Explorer restarts. A top-level host is required because
[message-only windows do not receive broadcasts](https://learn.microsoft.com/en-us/windows/win32/winmsg/window-features#message-only-windows).
[ChangeWindowMessageFilterEx](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-changewindowmessagefilterex)
allows only that payload-free shell notification through UIPI for elevated execution.
`src/ui/lifecycle.rs` retries failed registration at five-second
intervals, recreates a failed host, and permits closing the workspace to the
tray only while the icon is registered. Tray actions enqueue restore or quit
requests. The tray host stays alive while the workspace is hidden.

`src/backend/tray/system_wide_shortcuts.rs` owns registration for Show Winderust
and feature toggles on that same window thread.
[RegisterHotKey](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-registerhotkey)
uses `MOD_NOREPEAT`. Save and Import stage new chords with distinct identifiers
and reuse registered chords when an assignment moves between actions.
[WM_HOTKEY](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-hotkey)
must match the active identifier, virtual key, and modifiers before queuing
an action. Only Show Winderust requests a window restore. The app update loop
handles feature toggles even when no window frame is drawn.
[UnregisterHotKey](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-unregisterhotkey)
releases cancelled, replaced, or cleared bindings. The owner releases its
remaining registrations before destroying the tray window. Hiding or restoring
the workspace leaves registration intact. Windows controls foreground activation under
[SetForegroundWindow](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-setforegroundwindow).

## Tray UI wakeups

`src/backend/tray.rs` wakes the workspace on tray actions, visibility changes, TaskbarCreated, and WM_POWERBROADCAST/PBT_APMPOWERSTATUSCHANGE. The power-status event refreshes the tray's AC/battery feature profile through GetSystemPowerStatus. Reference: https://learn.microsoft.com/en-us/windows/win32/power/pbt-apmpowerstatuschange . No undocumented contract.

Tray and duplicate-launch requests wake CPUI's application update callback even
when no workspace window exists. [`AppControl`](https://docs.rs/cpui/0.3.0/cpui/struct.AppControl.html)
opens the main view on demand or focuses the existing one. `src/ui/lifecycle.rs`
gets each HWND from `Ui::window_handle` and attaches the icon and subclass again.
The next update checks once for a failed reopen and logs it. A new restore request can retry.
If the tray icon also failed, the surviving UI message loop schedules one retry in five
seconds. Recovery of either surface or shutdown cancels the timer.
Start minimized keeps the initial window hidden only after tray registration succeeds.

CPUI delivers Back and Forward input. The owner-thread
[subclass](https://learn.microsoft.com/en-us/windows/win32/api/commctrl/nf-commctrl-setwindowsubclass)
handles [WM_KEYUP](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-keyup)
with [VK_APPS](https://learn.microsoft.com/en-us/windows/win32/inputdev/virtual-key-codes)
for the focused Process List menu when the window is in the foreground. It wakes
CPUI, forwards the message through
[DefSubclassProc](https://learn.microsoft.com/en-us/windows/win32/api/commctrl/nf-commctrl-defsubclassproc),
and removes itself on native window destruction.

The same `src/ui/lifecycle.rs` subclass reads the previous key state in bit 30
of `lParam` on [WM_KEYDOWN](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-keydown)
and [WM_SYSKEYDOWN](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-syskeydown).
The workspace uses the first key press for feature shortcuts so a held key
applies one settings change. Both messages continue through DefSubclassProc for
normal CPUI keyboard input.

While Dashboard is visible, `src/backend/dashboard_metrics.rs` uses
`src/backend/power_source.rs` to read `ACLineStatus` and `BatteryFlag` together.
An offline A/C source maps to On Battery. A known system battery with the
`BATTERY_FLAG_CHARGING` bit maps to Charging. An online source maps to Plugged In
when charge activity is unconfirmed, and a missing observation maps to
Unavailable. [GetSystemPowerStatus](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-getsystempowerstatus),
[SYSTEM_POWER_STATUS](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-system_power_status).


## Administrator relaunch and single-instance handoff

`src/main.rs` acquires the session-local single-instance mutex before its administrator check. A fresh
normal launch therefore requests elevation immediately through `src/backend/privilege.rs`, then
exits while the elevated replacement waits for its mutex ownership to end. `ShellExecuteExW` uses
the private elevated-relaunch argument. `SEE_MASK_NOASYNC` completes process creation before the
standard process exits, and `SEE_MASK_NOCLOSEPROCESS` confirms that Windows returned a live
replacement-process handle. If an instance already owns the mutex, an ordinary duplicate instead
signals the session-local auto-reset event that restores the running workspace through
`src/backend/tray.rs`; it does not open another UAC prompt or elevated waiter. The primary waits on
that event from a blocked listener thread, so the handoff adds no polling wake source. A failed
mutex wait is reported separately from an occupied mutex. The relaunch code treats
`ERROR_CANCELLED` from `ShellExecuteExW` as the user's response to the elevation prompt and
reports other launch failures.

| API | Used for | Reference |
| --- | --- | --- |
| `ShellExecuteExW` / `SHELLEXECUTEINFOW` | Starts the current executable with the `runas` verb and confirms creation of the elevated replacement before the caller exits. | https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shellexecuteexw / https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-shellexecuteinfow |
| `SEE_MASK_NOASYNC` | Keeps shell activation synchronous because the standard instance exits immediately after a successful launch. | https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-shellexecuteinfow |
| `SEE_MASK_NOCLOSEPROCESS` | Requests the replacement process handle used to distinguish accepted shell execution from an actual process launch. | https://learn.microsoft.com/en-us/windows/win32/api/shellapi/ns-shellapi-shellexecuteinfow |
| Named mutex / `WaitForSingleObject` | Keeps normal launches single-instance and protects watchdog recovery from startup cleanup. `src/backend/win_util.rs` releases ownership on the acquiring thread. | https://learn.microsoft.com/en-us/windows/win32/sync/mutex-objects / https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject |
| `CreateEventW` / `OpenEventW` / `SetEvent` | Carries a duplicate normal launch to the existing process as a coalescing restore request without polling. A failure to create the event or start its listener appears as a startup warning. An unexpected event wait failure stops the listener and records the native error. | [CreateEventW](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-createeventw), [OpenEventW](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-openeventw), [SetEvent](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-setevent), [WaitForSingleObject](https://learn.microsoft.com/en-us/windows/win32/api/synchapi/nf-synchapi-waitforsingleobject) |

### Single-instance window restoration

`src/main.rs` uses the same session-local names across builds and portable
copies. See [Kernel object namespaces](https://learn.microsoft.com/en-us/windows/win32/termserv/kernel-object-namespaces).

- `Local\Winderust.SingleInstance` prevents concurrent automation.
- Duplicate launches signal `Local\Winderust.RestoreWindow` before the first
  window opens or while the workspace is in the tray.
- The watchdog bypasses the instance mutex so it can outlive the app.
  `Local\Winderust.RecoveryHandoff` protects journal replay and Adaptive plan
  cleanup from the next startup.

## Start with Windows

`src/backend/startup.rs` registers Winderust in the
[per-user Run key](https://learn.microsoft.com/en-us/windows/win32/setupapi/run-and-runonce-registry-keys).
The command quotes the resolved executable path. Launching the executable from the Run key
opens the same CPUI workspace as a normal launch. Registration checks the full command
against the documented 260-character limit before opening the key for writing.

Disabling Start with Windows removes only the exact registry command written for the
current portable executable. A missing value or a different command is left alone.
The read and delete share a registry transaction, so an external edit that interrupts
the transaction cannot cause this copy to delete the replacement.
[RegOpenKeyTransactedW](https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regopenkeytransactedw) ·
[CommitTransaction](https://learn.microsoft.com/en-us/windows/win32/api/ktmw32/nf-ktmw32-committransaction)

## Update checks

`src/backend/update_checker.rs` owns the WinHTTP handles for one HTTPS GET to
[`updates.json`](https://tatshsiow.github.io/Winderust/updates.json). It requires
successful timeout and redirect policy configuration and captures native errors
immediately. Only HTTP 200 may supply a manifest. The client requires both
channel fields and validates semantic versions before constructing links under
the fixed Winderust release URL. There is no GitHub REST request from the app.

| API | Used for | Reference |
| --- | --- | --- |
| `WinHttpSetTimeouts` | Sets five-second resolve, connect, send, and receive timeouts per operation. | https://learn.microsoft.com/en-us/windows/win32/api/winhttp/nf-winhttp-winhttpsettimeouts |
| `WinHttpSetOption` | Sets [`WINHTTP_OPTION_REDIRECT_POLICY_NEVER`](https://learn.microsoft.com/en-us/windows/win32/winhttp/option-flags#winhttp_option_redirect_policy) on the unsent request. Redirects return a status to the caller. | https://learn.microsoft.com/en-us/windows/win32/api/winhttp/nf-winhttp-winhttpsetoption |
| `WinHttpQueryHeaders` | Reads numeric HTTP status into a DWORD after receiving headers. | https://learn.microsoft.com/en-us/windows/win32/api/winhttp/nf-winhttp-winhttpqueryheaders |
| `WinHttpReadData` | Reads through EOF with a 4 KiB limit and one extra byte to detect overflow. The five-second body budget is checked after each synchronous read. An in-flight read can extend the total time. | https://learn.microsoft.com/en-us/windows/win32/api/winhttp/nf-winhttp-winhttpreaddata |

## External web links

`src/ui/lifecycle.rs::open_url` opens About and update links through `ShellExecuteW`.
It accepts HTTPS URLs only, rejects credentials and control/whitespace characters, passes
no shell command or parameters, and reports return codes at or below 32 as failures.
`src/ui/settings_pages.rs` reports failures in the workspace.

| API | Used for | Reference |
| --- | --- | --- |
| `ShellExecuteW` | Opens a validated HTTPS link with the registered Windows handler. | https://learn.microsoft.com/en-us/windows/win32/api/shellapi/nf-shellapi-shellexecutew |

## Appearance change notifications

- `src/ui/lifecycle.rs` receives appearance notifications on the workspace HWND
  through its existing [window subclass](https://learn.microsoft.com/en-us/windows/win32/api/commctrl/nf-commctrl-setwindowsubclass).
  The workspace refreshes its cached CPUI themes through `src/ui/settings_pages.rs`
  regardless of which automation features are active. Hidden and minimized windows
  defer the refresh until they next draw. The runtime event watcher also forwards
  appearance changes when its current mode handles them. [WM_SETTINGCHANGE](https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-settingchange),
  [WM_THEMECHANGED](https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-themechanged),
  [WM_DWMCOLORIZATIONCOLORCHANGED](https://learn.microsoft.com/en-us/windows/win32/dwm/wm-dwmcolorizationcolorchanged),
  [WM_SYSCOLORCHANGE](https://learn.microsoft.com/en-us/windows/win32/gdi/wm-syscolorchange).
- `src/platform/windows/appearance.rs` reads UISettings `AccentDark1` for Light
  and `AccentLight2` for Dark and AMOLED via
  [GetColorValue](https://learn.microsoft.com/en-us/uwp/api/windows.ui.viewmanagement.uisettings.getcolorvalue).
  CPUI handles system light and dark mode. Each successful
  [RoInitialize](https://learn.microsoft.com/en-us/windows/win32/api/roapi/nf-roapi-roinitialize)
  is balanced after the UISettings object is released. The custom accent overrides
  those shades until a Windows contrast theme takes priority. The workspace uses
  the CPUI accent as its starting color if the native accent read fails.
- Workspace appearance also checks `SPI_GETHIGHCONTRAST` independently of the
  WinRT appearance read. If active, `src/platform/windows/appearance.rs` reads
  `COLOR_WINDOW`/`COLOR_WINDOWTEXT` and `COLOR_HIGHLIGHT`/`COLOR_HIGHLIGHTTEXT`
  and converts their COLORREF values to RGB for the shared palette. The tray
  shares the contrast flag reader. Repeated native reads return the same
  system-owned scheme pointer, which callers leave untouched. Microsoft's .NET
  implementation documents the discrepancy in the SDK structure guidance.
  [SystemParametersInfoW](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-systemparametersinfow),
  [GetSysColor](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getsyscolor),
  [Microsoft .NET Win32 binding](https://source.dot.net/System.Private.Windows.Core/Windows/Win32/PInvokeCore.SystemParametersInfo.cs.html).

## UI animation preference

- `src/platform/windows/appearance.rs::read` reads `UISettings.AnimationsEnabled`
  alongside the accent color. `src/ui/settings_pages.rs` applies the
  saved motion preference to CPUI themes. Follow system disables motion if the
  native read fails. Windows appearance-change notifications refresh it.
- Official reference: https://learn.microsoft.com/en-us/uwp/api/windows.ui.viewmanagement.uisettings.animationsenabled

## Accent color picker

- `src/ui/settings_pages.rs` uses an in-app color picker and hex field.
  The controls edit the settings draft. Save persists the selected accent and
  palette changes.

## Mixed-DPI window geometry

[CPUI's Windows scaling handler](https://github.com/DEEIX-AI/cpui/blob/v0.3.0/crates/cpui/src/platform/windows/rescale.rs)
owns monitor transitions. During
[WM_DPICHANGED](https://learn.microsoft.com/en-us/windows/win32/hidpi/wm-dpichanged),
it applies the suggested position to Winit's first resize through
[WM_WINDOWPOSCHANGING](https://learn.microsoft.com/en-us/windows/win32/winmsg/wm-windowposchanging)
to avoid [Winit's old-monitor feedback loop](https://github.com/rust-windowing/winit/issues/4600).
CPUI adds the sizing frame to the scaled client size once for restored windows and uses the
full suggested rectangle for maximized windows. Applying outer dimensions in Winderust
before CPUI handles the resize would count the restored frame twice.

## Themed window chrome

`src/ui/workspace.rs` uses CPUI's `Options::decorations(false)` for the
custom title bar. [CPUI's Windows frame](https://github.com/DEEIX-AI/cpui/blob/v0.3.0/crates/cpui/src/platform/windows/frame.rs)
handles the native resize border and uses the current monitor's work area when
maximized.

Winderust uses CPUI's `Ui::maximize_button` for the Windows 11
[Snap Layouts hit target](https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/ui/apply-snap-layout-menu).
[CPUI's caption input](https://github.com/DEEIX-AI/cpui/blob/v0.3.0/crates/cpui/src/platform/windows/caption.rs)
returns `HTMAXBUTTON` during
[WM_NCHITTEST](https://learn.microsoft.com/en-us/windows/win32/inputdev/wm-nchittest).
The caption's Close button calls `Ui::request_close`, which routes through
CPUI's close callback and Winderust's tray or exit handling. No undocumented
Windows contract.

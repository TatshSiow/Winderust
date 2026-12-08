<p align="center">
  <img src="image/icon-design.png" alt="Winderust logo" width="144" height="144">
</p>

<h1 align="center">Winderust</h1>

<p align="center">
  <strong>Windows Performance &amp; Power Manager</strong><br>
  An engine to improve your Windows experience.
</p>

<p align="center">Powered by <strong>Rust</strong> and <strong>CPUI</strong>.</p>

<p align="center">
  <a href="https://github.com/TatshSiow/Winderust/releases"><strong>Download the latest release</strong></a>
  &nbsp;&middot;&nbsp;
  <a href="#features">Features</a>
  &nbsp;&middot;&nbsp;
  <a href="#runbuild-it-yourself">Build from source</a>
</p>

<p align="center">
  <a href="https://discord.com/invite/M7nctFZUxX">
    <img src="resources/discord-button.svg" alt="Join the Winderust Discord community" width="144" height="40">
  </a>
</p>

> [!WARNING]
> Alpha state, expects things to break,imperfect or not nicely handled.

<p align="center">
  <img src="resources/Dashboard.png" alt="Winderust Dashboard with live metrics and a process table" width="960">
  <br><em>Dashboard shown with sample data.</em>
</p>

## Features

- Adaptive Engine - automatic background process restraint.
- Power Plan Control - switch plans manually or by app focus, running apps, CPU load, activity, or time. Optionally restore the previous plan when no rule selects one.
- Adaptive Processor Power - adjust processor settings to match demand through the temporary Winderust Adaptive plan.
- Advanced Power Plan Tuning - adjust processor performance, core parking, boost, and thread scheduling policies.
- CPU Control - CPU Limiter, CPU Sets (Soft), Processor Affinity (Hard), and Cache Domain presets.
- Priority Control - Process Priority, Thread Priority, Dynamic Priority Boost, I/O Priority, GPU Priority, and Memory Priority. Efficiency Mode sets power-efficiency preferences by app and window state.
- Watchdog groups app automation features.
  - Resource Thresholds - alert on sustained CPU or working-set usage combined by executable path. Trim memory, Terminate, and Restart require an exact executable path. Trim memory is available for working-set rules.
  - Memory Trim - trim idle process working sets with optional focus and visible-window exclusions.
  - Keep Running - relaunch selected desktop apps after their last instance exits. Start the app yourself once to arm its rule.
  - Sleep Prevention - ask Windows to stay awake while selected apps run, with an option to keep the display on.
  - Instance Limits - get notified when an app exceeds your chosen instance count in your Windows session. Launches still proceed.
  - App Suspension - pause selected apps when inactive.
- Timer Resolution for selected apps.
- Instance Balancing - distribute whole-core CPU Sets (Soft) preferences across eligible app instances in your Windows session.
- Dashboard - monitor CPU, memory, disk, and network, inspect running processes, and edit per-app rules.
- Action Log - review action history and export it to CSV.
- Win32 Priority Separation - adjust Windows scheduler time slices and foreground boost, with backup and restore.
- Interrupt Timing - capture DPC and ISR activity in Adaptive Engine. View the capture timeline or export the report to JSON.

## Getting started

Download and extract the release ZIP, then run `winderust.exe`. Settings are saved in `settings.toml` beside the executable.

Check the [changelog](CHANGELOG.md) before upgrading; settings formats can change between alpha releases.

Efficiency Mode uses `[efficiency_mode]` in `settings.toml`. When upgrading from an alpha with the older settings format, configure Efficiency Mode again and choose **Save**.

## Run/Build it yourself
- [Prerequisites](https://rustup.rs)

Debug build
```powershell
cargo run --locked
```

Release build
```powershell
cargo build --locked --release
```

The release build is in `target\release\winderust.exe`.


## Bug Report

Include your Winderust version, Windows version, and steps to reproduce the problem.

Attach these logs from beside the executable if present:

- `winderust-diagnostics.log`
- `winderust-recovery.log`
- other`*.previous.log` files

Logs may contain process names and local path, review them before upload/reporting.

Using developer **End Task**, system crash or power loss may not generate the log.

## Contributions

Check:
- [CONTRIBUTING.md](https://github.com/TatshSiow/Winderust/blob/main/CONTRIBUTING.md)
- [SECURITY.md](https://github.com/TatshSiow/Winderust/blob/main/SECURITY.md)

## License

Copyright (C) 2026 Tatsh Siow.
Licensed under [GPL-3.0-only](LICENSE).

> [!WARNING]
> Winderust is still in ALPHA state, expects things to break,imperfect or not nicely handled.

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
  <a href="https://github.com/TatshSiow/Winderust/releases"><img src="resources/download-button.svg" alt="Download" width="124" height="40"></a>
  &nbsp;
  <a href="https://discord.com/invite/M7nctFZUxX"><img src="resources/discord-button.svg" alt="Join the Winderust Discord community" width="144" height="40"></a>
</p>



<p align="center">
  <img src="resources/Dashboard.png" alt="Winderust Dashboard with system charts, charging status, the current power plan, recent activity, and the Process List" width="960">
  <br><em>Dashboard shown with sample data.</em>
</p>

## Features

- Adaptive Engine - automatic background process restraint.
- Power Plan Control - automatic power plan selection.
- Adaptive Processor Power - automatic adjust power plan processor settings.
- Advanced Power Plan Tuning - adjust processor performance, core parking, boost, and thread scheduling policies.
- CPU Control - automatic adjust cpu allocation.
- Priority Control - automatic adjust priority settings.
- Watchdogs - Monitor resources, applications etc. and react based on selection.
- (more to come....)

## Getting started

Download and extract the release ZIP, then run `winderust.exe`. Settings are saved in `settings.toml` beside the executable.

Use the [offline CLI](docs/development.md#offline-cli) to check the executable version
and supported commands without opening the workspace.
For [read-only runtime queries](docs/development.md#read-only-runtime-queries),
start the workspace with `winderust.exe --enable-read-only-cli`.

Check the [changelog](CHANGELOG.md) before upgrading; settings formats might still changeing between alpha phases.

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

Attach all logs from beside the executable if present:

- `winderust-diagnostics.log`
- `winderust-recovery.log`
- other`*.previous.log` files

Logs may contain process names (or maybe your Windows account name) and local path, review them before upload/reporting.

Using developer **End Task**, system crash or power loss may not generate some logs.

## Contributions

Check:
- [CONTRIBUTING.md](https://github.com/TatshSiow/Winderust/blob/main/CONTRIBUTING.md)
- [SECURITY.md](https://github.com/TatshSiow/Winderust/blob/main/SECURITY.md)

## License

Copyright (C) 2026 Tatsh Siow.

Licensed under [GPL-3.0-only](LICENSE).

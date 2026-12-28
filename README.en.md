# Codex Token Report

[简体中文](README.md) | **English**

A native desktop app built with Rust and GPUI Kit.

Some calculations are based on [CodexBar](https://github.com/steipete/CodexBar).

Codex Token Report reads your local Codex logs without modifying them. View token usage and estimated API costs by day or hour, break them down by model, project, or session, and track your account quota and reset history.

Usage data stays on your computer, so you can still view past records after deleting the original logs. Cost estimates use API rates and Fast pricing multipliers.

![Usage overview showing seven days of token usage, estimated API costs, and calls by model](docs/screenshots/native-overview.png)

## Build and run

On Windows, you need MSVC, the Windows SDK, and CMake. The `gui` directory pins Rust to version 1.101.0.

```powershell
cd gui
cargo build --release --locked
./target/release/codex-report-gui.exe
```

On macOS and Linux, run `./target/release/codex-report-gui`. By default, closing the window leaves the app running in the Windows system tray or the macOS menu bar. On Linux, closing the window quits the app.

**No arguments are required.** Running the app without arguments opens the main window. Launching it again brings the existing window to the front.

| Option | Default | Description |
| --- | --- | --- |
| `--tray` | Off | Start in the system tray with the main window hidden. |
| `--no-tray` | Off | Quit when the last window closes. |
| `--offline` | Off | Disable online price updates and live quota checks. You can still scan logs and view saved records. |
| `--codex-home PATH` | Saved directory. On first launch, `CODEX_HOME` if set, otherwise `~/.codex`. | Use the specified Codex log directory for this run only. |
| `--data-dir PATH` | `$env:LOCALAPPDATA\CodexTokenReport` on Windows, `~/.local/share/codex-token-report` on macOS and Linux | Set the directory for the usage database (`usage.sqlite3`) and interface preferences (`desktop.json`). |
| `--timezone ZONE` | `Asia/Taipei` | Set the IANA time zone for reports, such as `Asia/Shanghai`. |
| `--scan-interval-minutes MINUTES` | `60` | Scan when logs change and at the specified interval. Set to `0` to turn off both automatic scans. The app still scans once at startup. |
| `--scan-only` | Off | Scan once and exit without opening a window or showing a tray icon. |
| `-h` / `--help` | Off | Show help and exit. |

For the web version, omit the `.exe` extension on macOS. On Linux, omit `--features desktop` when building and `--tray` when launching. For build options on Linux desktops, see [System tray and background operation](docs/details.md#托盘与后台运行) (in Chinese).

## Screenshots

**Today at a glance**

On Windows, left-click the system tray icon to open this panel.

<img src="docs/screenshots/native-today.png" alt="Windows tray panel showing hourly usage, input and output tokens, and estimated API cost" width="388">

**Session usage**

Click the arrow next to a session to see separate usage totals for the parent and each child session. Select a row on the left. The right pane shows usage trends and the model, cost, and service tier for each call.

![Build the search page expanded to show the parent and child sessions alongside Standard and Fast calls](docs/screenshots/native-sessions.png)

**Reset history**

Blue bars show the remaining quota. Orange lines mark reset times.

![Weekly quota and reset history in dark mode with one reset selected as the start of a range](docs/screenshots/native-resets.png)

**Quota value**

Switch between **USD** and **Credits** to see the estimated value of a full quota cycle.

![Quota value showing the share used this cycle, the estimated full-cycle value in USD, and readings for the last five cycles](docs/screenshots/native-quota-value.png)

## More information

Licensed under [GPL-3.0-only](LICENSE). See the [Fluent System Icons license](gui/assets/fluent/LICENSE) for the icons used in the desktop app.

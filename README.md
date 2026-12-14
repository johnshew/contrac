# Connection Tracker

Connection Tracker (Contrac) watches your internet connection from the Windows
tray. It charts response times, tells you when the connection drops, and keeps
a log of every outage that you can show your provider.

![Connection Tracker window showing the latency chart, recent outages and the current response time](docs/screenshot.png)

## What it does

- Sends one ping a second to each of four public addresses and charts the
  replies over the last minute, ten minutes, hour or day.
- Marks an outage when none of them answers, shows a notification, and turns
  the tray icon red until the connection returns.
- Explains app problems in the notification body and holds back repeats of the
  same message for 30 seconds. Outage and report-saved notifications are unaffected.
- Appends each outage to a log file with its start, end and length.
- Shows messages for up to 500 completed outages from this run below the chart,
  oldest to newest, regardless of the selected chart range. The list follows
  the latest message until you scroll up; scroll to the bottom to resume following.
  The first two rows are `Started on <datetime>` and `Contrac version: <version>`.
  The pane fits up to five rows depending on window height and does not change
  size as messages arrive. A thin, rounded scrollbar appears only when more
  rows are available. Tab to the messages to scroll with Up/Down, Page Up/Page Down,
  or Home/End.
- Sits in the tray using very little memory, and follows your Windows light or
  dark setting.
- Remembers your chosen time range and window position/size across monitors,
  and brings the existing window to the front if launched again.

In Settings you can change which addresses are checked (one to eight, in a
scrollable list) or choose where log files are saved. The `...` menu's
**Messages** item and Settings' **Show messages** checkbox control the same
remembered preference. Hide messages to give the chart more room without
stopping outage logging. In Settings you can also turn on **Start with Windows**
or **Start in system tray**, or use **Reset settings** to return to defaults.

## Install

The easiest way is the Microsoft Store:

<https://www.microsoft.com/store/apps/9P7D2CC6Q9DH>

Connection Tracker needs 64-bit Windows 10 or 11.

### Portable download (Windows x64)

Download `Contrac_<StoreVersion>_x64.exe` and `SHA256SUMS.txt` from the
[latest GitHub release](https://github.com/johnshew/contrac/releases/latest).
No installation is needed: copy the `.exe` to any folder and run it without
MSIX or a Visual C++ redistributable. The unpackaged app still saves settings
in the `HKCU` registry and writes logs to Documents by default.

In PowerShell, run the following from the download folder, replacing the
example filename with the asset you downloaded:

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath 'Contrac_2.1.0.0_x64.exe'
```

Compare the hash with the entry for that filename in `SHA256SUMS.txt`. A match
verifies file integrity against the release manifest, not publisher identity.
The portable `.exe` is unsigned, so Windows SmartScreen may warn or block it.

## Privacy

Connection Tracker checks your connection by sending pings to 1.1.1.2,
8.8.8.8, 208.67.222.222 and 9.9.9.9, or to the addresses you choose in
Settings. It sends nothing else over the network and collects no personal
data. Its log files stay on your computer, in your Documents folder or the
folder you choose; their names include your computer's name.

The default addresses are operated by Cloudflare, Google, OpenDNS (Cisco) and
Quad9.

## Log files

Two kinds of file are written to the log folder. Times are local time with the
offset from UTC.

| File | Contents |
| --- | --- |
| `contrac <computer> <start time> timeouts.log` | One line per outage: start, end, length in seconds. |
| `<computer> <time> samples.log` | Written when you choose `Export samples`: one line per ping with its time, the response in milliseconds or `timeout`, and the address. |

## Build

You need Windows, Rust, and Visual Studio Build Tools with the "Desktop
development with C++" workload and a Windows SDK.

```powershell
cargo test --locked --target x86_64-pc-windows-msvc
cargo run --locked --target x86_64-pc-windows-msvc
```

[BUILDING.md](BUILDING.md) covers packaging and how a release is made.
[CHANGELOG.md](CHANGELOG.md) lists what changed in each version.

## How it is built

The app is a single executable written in Rust against the Win32 API, with no
UI framework. The chart is drawn with Direct2D.

| Path | Purpose |
| --- | --- |
| `src/engine.rs` | Probing, outage detection, sample storage and logs. No UI code. |
| `src/chart_model.rs` | Chart maths: time buckets, scales and ticks. Pure and unit-tested. |
| `src/chart_d2d.rs` | Draws the chart with Direct2D. |
| `src/ui_win32.rs`, `src/ui_layout.rs`, `src/ui_theme.rs`, `src/ui_locale.rs` | The window, its layout, colours, and Windows-locale time/date formatting. |
| `src/tray.rs` | The tray icon and notifications. |
| `src/startup.rs` | Start with Windows (`StartupTask` when packaged, `HKCU` Run key when unpackaged). |
| `src/settings.rs` | Settings stored in the registry (scale, time range, probes, log folder, `ShowMessages`, startup, window placement). |
| `msix/` | Packaging, test and Store release scripts. |

## Licence

MIT. See [LICENSE](LICENSE).

## Thanks

This started in 2020 as a first project to learn Rust. Thanks to
[Gabriel Dube](https://github.com/gabdube) for native-windows-gui, the toolkit
the first versions were built on.

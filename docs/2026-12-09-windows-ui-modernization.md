---
title: Windows UI Modernization Investigation and Proposal
description: Evaluation of pure-Rust native Windows UI options and a two-phase migration plan off native-windows-gui
date: 2026-12-09
---

# Windows UI Modernization Investigation and Proposal

**Date:** 2026-12-09  
**Status:** Proposed  
**Scope:** Replacing `native-windows-gui` and `winapi` with a modern, small, pure-Rust native Windows UI

## Outcome (version 2.0)

Phase 1 shipped as version 2.0. This document is kept as the record of the
investigation; where it and the code disagree, the code is right. The main
differences from the proposal below:

- The chart draws through a software Direct2D DC render target in `WM_PAINT` and
  `WM_PRINTCLIENT`. The window render target and the hardware path were removed:
  they loaded the GPU driver (about 13 MB of working set) and could leave the
  chart blank in window captures.
- The window was redesigned beyond the proposal: range and scale buttons replace
  the edit boxes, the bottom of the scale is fixed at zero, and red is the only
  colour. The whole window follows the system light or dark setting.
- A settings panel was added: a list of one to eight probe addresses and the log
  folder. An outage now means that no internet address answers; local addresses
  are excluded from outages and latency figures.
- Samples are stored in 12 bytes each, and hiding to the tray releases the
  renderer. Measured on the development machine: about 25 MB working set with the
  window shown and under 4 MB in the tray.
- Rust edition 2021; the `native-windows-gui` and `num` crates are gone.

## 1. Context

Contrac was originally built in 2020 as an early Rust Windows desktop app. At the time, `native-windows-gui` was one of the few toolkits that enabled shipping a small, self-contained native Windows `.exe` in Rust.

Recent work in the repository focused on x64-only packaging, publishing Store `1.8.2.0`, and automating Store releases in GitHub Actions (see [notes.md](../notes.md)). The repository holds no earlier UI modernization investigation; the release prerequisites record (since removed) only defers a "planned UX modernization release".

With packaging and release automation in place, the next major improvement is modernizing the application's look, feel, and Windows UI architecture.

## 2. Current UI and Architecture Limitations

Reviewing [Cargo.toml](../Cargo.toml), [src/main.rs](../src/main.rs), [src/graph.rs](../src/graph.rs), [embed_resources.exe.manifest](../embed_resources.exe.manifest), and [contrac.png](../contrac.png) highlights several structural issues:

- **Legacy, unmaintained GUI stack:** Depends on `native-windows-gui 1.0.13`, `native-windows-derive 1.0.5`, and `winapi 0.3.9` on Rust 2018 edition.
- **Control-based chart hack:** `GraphUi` in [src/graph.rs](../src/graph.rs) allocates 40 individual `nwg::ImageFrame` Win32 child windows (`bars`) and repositions/resizes every one of them on each refresh (a 300 ms timer gated by a 250 ms threshold, so about every 300 ms). Timeout red-bar coloring (`// graph_bar set background to red`) and tooltips remain unimplemented TODOs.
- **Primitive layout and controls:** Min/max bounds are two full-width `TextInput` controls stacked above and below the plot; layout relies on invisible spacer labels (`log_spacer`, `statusbar_spacer`); key stats (`13 ms (10:34) 12.9`) are packed into an unlabeled Win32 `StatusBar`; and "Save Samples" is only reachable from the tray context menu.
- **Missing modern Windows polish:** [embed_resources.exe.manifest](../embed_resources.exe.manifest) has no `PerMonitorV2` DPI awareness declaration (and retains placeholder `CompanyName.ProductName.YourApplication` metadata). `msix/smoke.ps1` records the window as DPI `Unaware`, and this is the source of the one WACK warning recorded for `1.8.2.0` in the release prerequisites record (since removed). There is no Dark Mode support, no Windows 11 Mica/rounded styling, and no structured chart axes or hover feedback.
- **Tight UI/engine coupling:** `AppData` and `App` in [src/main.rs](../src/main.rs) interleave pinging, sample aggregation, log export, and registry persistence directly with `nwg` UI callbacks. The one app-level registry test constructs the `nwg`-derived `App`, so it must move with the extraction.
- **Engine defects the extraction should not carry over:**
  - `AppData.samples` is an unbounded `VecDeque` (four samples per second, never trimmed), so memory grows for as long as the app runs.
  - "Save Samples" writes `<host> <timestamp> samples.log` to the process working directory, not Documents, and panics if the file cannot be created. The timeout log does go to Documents.
  - `on_window_close` unwraps the timeout-log write.

## 3. Design Constraints and Priorities

1. **Smaller is better:** Keep binary size, MSIX size, and background RAM footprint minimal.
2. **No WebView:** Avoid WebView2 / browser-engine shells (Tauri, Electron).
3. **True native Windows controls and feel:** Native Windows 11 styling, Per-Monitor v2 DPI awareness, Light/Dark mode, crisp chart rendering, and clean system-tray behavior.
4. **Stay as Rust as possible:** Do not rewrite in C, C++, or C#; rely on official Rust bindings/glue to Windows APIs rather than fragile niche wrappers.
5. **Preserve distribution strengths:** Keep the clean x64 MSIX/Store pipeline and, as long as practical, a small standalone single-file `.exe` for GitHub Releases.

[AGENTS.md](../AGENTS.md) currently tells contributors to preserve the `native-windows-gui` design and Rust 2018 unless a task explicitly requires a broader migration. Accepting this proposal is that explicit requirement; its engineering rules and repository shape must be updated in the same change series. Nothing here requires leaving the 2018 edition.

## 4. Options Investigated

### Evaluated Pure-Rust Native Windows Options

Crate versions and download counts are from crates.io on 2026-12-09. Size and RAM figures are estimates, not measurements of Contrac; no baseline for the current executable is recorded here yet (see section 9).

| Option | Maintainer / Maturity | Look & Feel (Win11) | Store MSIX Size | Single-File GitHub `.exe` | RAM Footprint | Notes |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **`windows` crate (`0.101`)** (Win32 + Direct2D/DirectWrite + DWM) | Official Microsoft (`microsoft/windows-rs`), widely used; still `0.x` with frequent breaking releases, so pin it | **High** — Mica/dark titlebar, crisp Direct2D chart & KPI header; minimal Win32 controls | **~1–1.5 MB** (zero framework deps) | **Yes** (~1 MB static CRT `.exe`) | **~5–10 MB** | Only imports OS-shipped DLLs; manual layout; dark mode for standard Win32 controls has no documented API (see section 9) |
| **`windows-reactor` + `windows-canvas` (`0.101`)** (WinUI 3 in Rust) | Official Microsoft (`microsoft/windows-rs`), **preview** | **Best** — genuine Fluent 2 controls, Mica, Light/Dark, accent color, full accessibility | **~2–5 MB** (framework-dependent on Windows App Runtime 2.6.4) | **No** (needs WinAppRuntime installed or ~60 MB self-contained folder) | ~30–50 MB | Declarative React/Elm-style Rust components; APIs still evolving in preview; still uses Win32 for system tray |
| **`winio` (`0.13.0-beta.4`)** | Small community crate (`compio-rs/winio`), still beta | Good (Win32 + WinUI backends, Direct2D canvas) | ~1–4 MB | Yes (Win32 backend) | ~10–20 MB | Small user base (~1,650 downloads in the last 90 days) and couples to `compio`; risks repeating the `native-windows-gui` niche-toolkit problem |
| **`winsafe` (`0.0.29`)** | Community safe Win32 wrapper | Classic Win32 `ComCtl32` | ~1–2 MB | Yes | ~5–10 MB | Still needs Direct2D + DWM via `windows` crate for modern look & charting |

### Options Considered and Set Aside

- **Tauri v2 (WebView2):** Small binary (~4–7 MB) and fast UI styling, but introduces a WebView runtime dependency and higher open-window memory (~50–80 MB), conflicting with the no-WebView, pure-native goal.
- **egui / Slint:** Pure Rust and runtime-free, but `egui` is custom-drawn rather than native Windows 11, and `Slint` also draws its own controls, adds its own renderer and runtime to the binary, and is licensed under GPLv3, a royalty-free license that requires attribution, or a paid license (binary size not measured).
- **WinUI 3 + NativeAOT (C# / .NET):** First-class Windows 11 native, but requires rewriting the app out of Rust and breaks single-file standalone GitHub `.exe` distribution.

## 5. Recommended Proposal: Two-Phase Native Rust Migration

Start with **Phase 1 (`windows` crate: Win32 + Direct2D/DirectWrite + DWM)** for stability, minimal size, and immediate visual upgrade, structured so that everything except the thin window shell carries over if the app later moves to **Phase 2 (`windows-reactor` + `windows-canvas` WinUI 3)**.

Phase 1 is the commitment. Phase 2 is an option to evaluate, not a destination: by the estimates above it gives up the single-file `.exe` (priority 5) and costs several times the RAM (priority 1). Take it only if `windows-reactor` leaves preview, a framework-dependent Store package is acceptable, and the Fluent controls and accessibility it brings are judged worth those costs.

### Target Module Architecture and Reuse Map

| Module | Responsibility | Phase 1 (`windows` + Win32 + D2D) | Phase 2 (`windows-reactor` + WinUI 3) |
| :--- | :--- | :--- | :--- |
| `src/engine.rs` *(extracted from `src/main.rs`)* | 4 ICMP pingers (`1.1.1.2`, `8.8.8.8`, `208.67.222.222`, `9.9.9.9`), bounded sample buffer (new; today's is unbounded), outage state machine, KPI aggregates, Documents timeout log auto-save, sample export | UI-agnostic Rust core | **100% reused** |
| `src/settings.rs`, `src/stats.rs` | Registry persistence (`HKCU\SOFTWARE\Vivitap\Contrac`, via `winreg`), rolling stats | Unchanged; neither uses `winapi` or `nwg` | **100% reused** |
| `src/utils.rs` | MSIX package version lookup, hostname, time conversion | Keep these; migrate the hostname call from `winapi` to `windows`. Delete the `nwg::ControlHandle` helpers (`check_hwnd`, `PostMessage`, `SendMessage`, scroll helpers), which exist only for the `nwg` log control | **100% reused** |
| `src/chart_model.rs` *(new, pure Rust)* | Time-bucketing, auto-scale/bounds clipping, Y-axis tick calculation, outage spans, hover hit-testing | Pure Rust data/geometry (no Windows types) | **100% reused** |
| `src/tray.rs` | System tray icon, context menu, minimize/restore, "Disconnected" and "Report saved" notifications (`windows` crate) | Win32 `Shell_NotifyIconW`, including its balloon notifications as today (no WinRT toast API, which would need an AppUserModelID when unpackaged) | **~95% reused** (WinUI 3 has no built-in system tray API) |
| `src/chart_d2d.rs` | Direct2D + DirectWrite chart and KPI rendering | Draws to `ID2D1DeviceContext` in Win32 child surface | **~75–85% reused** (same D2D/DirectWrite draw routine hosted in `windows-canvas` / `SwapChainPanel`) |
| `src/ui_win32.rs` *(thin shell)* | `WndProc`, DWM Mica/Dark titlebar, layout, bounds inputs, Reset/Export buttons, scrollable log control | Thin Phase 1 shell (~400–600 LOC) | **Replaced** by `src/ui_reactor.rs` (`Component`/`View`) |

The reuse percentages are design targets, not measurements.

## 6. Target UX Improvements (Phase 1)

- **Real-time Direct2D Latency Chart:** Anti-aliased latency range bars/average line, Y-axis ticks, time-aligned X-axis, **red vertical bands for timeouts/disconnections**, hover tooltips with exact timestamp/RTT, and an auto-scale toggle alongside compact min/max inputs.
- **At-a-Glance KPI Header:** Live status badge (*Connected / Degraded / Disconnected*) with Current, Average, Min/Max latency, Packet Loss %, and Outage count — replacing the raw status-bar string.
- **Actionable Outage Log:** Scrollable, readable event/outage log with inline buttons for **Reset Stats**, **Export Samples**, and **Open Logs Folder** (surfacing actions previously hidden in the tray menu).
- **Modern Windows 11 Polish:** `PerMonitorV2` DPI awareness, DWM Windows 11 rounded corners, Mica/dark titlebar matching system theme, and clean minimize-to-tray / restore behavior.

## 7. Packaging, Release Pipeline, and Store Readiness

### UI-Migration Impacts on Packaging, Smoke Checks, and Store Submission

- **Application Manifest ([embed_resources.exe.manifest](../embed_resources.exe.manifest)):** Add `PerMonitorV2` DPI awareness and replace placeholder `CompanyName.ProductName.YourApplication` metadata.
- **DLL Allowlist ([msix/package.ps1](../msix/package.ps1)):** Phase 1 keeps static CRT (`+crt-static` in [.cargo/config.toml](../.cargo/config.toml)) and zero external runtimes. The new imports need the deployment review that [AGENTS.md](../AGENTS.md) requires before the allowlist changes. Take the list from `dumpbin /dependents` on the built executable, not from this document. Expect `d2d1.dll`, `dwrite.dll`, `dwmapi.dll`, and `uxtheme.dll`; also `d3d11.dll` and `dxgi.dll` if the chart draws through `ID2D1DeviceContext` on a swap chain (which the Phase 2 reuse claim assumes); and possibly `oleaut32.dll` from `windows-core`. `COMCTL32.dll` and `GDI32.dll` may drop out.
- **Smoke and Screenshot Checks ([msix/smoke.ps1](../msix/smoke.ps1)):** Hosted package tests currently assert via `EnumChildWindows` + `WM_GETTEXT` that:
  - The main window title is `'Connection Tracker'`.
  - Exactly one Win32 `Edit` child control contains `'Starting'`; its text also contains `'Running'`, has no `Registry loading issue` or `Registry saving issue` line, and, when an expected version is passed, has a line matching `^Starting Contrac release <version>$`.
  - Win32 child controls exist with exact text `'Latency'`, `'Log'`, `'Reset Stats'`, and `'Close'`, and exactly one `Button` is named `'Close'`; a posted `BM_CLICK` to it must exit the process with code 0.
  - `PrintWindow` with `PW_RENDERFULLCONTENT` produces `window.png`, the snapshot file that the Store job requires.
  - In Phase 1, either preserve those Win32 child controls or update [msix/smoke.ps1](../msix/smoke.ps1) alongside the UI change. Text drawn by Direct2D (the KPI header, any drawn section labels) is invisible to `WM_GETTEXT`. In Phase 2 (WinUI 3), update `smoke.ps1` to use UI Automation since XAML controls are not Win32 child HWNDs.
  - `smoke.json` will report `PerMonitorAware` instead of `Unaware`, and capture dimensions become physical pixels. Check any caller that passes a fixed `-WindowWidth`/`-WindowHeight`.
- **Hosted runners have no GPU:** `package-test` runs on GitHub-hosted `windows-2022` VMs. A hardware Direct3D device may be unavailable there, so device creation must fall back to WARP, or startup and the required snapshot fail in CI while working on every developer machine.
- **Windows 10 / Windows Server 2022 Fallback:** Hosted `package-test` runs on `windows-2022` (Windows Server 2022, build 20348, which predates Windows 11) and [msix/AppxManifest.xml](../msix/AppxManifest.xml) sets `MinVersion="10.0.17763.0"`. Windows 11-only DWM attributes (`DWMWA_WINDOW_CORNER_PREFERENCE`, build 22000+; `DWMWA_SYSTEMBACKDROP_TYPE` for Mica, build 22621+) must be best-effort with a clean solid-color fallback. `DWMWA_USE_IMMERSIVE_DARK_MODE` is documented only from build 19041, so on 17763–18362 the title bar stays light unless `MinVersion` is raised.
- **Store Manifest ([msix/AppxManifest.xml](../msix/AppxManifest.xml)):** Unchanged in Phase 1. In Phase 2 (`windows-reactor`), add the Windows App Runtime `PackageDependency` for framework-dependent Store distribution.
- **Release Config & Store Listing ([msix/release-config.json](../msix/release-config.json)):** Update `storeVersion`, `releaseNotes`, and `rustVersion` (if bumped) before publishing, keeping `packageFormat: "msixbundle"`. Refresh public Store listing screenshots and [contrac.png](../contrac.png) after the UI overhaul so users see the updated interface.
- **Validation:** Keep `cargo test --locked --target x86_64-pc-windows-msvc` green throughout, plus release build, `msix/package.ps1` x64 packaging, interactive testing (DPI scaling, light/dark mode, tray/minimize, registry reload), and `msix/smoke.ps1`.

## 8. Proposed Phase 1 Execution Plan

1. **Step 1 — Core Extraction & `windows` Crate Migration:**
   - Extract `src/engine.rs` and `src/chart_model.rs` from [src/main.rs](../src/main.rs) and [src/graph.rs](../src/graph.rs) with unit tests.
   - Move the app-level registry test in [src/main.rs](../src/main.rs) off the `nwg`-derived `App` so it survives Step 3.
   - Replace `winapi 0.3.9` calls in [src/utils.rs](../src/utils.rs) with the official `windows` crate.
   - Leave the manifest's DPI declaration for Step 3: declaring `PerMonitorV2` while the `nwg` layout is still in place changes how the current fixed-pixel UI scales.
2. **Step 2 — Direct2D Chart & KPI Renderer:**
   - Implement `src/chart_d2d.rs` rendering the KPI strip and latency chart (axes, gridlines, range bars, red outage spans, hover tooltip, light/dark palette) decoupled from window creation.
3. **Step 3 — Win32 + DWM Shell & Tray Replacement:**
   - Implement `src/ui_win32.rs` and `src/tray.rs`, remove `native-windows-gui`, `native-windows-derive`, and `winapi` from [Cargo.toml](../Cargo.toml). `winping` still pulls in `winapi_forked_icmpapi`, so the lockfile is not `winapi`-free unless the pinger is also moved to `IcmpSendEcho` through `windows`.
   - Update [embed_resources.exe.manifest](../embed_resources.exe.manifest) (`PerMonitorV2`, real identity and description), [msix/smoke.ps1](../msix/smoke.ps1), the DLL allowlist after its review, and the repository shape and engineering rules in [AGENTS.md](../AGENTS.md) and [notes.md](../notes.md).
   - Validate with `cargo test --locked --target x86_64-pc-windows-msvc`, `cargo build --locked --release --target x86_64-pc-windows-msvc`, `cargo audit` (dependency change), `msix/package.ps1 -Architecture x64`, interactive verification, and `msix/smoke.ps1`.
4. **Step 4 — Revisit `windows-reactor` (Phase 2, Later):**
   - Once `windows-reactor` + `windows-canvas` leaves preview, evaluate swapping `src/ui_win32.rs` for `src/ui_reactor.rs` and adding the Store `PackageDependency`, against the criteria in section 5.

## 9. Open Questions and Risks

These need a decision or a measurement before Step 2 starts.

1. **No measured baseline.** Record the current release `.exe` size, MSIX size, and idle working set, then set a budget for Phase 1. Every size and RAM figure in section 4 is an estimate, and "smaller is better" cannot be checked without one.
2. **Sample retention.** Bounding the sample buffer changes two outputs that today are built from the full history: the exported samples file and the timeout log, which is rewritten from all samples every five minutes. Decide the retention window and whether the timeout log becomes append-only.
3. **Where "Export Samples" writes.** Today it writes to the working directory. Moving it to Documents alongside the timeout log is a behavior change, and "Open Logs Folder" only makes sense once both files live in one place.
4. **Dark mode for standard controls.** Win32 has no documented dark theme for `Edit` and `Button`. The choices are undocumented `uxtheme` behavior (which priority 4 argues against), owner-drawing those controls, or shipping dark mode for the title bar and chart only. This decides how thin `ui_win32.rs` really is.
5. **Accessibility of drawn content.** A Direct2D KPI header and chart expose nothing to screen readers unless the app implements a UI Automation provider. Keeping the KPI values in real static controls costs some visual polish but keeps them readable by assistive technology and by `smoke.ps1`. The Store listing's accessibility-tested declaration was removed for `1.8.2.0`; this choice determines whether it can return.
6. **Device loss.** A tray app that runs for weeks sees sleep, RDP sessions, and driver updates. The renderer must handle `D2DERR_RECREATE_TARGET` by rebuilding device resources, and the tray icon must be re-added on `TaskbarCreated` after Explorer restarts.
7. **Scope of the first release.** Step 3 replaces the whole window in one change. Consider shipping Step 1 (extraction, bounded buffer, export fix) as its own release first, since it is testable without any UI change and lowers the risk of the UI release.

### Decisions recorded 2026-12-09

The developer decided items 1 to 5 and 7. Item 6 is a requirement for Step 2 and needs no decision.

| Item | Decision |
|------|----------|
| 1. Baseline | Measured before Step 1: release `.exe` 680,960 bytes, `1.8.3.0` MSIX 338,079 bytes, idle working set about 19 MB (private about 3 MB) after 25 seconds. After Step 1: `.exe` 690,688 bytes, memory unchanged within noise. The Phase 1 budget is still to be set. |
| 2. Sample retention | Keep 24 hours of samples in memory. The timeout log becomes append-only so no outage history is lost. |
| 3. Export location | "Export Samples" writes to Documents beside the timeout log. |
| 4. Dark mode | For now, dark title bar and chart only; standard controls stay light. No undocumented theme calls. |
| 5. Accessibility | The headline numbers stay real text controls, readable by screen readers and `smoke.ps1`. |
| 7. Release scope | Ship the core changes (Step 1, bounded buffer, export fix) as their own release before any visible UI change. |

---
title: Contrac Agent Guide
description: Repository-specific guidance for maintaining and releasing Contrac
---

## Start here

If `.local/AGENTS.md` exists in this checkout, read it before anything else; it holds local, machine-specific guidance and is never committed.

Read the smallest set of files that controls the work before editing:

| When working on | Read first |
|-----------------|------------|
| Rust code or application behavior | `Cargo.toml`, the affected file in `src/`, and its callers or tests |
| Windows UI modernization | `docs/2026-12-09-windows-ui-modernization.md` and `src/` |
| Build, packaging, or release work | `BUILDING.md` and the affected script in `msix/` |
| Release readiness or promotion | `BUILDING.md` and `.github/workflows/store-release.yml` |
| CI behavior | The applicable workflow in `.github/workflows/` and the script it invokes |

`BUILDING.md` is the canonical build, test, packaging, and publishing guide. Keep it current when those workflows change.

## Repository shape

* `src/main.rs` — entry point, panic hook, module wiring
* `src/engine.rs` — UI-free core: probe threads, outage rule, compact sample storage, statistics, logs
* `src/chart_model.rs` — UI-free chart maths: time buckets, scales, ticks, tooltip text
* `src/chart_d2d.rs` — draws the chart through a software Direct2D DC render target
* `src/ui_win32.rs` — the window, settings panel, message loop and timer
* `src/ui_layout.rs`, `src/ui_theme.rs`, `src/ui_locale.rs` — pure layout, light and dark colours, Windows-locale time and date text
* `src/tray.rs` — tray icon (normal and offline, light and dark taskbar) and notifications
* `src/startup.rs` — Start with Windows (`StartupTask` when packaged, `HKCU` Run key when unpackaged)
* `src/settings.rs` — registry persistence: chart scale, time range, probe addresses, log folder, start-in-tray, window placement, and reset-all
* `src/stats.rs` — per-bucket statistics; `src/utils.rs` — Win32 and time helpers
* `build.rs` — embeds Windows resources from `embed_resources.rc`
* `msix/` — packaging, DLL allowlist, smoke-test, signing, and promotion scripts
* `.github/workflows/` — supported CI and release preparation paths

## Engineering rules

* Validate on Windows with the MSVC toolchain (`x86_64-pc-windows-msvc`); Linux builds do not replace native Windows checks. Do not restore `i686-pc-windows-msvc` unless requested, and avoid assumptions that block a later ARM64 port.
* The app is Rust 2024 written directly against Win32 through the `windows` crate, with no UI framework (`unsafe_op_in_unsafe_fn = "deny"` and `clippy::undocumented_unsafe_blocks = "deny"`). Keep it that way unless the task explicitly calls for a broader change.
* Use `--locked` dependency resolution for validation and release work; keep `Cargo.lock` changes deliberate and auditable.
* Keep the Cargo package version and four-part Store package version distinct unless a release explicitly synchronizes them.
* Preserve the embedded manifest, icon, static CRT behavior, and reviewed system DLL allowlist (`msix/package.ps1`). Any new DLL import requires a deployment review.
* Maintain existing behavior for registry settings, tray operation, ping cadence, the outage rule, and the defaults (four probe addresses, logs in Documents) unless requested otherwise. The log file formats are a user-facing contract.
* Never hand-edit `target/`, treat generated MSIX/checksum/screenshot/evidence outputs as source, or commit credentials, PFX files, tokens, or machine-specific paths.
* Preserve unrelated working-tree changes. Reversible commits and pushes to non-`main` feature branches and opening unmerged pull requests are allowed after review; changing `main` (by merge or direct push) requires explicit maintainer approval after review and green CI, while publishing, signing, installing, or submitting a release require direct developer confirmation in the active session.

## Validation

Run the cheapest check that can disprove the change first, then scale with impact:

```powershell
cargo test --locked --target x86_64-pc-windows-msvc
cargo build --locked --release --target x86_64-pc-windows-msvc
```

| Change | Additional validation |
|--------|-----------------------|
| Formatting-only Rust change | `cargo fmt --check` |
| Dependency change | `cargo audit` (version documented in `BUILDING.md`) |
| UI, startup, tray, or Win32 behavior | Run `msix/smoke.ps1` with `-HiddenDesktop` (it cannot take keyboard focus); run interactively for anything it does not cover |
| Registry persistence | Exercise save, restart, and reload as a standard user |
| Packaging or imported DLLs | Build x64 release, then run `msix/package.ps1` for x64 |
| Release preparation | Run `msix/prepare-release.ps1` from a clean, reviewed commit |

State which checks ran and which native, interactive, or clean-machine checks remain unavailable. Do not claim GUI or MSIX behavior from compilation alone.

## Change discipline

Read before writing, keep diffs focused, and update nearby tests or docs when behavior changes. Fix root causes without broad refactors; do not weaken checks to obtain a passing result (an explicit developer-directed policy change is recorded as `skipped`, never `passed`). Comment only non-obvious Win32, threading, packaging, or safety constraints.
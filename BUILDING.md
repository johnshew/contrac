# Building and Releasing Connection Tracker

This guide covers local Windows builds, validation, MSIX packaging, and the
GitHub Actions Microsoft Store release pipeline.

## Prerequisites

- Windows 10/11 x64
- Rust toolchain (pinned in `msix/release-config.json`, currently `1.100.1`) with the `x86_64-pc-windows-msvc` target and MSVC build tools
- Windows 10/11 SDK (`MakeAppx.exe`, `SignTool.exe`, and `dumpbin.exe`) for packaging
- `cargo-audit` `0.22.2` for dependency auditing:

```powershell
cargo install cargo-audit --version 0.22.2 --locked
```

## Local Build, Test, and Audit

All validation and release builds use `--locked` so `Cargo.lock` changes remain
deliberate and auditable:

```powershell
cargo test --locked --target x86_64-pc-windows-msvc
cargo build --locked --release --target x86_64-pc-windows-msvc
cargo fmt --check
cargo audit
```

## CI Triggers

- **Windows:** Pull requests and pushes to `main` or `master` skip the build
  when changes are limited to Markdown, Dependabot config, or the audit and
  leak-check workflows. `v*` tags and manual runs still build.
- **RustSec:** Pull requests and pushes to `main` or `master` run the audit
  only for changes to `Cargo.toml`, `Cargo.lock`, or the audit workflow.
  `v*` tags and manual runs still audit; there is no scheduled run.
- **Leak check:** Runs on pull requests and pushes to `main`. Fork PRs use the
  built-in host marker only; trusted events also require private patterns.
- **Dependabot:** Opens grouped version updates monthly, one group per ecosystem.

Windows and RustSec cancel superseded runs of the same workflow, event, and ref.

## Packaging and Smoke Testing

`msix/package.ps1` packages an already-built x64 release executable into an
unsigned `.msix` under `target/`. It does not build, test, sign, or publish:

```powershell
.\msix\package.ps1 -Architecture x64 -Version 2.1.0.0
```

The packaging script enforces two binary invariants:

- **Static CRT** — the executable links the C runtime statically (`+crt-static`).
- **Reviewed DLL allowlist** — `dumpbin /dependents` must list only the in-box
  Windows system DLLs allowlisted in `msix/package.ps1`. Any new DLL import
  requires an explicit deployment review before updating the allowlist.

Run the native UI smoke test against the release executable in an interactive
Windows desktop session (or on a hidden desktop so it never takes keyboard
focus):

```powershell
pwsh -NoProfile -File .\msix\smoke.ps1 -Architecture x64
powershell -MTA -NoProfile -File .\msix\smoke.ps1 -Architecture x64 -HiddenDesktop
```

`msix/smoke.ps1` verifies non-activating launch, expected controls, the messages
list's startup rows and tab stop, the Settings round-trip, non-blank chart capture,
and clean `WM_CLOSE` exit. It hides the list through the **Messages** command
and restores it through **Show messages** in Settings. It does not open the `...`
popup; verify the visible checkmark and mouse or keyboard selection interactively.
For unpackaged runs it also checks the `ShowMessages` registry writes and
restores the original value or absence on cleanup.

## Versioning

Contrac maintains two distinct version numbers:

- **Cargo version** in `Cargo.toml` (semver, e.g., `2.0.0`), reported when
  running unpackaged.
- **Four-part Store package version** in `msix/release-config.json` (e.g.,
  `2.0.0.0`, final component always `0`), used by `AppxManifest.xml` and the
  Store release workflow.

Once a Windows 10/11 app has shipped to the Store as an `.msixbundle`, later
submissions must continue using the `.msixbundle` format (`msix/bundle.ps1`
wraps the verified unsigned x64 `.msix` without rebuilding or signing it).

## Store Release Pipeline

Releases are automated from `main` via `.github/workflows/store-release.yml`
using manual `workflow_dispatch`:

```powershell
gh workflow run store-release.yml --ref main -f operation=preflight
gh workflow run store-release.yml --ref main -f operation=publish
gh workflow run store-release.yml --ref main -f operation=status
gh workflow run store-release.yml --ref main -f operation=resume
```

### Operations

- **`preflight`** — read-only validation of `msix/release-config.json`, Store
  OIDC access, SDK/MSVC tools, GitHub tag availability, unresolved deployments,
  Store baseline, and in-memory test-signing certificate checks.
- **`publish`** — runs `preflight` + `signing-preflight`, builds/tests/audits
  and packages once via `prepare-release.yml`, publishes an immutable GitHub
  prerelease (`store-v<Version>`), downloads and signs a copy for hosted
  install and smoke testing via `test-release.yml`, and submits the original
  unsigned `.msixbundle` to Partner Center
  via `msix/store-cli-release.ps1`.
- **`status`** — checks the recorded submission ID and finalizes the GitHub
  prerelease (`isPrerelease: false`) only after Partner Center reports
  `Published`. Dispatch `status` manually after submission; it never rebuilds
  or repeats an upload.
- **`resume`** — reruns hosted signing and smoke tests against the already
  published immutable GitHub Release assets and resumes Store submission without
  rebuilding. Always run `status` first after an interruption.

A manual, prepare-only run retains just the seven unsigned candidate and
provenance files as a workflow artifact for one day. The publish path does not
upload a candidate workflow artifact.

Signing and installation run in separate steps on one hosted `test-signing`
runner. Both smoke attempts must produce a fresh, non-empty snapshot matching
its evidence hash. The final SHA-256 passes to the Store job as `snapshot_hash`
and is recorded as `snapshotHash` on a new deployment. Resume requires a fresh
hash, not a match to the original capture; status requires no snapshot evidence.
Signed packages, screenshots, and smoke evidence are not retained as workflow
artifacts.

### Portable Download and Store Promotion

`msix/prepare-release.ps1` builds the x64 release executable once.
`msix/package.ps1` stages that same executable byte for byte in the unsigned
`.msix`, which is wrapped in an unsigned `.msixbundle` for the Store.
Preparation also copies the executable byte for byte to
`Contrac_<StoreVersion>_x64.exe` and records its SHA-256 alongside the other
candidate assets in `SHA256SUMS.txt`.

`msix/publish-release.ps1` validates the candidate and uploads those exact
files to the GitHub prerelease. Hosted install testing signs only a copy of
the package; the original unsigned bundle is submitted to the Store. When
`status` finalizes the GitHub Release, it marks it as latest without rewriting
the notes or replacing the portable executable, checksum manifest, or packages.

From the download folder, compute the portable executable's SHA-256 (replace
the example filename with the one you downloaded):

```powershell
Get-FileHash -Algorithm SHA256 -LiteralPath 'Contrac_2.1.0.0_x64.exe'
```

Compare the hash with the matching entry in `SHA256SUMS.txt`. This checks
integrity against the release manifest, not publisher identity.

### Environments, OIDC, and Test-Certificate Rotation

- **`store` environment** (restricted to `main`):
  - Variables: `STORE_TENANT_ID`, `STORE_CLIENT_ID`, `STORE_SELLER_ID`.
  - Authentication: Entra workload identity federation trusting GitHub OIDC
    subject `repo:johnshew/contrac:environment:store` (audience
    `api://AzureADTokenExchange`). No long-lived Store client secrets or local
    certificates are stored in GitHub.
- **`test-signing` environment**:
  - Secrets: `TEST_SIGNING_PFX_BASE64`, `TEST_SIGNING_PASSWORD`.
  - Variable: `TEST_SIGNING_THUMBPRINT`.
  - Test certificates are short-lived and not timestamped. Rotate before expiry
    by generating a new code-signing test PFX, updating the two secrets and
    thumbprint variable, and verifying with `operation=preflight`. Never treat
    a test certificate as a production trust requirement.

## Release Invariants and Safety Rules

- **Build once; never rebuild between gates.** Promotion order is local checks
  → immutable GitHub Release → hosted install and smoke test of those exact
  downloaded assets → Store submission of the original unsigned bundle.
- **Exact submission targeting.** `msix/store-cli-release.ps1` records the
  submission ID created via the Store API and targets that exact ID for updates,
  commit, and status checks. Uncertain creation, upload, or commit stops for
  inspection rather than deleting a draft or replacing release assets.
- **No secret or SAS leakage.** Never print or upload raw Store CLI output,
  submission JSON (which may contain SAS URLs), PFX files, passwords, or tokens.
- **Redacted Store diagnostics.** Store jobs register identifier masks before
  the publisher action. Release logs and summaries use operation labels, safe
  diagnostic codes, and GitHub deployment references rather than Store
  submission IDs or request URLs. Runtime masking is not retroactive and
  does not make repository variables private. On a public repository, GitHub
  deployment payloads and status metadata can still expose the Store baseline
  ID and the Partner Center submission link; the state machine uses both.
- **Human boundaries.** Account configuration, Partner Center legal acceptance,
  and MFA remain human actions. Recorded skipped checks must be labeled
  `skipped`, never `passed`.
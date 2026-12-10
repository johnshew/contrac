[CmdletBinding()]
param(
    [ValidatePattern('\A[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}\.0\z')]
    [string]$Version
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (-not $Version) { throw 'Missing Version. Supply the Store version; no confirmation is requested.' }
$packageVersion = [version]$Version
if ($packageVersion.Major -lt 1 -or $packageVersion.Major -gt 65535 -or
    $packageVersion.Minor -gt 65535 -or $packageVersion.Build -gt 65535) {
    throw 'Store version components must be at most 65535 and major must be nonzero.'
}
$repoRoot = Split-Path -Parent $PSScriptRoot
$cargo = Get-Command cargo.exe -ErrorAction SilentlyContinue
if (-not $cargo) { $cargo = Get-Command (Join-Path $env:USERPROFILE '.cargo/bin/cargo.exe') -ErrorAction Stop }
$rustc = Join-Path (Split-Path -Parent $cargo.Source) 'rustc.exe'
Push-Location $repoRoot
try {
    $commit = git rev-parse HEAD
    if ($LASTEXITCODE -ne 0) { throw 'Cannot resolve the source commit.' }
    $status = @(git status --porcelain --untracked-files=all)
    if ($LASTEXITCODE -ne 0) { throw 'Cannot check source cleanliness.' }
    if ($status.Count) { throw 'Commit the candidate changes before preparing release assets.' }
    $toolchain = & $rustc -Vv
    if ($LASTEXITCODE -ne 0) { throw 'Cannot record the Rust toolchain.' }
    & $cargo.Source audit --version
    if ($LASTEXITCODE -ne 0) { throw 'Install the documented cargo-audit version before preparing release assets.' }
    & $cargo.Source audit
    if ($LASTEXITCODE -ne 0) { throw 'Dependency audit failed.' }

    $outputDirectory = Join-Path $repoRoot "target/releases/$Version/$([guid]::NewGuid())"
    New-Item -ItemType Directory -Path $outputDirectory -Force | Out-Null
    $targets = @{ x64 = 'x86_64-pc-windows-msvc' }
    foreach ($architecture in @('x64')) {
        $target = $targets[$architecture]
        & $cargo.Source test --locked --target $target
        if ($LASTEXITCODE -ne 0) { throw "Tests failed for $architecture." }
        & $cargo.Source build --locked --release --target $target
        if ($LASTEXITCODE -ne 0) { throw "Release build failed for $architecture." }
        & (Join-Path $PSScriptRoot 'package.ps1') -Architecture $architecture -Version $Version
        Copy-Item -LiteralPath "target/msix/Contrac_${Version}_${architecture}.msix" -Destination $outputDirectory
        Copy-Item -LiteralPath "target/msix/dependencies-$architecture.json" -Destination $outputDirectory
        Copy-Item -LiteralPath "target/$target/release/contrac.exe" -Destination (Join-Path $outputDirectory "Contrac_${Version}_${architecture}.exe")
    }
    $packagePath = Join-Path $outputDirectory "Contrac_${Version}_x64.msix"
    $bundle = & (Join-Path $PSScriptRoot 'bundle.ps1') -PackagePath $packagePath -PackageSha256 (Get-FileHash -LiteralPath $packagePath -Algorithm SHA256).Hash -Version $Version | ConvertFrom-Json
    Copy-Item -LiteralPath $bundle.Path -Destination $outputDirectory
    $currentCommit = git rev-parse HEAD
    if ($LASTEXITCODE -ne 0) { throw 'Cannot recheck the source commit.' }
    $status = @(git status --porcelain --untracked-files=all)
    if ($LASTEXITCODE -ne 0 -or $status.Count -or $currentCommit -ne $commit) {
        throw 'Source changed during preparation. Discard this candidate and repeat.'
    }
    $metadataText = & $cargo.Source metadata --locked --no-deps --format-version 1
    if ($LASTEXITCODE -ne 0) { throw 'Cannot read Cargo package metadata.' }
    $metadata = $metadataText | ConvertFrom-Json
    $application = @($metadata.packages | Where-Object { $_.name -eq 'contrac' })
    if ($application.Count -ne 1) { throw 'Cannot identify the application package.' }
    $assets = @(Get-ChildItem -LiteralPath $outputDirectory -File | Sort-Object Name | ForEach-Object {
        [ordered]@{ name = $_.Name; sha256 = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash; bytes = $_.Length }
    })
    [ordered]@{
        schemaVersion = 2
        sourceCommit = $commit
        storeVersion = $Version
        cargoVersion = $application[0].version
        lockfileSha256 = (Get-FileHash Cargo.lock -Algorithm SHA256).Hash
        rustc = $toolchain -join "`n"
        preparedAt = [DateTimeOffset]::Now.ToString('o')
        automatedChecks = @('locked x64 tests', 'locked release builds', 'RustSec audit', 'DLL import gate', 'MakeAppx validation')
        promotionStatus = 'automated-checks-passed'
        pendingGates = @('GitHub publication', 'verify downloaded artifacts', 'snapshot presence', 'Store submission and certification')
        assets = $assets
    } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $outputDirectory 'release.json') -Encoding utf8
    Get-ChildItem -LiteralPath $outputDirectory -File | Sort-Object Name | ForEach-Object {
        '{0}  {1}' -f (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash, $_.Name
    } | Set-Content -LiteralPath (Join-Path $outputDirectory 'SHA256SUMS.txt') -Encoding ascii
    [ordered]@{
        schemaVersion = 2
        sourceCommit = $commit
        storeVersion = $Version
        releaseSha256 = (Get-FileHash -LiteralPath (Join-Path $outputDirectory 'release.json') -Algorithm SHA256).Hash
        automatedValidation = [ordered]@{
            status = 'passed'
            architecture = 'x64'
            executableSha256 = (Get-FileHash -LiteralPath (Join-Path $outputDirectory "Contrac_${Version}_x64.exe") -Algorithm SHA256).Hash
        }
    } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $outputDirectory 'local-approval.json') -Encoding utf8
    Write-Host "Prepared candidate assets: $outputDirectory"
    Write-Host 'Automated checks passed and provenance recorded. Not published; publication requires a developer request, not another approval record.'
} finally {
    Pop-Location
}
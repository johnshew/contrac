[CmdletBinding()]
param(
    [ValidateSet('Preflight', 'Sign', 'Test')]
    [string]$Phase,
    [string]$Version,
    [ValidateSet('x64')]
    [string]$Architecture
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (-not $Phase) { throw 'Missing Phase. Choose Preflight, Sign or Test; no confirmation is requested.' }
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'This command changes test trust/installation and is restricted to disposable GitHub-hosted runners.'
}
$repoRoot = Split-Path -Parent $PSScriptRoot
. (Join-Path $PSScriptRoot 'store-release-assets.ps1')
if ($Phase -eq 'Preflight') {
    $failures = [Collections.Generic.List[string]]::new()
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
        $failures.Add('Hosted package tests require administrator privileges for temporary machine trust; no elevation will be attempted.')
    }
    if (-not [Environment]::UserInteractive) { $failures.Add('Hosted package smoke tests require an interactive desktop session.') }
    $credentialsPresent = $true
    foreach ($name in @('TEST_SIGNING_PFX_BASE64', 'TEST_SIGNING_PASSWORD', 'TEST_SIGNING_THUMBPRINT')) {
        if (-not [Environment]::GetEnvironmentVariable($name)) { $failures.Add("Missing signing configuration: $name"); $credentialsPresent = $false }
    }
    if ($credentialsPresent) {
        $certificate = $null
        try {
            $certificate = [Security.Cryptography.X509Certificates.X509Certificate2]::new(
                [Convert]::FromBase64String($env:TEST_SIGNING_PFX_BASE64), $env:TEST_SIGNING_PASSWORD,
                [Security.Cryptography.X509Certificates.X509KeyStorageFlags]::EphemeralKeySet)
            [xml]$manifest = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'AppxManifest.xml') -Raw
            if ($certificate.Thumbprint -ine $env:TEST_SIGNING_THUMBPRINT) { $failures.Add('Test signing thumbprint mismatch.') }
            if ($certificate.Subject -cne $manifest.Package.Identity.Publisher) { $failures.Add('Test signing publisher mismatch.') }
            if (-not $certificate.HasPrivateKey) { $failures.Add('Test signing certificate has no private key.') }
            $usages = @($certificate.Extensions |
                Where-Object { $_ -is [Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension] } |
                ForEach-Object { $_.EnhancedKeyUsages } | ForEach-Object { $_.Value })
            if ('1.3.6.1.5.5.7.3.3' -notin $usages) { $failures.Add('Test signing certificate lacks the code-signing enhanced key usage.') }
            if ($certificate.NotBefore.ToUniversalTime() -gt [datetime]::UtcNow -or $certificate.NotAfter.ToUniversalTime() -le [datetime]::UtcNow) { $failures.Add('Test signing certificate is expired or not yet valid.') }
        } catch { $failures.Add('Cannot open test signing PFX with the configured password; credential details withheld.') }
        finally { if ($certificate) { $certificate.Dispose() } }
    }
    $env:TEST_SIGNING_PFX_BASE64 = $null
    $env:TEST_SIGNING_PASSWORD = $null
    if ($failures.Count) {
        if ($env:GITHUB_STEP_SUMMARY) { foreach ($failure in $failures) { ('- ' + $failure) >> $env:GITHUB_STEP_SUMMARY } }
        throw ("Signing prerequisites failed before preparation:`n" + ($failures -join "`n"))
    }
    Write-Host 'Signing prerequisites passed; no certificate import, package installation or publication performed.'
    return
}
if ($Version -notmatch '\A[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}\.0\z') { throw 'Invalid Store version.' }
if ($Phase -eq 'Sign') {
    & pwsh -NoLogo -NoProfile -NonInteractive -File $PSCommandPath -Phase Preflight
    if ($LASTEXITCODE -ne 0) { throw 'Signing prerequisites failed; no assets downloaded or signing key imported.' }
    $directory = Join-Path $repoRoot "target/downloads/store-v$Version"
    $null = Get-StoreReleaseAssets -Version $Version -EvidenceDirectory $directory
    $approvalPath = Join-Path $directory 'local-approval.json'
    if (-not $env:TEST_SIGNING_PFX_BASE64 -or -not $env:TEST_SIGNING_PASSWORD -or
        $env:TEST_SIGNING_THUMBPRINT -notmatch '\A[0-9A-Fa-f]{40}\z') { throw 'Test signing secrets/identity are not configured.' }
    $pfxPath = Join-Path $env:RUNNER_TEMP "test-signing-$([guid]::NewGuid()).pfx"
    $certificate = $null
    try {
        [IO.File]::WriteAllBytes($pfxPath, [Convert]::FromBase64String($env:TEST_SIGNING_PFX_BASE64))
        $password = ConvertTo-SecureString $env:TEST_SIGNING_PASSWORD -AsPlainText -Force
        $certificate = Import-PfxCertificate -FilePath $pfxPath -Password $password -CertStoreLocation Cert:\CurrentUser\My
        if (@($certificate).Count -ne 1 -or $certificate.Thumbprint -ne $env:TEST_SIGNING_THUMBPRINT) { throw 'Unexpected signing certificate.' }
        $env:TEST_SIGNING_PFX_BASE64 = $null
        $env:TEST_SIGNING_PASSWORD = $null
        & (Join-Path $PSScriptRoot 'sign-local-test.ps1') -CandidateDirectory $directory -ApprovalFile $approvalPath -CertificateThumbprint $certificate.Thumbprint
    } finally {
        if (Test-Path -LiteralPath $pfxPath) { Remove-Item -LiteralPath $pfxPath -Force }
        if ($certificate) {
            foreach ($imported in @($certificate)) { Remove-Item -LiteralPath "Cert:\CurrentUser\My\$($imported.Thumbprint)" -DeleteKey -Force }
        }
        $env:TEST_SIGNING_PFX_BASE64 = $null
        $env:TEST_SIGNING_PASSWORD = $null
    }
    return
}

if (-not $Architecture) { throw 'Test phase requires Architecture.' }
if (-not $env:GITHUB_OUTPUT) { throw 'Test phase requires GITHUB_OUTPUT for the verified snapshot hash.' }
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Hosted package tests require administrator privileges before trust or installation; no elevation will be attempted.'
}
if (-not [Environment]::UserInteractive) { throw 'Hosted package smoke tests require an interactive desktop session.' }
$evidenceFile = @(Get-ChildItem -LiteralPath (Join-Path $repoRoot "target/local-test/$Version") -Filter signing.json -Recurse -File)
if ($evidenceFile.Count -ne 1) { throw 'Expected one signing evidence file.' }
$directory = $evidenceFile[0].DirectoryName
$evidence = Get-Content -LiteralPath $evidenceFile[0].FullName -Raw | ConvertFrom-Json
if ($evidence.storeVersion -cne $Version) { throw 'Signing evidence Store version mismatch.' }
$certificatePath = Join-Path $directory 'Contrac-local-test.cer'
if ((Get-FileHash -LiteralPath $certificatePath).Hash -ne $evidence.certificateSha256) { throw 'Public certificate hash mismatch.' }
$publicCertificate = [Security.Cryptography.X509Certificates.X509Certificate2]::new($certificatePath)
if ($publicCertificate.Thumbprint -ne $env:TEST_SIGNING_THUMBPRINT -or
    $publicCertificate.Thumbprint -ne $evidence.certificateThumbprint) { throw 'Unapproved test certificate.' }
$packageEvidence = @($evidence.packages | Where-Object { $_.architecture -eq $Architecture })
if ($packageEvidence.Count -ne 1) { throw 'Missing architecture evidence.' }
$name = "Contrac_$($evidence.storeVersion)_$Architecture.msix"
if ($packageEvidence[0].file -ne $name) { throw 'Unexpected signed package filename.' }
$packagePath = Join-Path $directory $name
if ((Get-FileHash -LiteralPath $packagePath).Hash -ne $packageEvidence[0].signedSha256) { throw 'Signed package hash mismatch.' }
Import-Module Appx -UseWindowsPowerShell
if (Get-AppxPackage -Name 16459Vivitap.Contrac) { throw 'Runner already has Contrac; refusing to replace it.' }
$installed = $null
$trusted = $null
$signTool = $evidence.signTool
if (-not (Test-Path -LiteralPath $signTool)) { throw 'Matching SDK SignTool is unavailable; no trust or installation changes performed.' }
$originals = Get-StoreReleaseAssets -Version $evidence.storeVersion -EvidenceDirectory (Join-Path $repoRoot "target/downloads/store-v$($evidence.storeVersion)")
if ($evidence.sourceCommit -cne $originals.SourceCommit) { throw 'Signing candidate source differs from published provenance.' }
if ($packageEvidence[0].originalSha256 -ine (Get-FileHash -LiteralPath (Join-Path $originals.Directory $name)).Hash) {
    throw 'Signing candidate package differs from the published original.'
}
try {
    $trusted = Import-Certificate -FilePath $certificatePath -CertStoreLocation Cert:\LocalMachine\TrustedPeople
    & $signTool verify /pa /v $packagePath
    if ($LASTEXITCODE -ne 0) { throw 'Signed package trust/integrity verification failed.' }
    Add-AppxPackage -Path $packagePath
    $installed = Get-AppxPackage -Name 16459Vivitap.Contrac
    if (-not $installed -or $installed.Version -ne $evidence.storeVersion -or
        [string]$installed.Architecture -ne $Architecture -or [string]$installed.Status -ne 'Ok') { throw 'Installed package identity/status mismatch.' }
    $executable = Join-Path $installed.InstallLocation 'contrac.exe'
    if ((Get-FileHash -LiteralPath $executable).Hash -ne (Get-FileHash -LiteralPath (Join-Path $originals.Directory "Contrac_$($evidence.storeVersion)_x64.exe")).Hash) {
        throw 'Installed EXE differs from the published EXE.'
    }
    $smokeRoot = Join-Path $repoRoot "target/smoke/$Architecture"
    foreach ($attempt in 1..2) {
        $previousDirectories = @(if (Test-Path -LiteralPath $smokeRoot) {
            Get-ChildItem -LiteralPath $smokeRoot -Directory | ForEach-Object Name
        })
        $versionArguments = @()
        if ([version]$evidence.storeVersion -ge [version]'1.8.3.0') { $versionArguments = @('-ExpectedReleaseVersion', $evidence.storeVersion) }
        & pwsh -NoProfile -NonInteractive -File (Join-Path $PSScriptRoot 'smoke.ps1') -Architecture $Architecture -ExecutablePath $executable -ApplicationUserModelId "$($installed.PackageFamilyName)!contrac.exe" @versionArguments
        if ($LASTEXITCODE -ne 0) { throw "Installed smoke check $attempt failed." }
        $newDirectories = @(Get-ChildItem -LiteralPath $smokeRoot -Directory | Where-Object { $_.Name -notin $previousDirectories })
        if ($newDirectories.Count -ne 1) { throw "Smoke check $attempt did not produce exactly one fresh evidence directory." }
        $snapshot = Get-Item -LiteralPath (Join-Path $newDirectories[0].FullName 'window.png')
        if ($snapshot -isnot [IO.FileInfo] -or $snapshot.Length -le 0) { throw "Smoke check $attempt produced no non-empty snapshot." }
        $smokeEvidence = Get-Content -LiteralPath (Join-Path $newDirectories[0].FullName 'smoke.json') -Raw | ConvertFrom-Json
        $snapshotHash = (Get-FileHash -LiteralPath $snapshot.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($snapshotHash -cnotmatch '\A[0-9a-f]{64}\z' -or $snapshotHash -ine $smokeEvidence.screenshotSha256) {
            throw "Smoke check $attempt snapshot hash does not match its evidence."
        }
    }
    [ordered]@{
        sourceCommit = $evidence.sourceCommit
        architecture = $Architecture
        packageFullName = $installed.PackageFullName
        signedSha256 = $packageEvidence[0].signedSha256
        executableSha256 = (Get-FileHash -LiteralPath $executable).Hash
        runnerImage = $env:ImageOS
        osVersion = [Environment]::OSVersion.VersionString
        checkedAt = (Get-Date).ToString('o')
        checks = @('signed hash', 'certificate identity', 'SignTool trust/integrity', 'MSIX installation', 'registered identity', 'installed binary startup and restart smoke')
        notVerified = @('clean consumer Windows', 'Store upgrade', 'WACK', 'full interactive workflow', 'Store screenshots', 'Store submission')
    } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $directory "installed-$Architecture.json")
} finally {
    if ($installed) { Remove-AppxPackage -Package $installed.PackageFullName }
    if ($trusted) { Remove-Item -LiteralPath "Cert:\LocalMachine\TrustedPeople\$($trusted.Thumbprint)" -Force }
    $publicCertificate.Dispose()
}
"snapshot_hash=$snapshotHash" >> $env:GITHUB_OUTPUT
#Requires -Version 5.1
[CmdletBinding()]
param(
    [string]$CandidateDirectory,
    [string]$ApprovalFile
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (-not $CandidateDirectory) { throw 'Missing CandidateDirectory; supply the historical fixture path.' }
if (-not $ApprovalFile) { $ApprovalFile = Join-Path $CandidateDirectory 'local-approval.json' }
. (Join-Path $PSScriptRoot 'release-validation.ps1')

function Assert-Rejected([scriptblock]$Action, [string]$ExpectedMessage) {
    try { $null = & $Action }
    catch {
        if ($_.Exception.Message -like $ExpectedMessage) { return }
        throw
    }
    throw "Expected rejection: $ExpectedMessage"
}

$null = Test-ReleaseCandidate -CandidateDirectory $CandidateDirectory -ApprovalFile $ApprovalFile -RequireUnsigned -AllowLegacyDualArchitecture
Assert-Rejected { Test-ReleaseCandidate -CandidateDirectory $CandidateDirectory -ApprovalFile $ApprovalFile -RequireUnsigned } 'Unexpected or duplicate checksum entry.'
$temporary = Join-Path ([IO.Path]::GetTempPath()) ('contrac-release-validation-' + [guid]::NewGuid().ToString('N'))
$null = New-Item -ItemType Directory -Path $temporary
try {
    Copy-Item -Path (Join-Path $CandidateDirectory '*') -Destination $temporary
    $checksumPath = Join-Path $temporary 'SHA256SUMS.txt'
    $originalChecksums = Get-Content -LiteralPath $checksumPath
    Add-Content -LiteralPath $checksumPath -Value $originalChecksums[0] -Encoding ASCII
    Assert-Rejected { Test-ReleaseCandidate $temporary $ApprovalFile -RequireUnsigned -AllowLegacyDualArchitecture } 'Unexpected or duplicate checksum entry.'
    Set-Content -LiteralPath $checksumPath -Value @($originalChecksums | Where-Object { $_ -notmatch 'dependencies-x86.json$' }) -Encoding ASCII
    Assert-Rejected { Test-ReleaseCandidate $temporary $ApprovalFile -RequireUnsigned -AllowLegacyDualArchitecture } 'Incomplete checksum set.'
    Set-Content -LiteralPath $checksumPath -Value $originalChecksums -Encoding ASCII
    Add-Content -LiteralPath (Join-Path $temporary 'dependencies-x86.json') -Value 'tampered' -Encoding ASCII
    Assert-Rejected { Test-ReleaseCandidate $temporary $ApprovalFile -RequireUnsigned -AllowLegacyDualArchitecture } 'Checksum mismatch: dependencies-x86.json'

    $releasePath = Join-Path $temporary 'release.json'
    $release = Get-Content -LiteralPath $releasePath -Raw | ConvertFrom-Json
    $approval = Get-Content -LiteralPath $ApprovalFile -Raw | ConvertFrom-Json
    $originalSource = $release.sourceCommit
    $release.sourceCommit = '0000000000000000000000000000000000000000'
    $approval.sourceCommit = $release.sourceCommit
    $temporaryApproval = Join-Path $temporary 'test-approval.json'
    $release | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $releasePath -Encoding UTF8
    $approval | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $temporaryApproval -Encoding UTF8
    Assert-Rejected { Test-ReleaseCandidate $temporary $temporaryApproval -RequireUnsigned -AllowLegacyDualArchitecture } 'Legacy archive validation is restricted to the original 1.8.2.0 candidate.'

    $release.sourceCommit = $originalSource
    $release.assets = @($release.assets | Where-Object { $_.name -notmatch 'x86[.]' })
    $bundlePath = Join-Path $temporary "Contrac_$($release.storeVersion)_x64.msixbundle"
    if (-not (Test-Path -LiteralPath $bundlePath)) {
        $packagePath = Join-Path $temporary "Contrac_$($release.storeVersion)_x64.msix"
        $bundle = & (Join-Path $PSScriptRoot 'bundle.ps1') -PackagePath $packagePath -PackageSha256 (Get-FileHash -LiteralPath $packagePath).Hash -Version $release.storeVersion | ConvertFrom-Json
        Copy-Item -LiteralPath $bundle.Path -Destination $bundlePath
    }
    $release.schemaVersion = 2
    $release.assets += [pscustomobject]@{ name = [IO.Path]::GetFileName($bundlePath); sha256 = (Get-FileHash -LiteralPath $bundlePath).Hash; bytes = (Get-Item -LiteralPath $bundlePath).Length }
    $release | ConvertTo-Json -Depth 20 | Set-Content -LiteralPath $releasePath -Encoding UTF8
    $x64Checksums = @($originalChecksums | Where-Object { $_ -notmatch 'x86[.]' -and $_ -notmatch '  release.json$' })
    $x64Checksums += (Get-FileHash -LiteralPath $bundlePath).Hash + '  ' + [IO.Path]::GetFileName($bundlePath)
    $x64Checksums += (Get-FileHash -LiteralPath $releasePath -Algorithm SHA256).Hash.ToLowerInvariant() + '  release.json'
    Set-Content -LiteralPath $checksumPath -Value $x64Checksums -Encoding ASCII
    [ordered]@{
        schemaVersion = 2
        sourceCommit = $originalSource
        storeVersion = $release.storeVersion
        releaseSha256 = (Get-FileHash -LiteralPath $releasePath -Algorithm SHA256).Hash
        automatedValidation = [ordered]@{
            status = 'passed'
            architecture = 'x64'
            executableSha256 = $approval.localInteractiveTest.executableSha256
        }
    } | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $temporaryApproval -Encoding UTF8
    $null = Test-ReleaseCandidate $temporary $temporaryApproval -RequireUnsigned
    'Passed 7 release-validation checks: pinned legacy, strict default, duplicate, missing, tampered, wrong source, x64-only.'
} finally {
    Remove-Item -LiteralPath $temporary -Recurse -Force
}
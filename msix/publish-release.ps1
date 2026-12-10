[CmdletBinding()]
param(
    [string]$CandidateDirectory,
    [string]$ApprovalFile,
    [switch]$Publish
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (-not $CandidateDirectory) { throw 'Missing CandidateDirectory. Supply the prepared candidate path; no confirmation is requested.' }
$directory = (Resolve-Path -LiteralPath $CandidateDirectory).Path
if (-not $ApprovalFile) { $ApprovalFile = Join-Path $directory 'local-approval.json' }
$approvalPath = (Resolve-Path -LiteralPath $ApprovalFile).Path
. (Join-Path $PSScriptRoot 'release-validation.ps1')
$validated = Test-ReleaseCandidate -CandidateDirectory $directory -ApprovalFile $approvalPath
$release = $validated.Release
$expectedNames = $validated.ExpectedNames
$version = $release.storeVersion
$files = @($expectedNames + 'SHA256SUMS.txt' | ForEach-Object {
    [pscustomobject]@{ Name = $_; Path = Join-Path $directory $_ }
})
$files += [pscustomobject]@{ Name = 'local-approval.json'; Path = $approvalPath }
$tag = "store-v$version"
Write-Host "Verified candidate $version, source $($release.sourceCommit), tag $tag."
if (-not $Publish) { Write-Host 'Validation only. Add -Publish to create the GitHub prerelease.'; return }
if (-not $env:GH_TOKEN) { throw 'Supply GitHub release-write authentication through GH_TOKEN; never put credentials in arguments or files.' }
$headers = @{
    Authorization = "Bearer $env:GH_TOKEN"
    Accept = 'application/vnd.github+json'
    'X-GitHub-Api-Version' = '2022-11-28'
}
$api = 'https://api.github.com/repos/johnshew/contrac'
$existing = Invoke-WebRequest -Uri "$api/releases/tags/$tag" -Headers $headers -SkipHttpErrorCheck
if ($existing.StatusCode -ne 404) { throw 'Release already exists or cannot be checked. Inspect it; do not replace its assets.' }
$existingTag = Invoke-WebRequest -Uri "$api/git/ref/tags/$tag" -Headers $headers -SkipHttpErrorCheck
if ($existingTag.StatusCode -ne 404) { throw 'Tag already exists or cannot be checked. Inspect it before promotion.' }
$body = @"
Store release $version, built from $($release.sourceCommit).

The x64 target passed the existing automated tests, builds, audit and packaging checks. See release.json for preparation results and local-approval.json for hash-bound provenance. The historical filename does not imply a new human approval requirement.

This is a prerelease for the next gate: download, install and test these packages. The MSIX files are UNSIGNED Store-upload artifacts and cannot be installed directly. Test-sign copies with the correct publisher on approved isolated machines; do not rebuild or replace these assets. Standalone EXEs do not require MSIX signing.

Next: verify downloaded assets, retain a snapshot, and submit the same package to Microsoft Store. Earlier development direction authorizes checked-in privacy and listing changes; no repeated release sign-off is required. No Store submission is performed by this release.

SHA256SUMS.txt covers the original candidate assets and release.json. The separate approval file and all uploaded assets can also be checked against GitHub's SHA256 asset digests.
"@
$payload = @{ tag_name = $tag; target_commitish = $release.sourceCommit; name = "Contrac $version - installation test candidate"; body = $body; draft = $true; prerelease = $true; make_latest = 'false' } | ConvertTo-Json
$draft = Invoke-RestMethod -Method Post -Uri "$api/releases" -Headers $headers -ContentType 'application/json' -Body $payload
Write-Host "Created draft release $($draft.id). Failures leave it as a draft for inspection; do not blindly rerun."
foreach ($file in $files) {
    $localHash = (Get-FileHash -LiteralPath $file.Path -Algorithm SHA256).Hash.ToLowerInvariant()
    $uri = "https://uploads.github.com/repos/johnshew/contrac/releases/$($draft.id)/assets?name=$([uri]::EscapeDataString($file.Name))"
    $uploaded = Invoke-RestMethod -Method Post -Uri $uri -Headers $headers -ContentType 'application/octet-stream' -InFile $file.Path
    if ($uploaded.state -ne 'uploaded' -or $uploaded.size -ne (Get-Item -LiteralPath $file.Path).Length -or
        $uploaded.digest -ne "sha256:$localHash") { throw "Uploaded asset verification failed: $($file.Name). Draft retained." }
}
$published = Invoke-RestMethod -Method Patch -Uri "$api/releases/$($draft.id)" -Headers $headers -ContentType 'application/json' -Body '{"draft":false,"prerelease":true,"make_latest":"false"}'
Write-Host "GitHub prerelease: $($published.html_url)"
Write-Host 'Store unchanged. Download and install/test these assets before Store promotion.'
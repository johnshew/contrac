#Requires -Version 5.1

. (Join-Path $PSScriptRoot 'release-validation.ps1')

function ConvertTo-ReleaseCanonicalJson {
    param([AllowNull()]$Value)

    if ($null -eq $Value) { return 'null' }
    if ($Value -is [array]) {
        $items = @($Value | ForEach-Object { ConvertTo-ReleaseCanonicalJson $_ })
        return '[' + ($items -join ',') + ']'
    }
    if ($Value.GetType() -eq [System.Management.Automation.PSCustomObject]) {
        $properties = @($Value.PSObject.Properties | Sort-Object Name | ForEach-Object {
            ($_.Name | ConvertTo-Json -Compress) + ':' + (ConvertTo-ReleaseCanonicalJson $_.Value)
        })
        return '{' + ($properties -join ',') + '}'
    }
    return (ConvertTo-Json -InputObject $Value -Compress -Depth 100)
}

function Invoke-StoreReleaseGitHubRead {
    param(
        [Parameter(Mandatory = $true)][string]$GitHubCli,
        [Parameter(Mandatory = $true)][string]$Endpoint,
        [string]$OutFile
    )

    if ($Endpoint -notmatch '\Arepos/johnshew/contrac/(releases/tags/store-v[0-9.]+|git/ref/tags/store-v[0-9.]+|releases/assets/[0-9]+)\z') {
        throw 'Unexpected GitHub release endpoint.'
    }
    $start = New-Object Diagnostics.ProcessStartInfo
    $start.FileName = $GitHubCli
    $accept = if ($OutFile) { 'application/octet-stream' } else { 'application/vnd.github+json' }
    $start.Arguments = "api --hostname github.com --method GET --header Accept:$accept $Endpoint"
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.EnvironmentVariables['GH_DEBUG'] = ''
    $process = New-Object Diagnostics.Process
    $process.StartInfo = $start
    $file = $null
    try {
        if ($OutFile) { $file = [IO.File]::Open($OutFile, [IO.FileMode]::CreateNew) }
        if (-not $process.Start()) { throw 'Could not start GitHub CLI.' }
        $errors = $process.StandardError.ReadToEndAsync()
        if ($file) {
            # Native text redirection in PowerShell 5.1 corrupts binary release assets.
            $process.StandardOutput.BaseStream.CopyTo($file)
        } else {
            $response = $process.StandardOutput.ReadToEnd()
        }
        $process.WaitForExit()
        $null = $errors.GetAwaiter().GetResult()
        if ($process.ExitCode -ne 0) {
            throw 'GitHub release read failed. Check gh auth status --hostname github.com; do not disclose credentials.'
        }
        if (-not $OutFile) { return ($response | ConvertFrom-Json) }
    } finally {
        if ($file) { $file.Dispose() }
        $process.Dispose()
    }
}

function Get-StoreReleaseAssets {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)]
        [ValidatePattern('\A[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}\.0\z')]
        [string]$Version,
        [Parameter(Mandatory = $true)]
        [string]$EvidenceDirectory
    )

    $ErrorActionPreference = 'Stop'
    Set-StrictMode -Version Latest
    $parsedVersion = [version]$Version
    if ($parsedVersion.Major -lt 1 -or $parsedVersion.Major -gt 65535 -or
        $parsedVersion.Minor -gt 65535 -or $parsedVersion.Build -gt 65535 -or
        $parsedVersion.ToString() -cne $Version) { throw 'Invalid Store version components.' }
    $repoRoot = Split-Path -Parent $PSScriptRoot
    $recordPath = Join-Path $repoRoot "docs\release-$Version-approval.json"
    $bundleRecordPath = Join-Path $repoRoot "docs\release-$Version-bundle.json"
    $bundleRecord = if (Test-Path -LiteralPath $bundleRecordPath) { Get-Content -LiteralPath $bundleRecordPath -Raw | ConvertFrom-Json } else { $null }
    $command = Get-Command gh.exe -CommandType Application -ErrorAction SilentlyContinue
    $gh = if ($command) { $command.Source } else { Join-Path $env:ProgramFiles 'GitHub CLI\gh.exe' }
    if (-not (Test-Path -LiteralPath $gh -PathType Leaf)) { throw 'Authenticated GitHub CLI is required.' }
    $api = 'repos/johnshew/contrac'
    $tag = "store-v$Version"
    $release = Invoke-StoreReleaseGitHubRead -GitHubCli $gh -Endpoint "$api/releases/tags/$tag"
    $tagRef = Invoke-StoreReleaseGitHubRead -GitHubCli $gh -Endpoint "$api/git/ref/tags/$tag"
    if ($tagRef.ref -cne "refs/tags/$tag" -or $tagRef.object.type -cne 'commit' -or
        $tagRef.object.sha -cnotmatch '\A[0-9a-f]{40}\z') { throw 'Invalid release source tag.' }
    $legacyArchive = $Version -ceq '1.8.2.0' -and [string]$release.id -ceq '387963431' -and
        $tagRef.object.sha -ceq '4f0323242efec43c317813a3509672d6cf294719'
    $expectedAssetCount = if ($legacyArchive) { 9 } else { 7 }
    if ($bundleRecord) {
        if (-not $legacyArchive) { throw 'Additional bundle records are only supported for the historical release.' }
        if ($bundleRecord.SchemaVersion -ne 1 -or $bundleRecord.Version -cne $Version -or
            $bundleRecord.SourceCommit -cne $tagRef.object.sha -or $bundleRecord.ReleaseId -cne [string]$release.id -or
            $bundleRecord.Name -cne "Contrac_${Version}_x64.msixbundle" -or
            $bundleRecord.InnerPackageName -cne "Contrac_${Version}_x64.msix" -or
            $bundleRecord.Sha256 -cnotmatch '\A[0-9a-f]{64}\z' -or
            $bundleRecord.InnerPackageSha256 -cnotmatch '\A[0-9a-f]{64}\z') { throw 'Invalid additional bundle provenance.' }
        $expectedAssetCount++
    }
    if ($release.draft -ne $false -or $release.tag_name -cne $tag -or
        [string]$release.id -notmatch '\A[1-9][0-9]*\z' -or @($release.assets).Count -ne $expectedAssetCount) {
        throw 'Expected a non-draft release with the exact tag and original asset set.'
    }
    $expectedNames = @('release.json', 'SHA256SUMS.txt', 'local-approval.json', 'dependencies-x64.json',
        "Contrac_${Version}_x64.exe", "Contrac_${Version}_x64.msix")
    if ($legacyArchive) {
        $expectedNames += @('dependencies-x86.json', "Contrac_${Version}_x86.exe", "Contrac_${Version}_x86.msix")
    } else {
        $expectedNames += "Contrac_${Version}_x64.msixbundle"
    }
    if ($bundleRecord) { $expectedNames += $bundleRecord.Name }
    $assets = @{}
    $ids = @{}
    foreach ($asset in $release.assets) {
        if ($asset.name -cnotin $expectedNames -or $assets.ContainsKey($asset.name) -or
            [string]$asset.id -notmatch '\A[1-9][0-9]*\z' -or $ids.ContainsKey([string]$asset.id) -or
            $asset.state -cne 'uploaded' -or [string]$asset.size -notmatch '\A[1-9][0-9]*\z' -or
            $asset.digest -cnotmatch '\Asha256:[0-9a-f]{64}\z') { throw 'Invalid, unexpected or duplicate GitHub release asset.' }
        $assets[$asset.name] = $asset
        $ids[[string]$asset.id] = $true
    }
    $directory = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($EvidenceDirectory)
    if (-not [IO.Path]::IsPathRooted($directory)) { throw 'Evidence directory must be a filesystem path.' }
    if (Test-Path -LiteralPath $directory) {
        if (-not (Test-Path -LiteralPath $directory -PathType Container)) { throw 'Evidence path is not a directory.' }
    } else {
        $null = New-Item -ItemType Directory -Path $directory
    }
    $ancestor = Get-Item -LiteralPath $directory -Force
    while ($ancestor) {
        if ($ancestor.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'Evidence directory must not traverse a reparse point.' }
        $ancestor = $ancestor.Parent
    }
    foreach ($item in @(Get-ChildItem -LiteralPath $directory -Force)) {
        if ($item.PSIsContainer -or $item.Name -cnotin $expectedNames -or
            ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw 'Evidence directory contains unexpected files or links.' }
        $asset = $assets[$item.Name]
        if ($item.Length -ne $asset.size -or
            $asset.digest -cne ('sha256:' + (Get-FileHash -LiteralPath $item.FullName -Algorithm SHA256).Hash.ToLowerInvariant())) {
            throw "Cached asset mismatch: $($item.Name). Inspect it; existing files will not be overwritten."
        }
    }
    foreach ($name in $expectedNames) {
        $asset = $assets[$name]
        $path = Join-Path $directory $name
        if (-not (Test-Path -LiteralPath $path)) {
            $partial = "$path.partial"
            Invoke-StoreReleaseGitHubRead -GitHubCli $gh -Endpoint "$api/releases/assets/$($asset.id)" -OutFile $partial
            if ((Get-Item -LiteralPath $partial).Length -ne $asset.size -or
                $asset.digest -cne ('sha256:' + (Get-FileHash -LiteralPath $partial -Algorithm SHA256).Hash.ToLowerInvariant())) {
                throw "GitHub asset digest/size mismatch. Retained $partial for inspection."
            }
            [IO.File]::Move($partial, $path)
        }
    }
    $approvalPath = Join-Path $directory 'local-approval.json'
    $publishedApproval = Get-Content -LiteralPath $approvalPath -Raw | ConvertFrom-Json
    if ($legacyArchive -or (Test-Path -LiteralPath $recordPath -PathType Leaf)) {
        $record = Get-Content -LiteralPath $recordPath -Raw | ConvertFrom-Json
        if ((ConvertTo-ReleaseCanonicalJson $publishedApproval) -cne (ConvertTo-ReleaseCanonicalJson $record)) {
            throw 'Published provenance differs from the recorded original.'
        }
    }
    $validated = Test-ReleaseCandidate -CandidateDirectory $directory -ApprovalFile $approvalPath -RequireUnsigned -AllowLegacyDualArchitecture:$legacyArchive
    if ($validated.Release.storeVersion -cne $Version -or $validated.Release.sourceCommit -cne $tagRef.object.sha) {
        throw 'Downloaded release does not match the reviewed identity.'
    }
    $name = "Contrac_${Version}_x64.msix"
    $packageHash = $validated.Checksums[$name].ToLowerInvariant()
    if (-not $legacyArchive) {
        if ($validated.Release.schemaVersion -ne 2) { throw 'New releases require a bundle-inclusive manifest.' }
        $name = "Contrac_${Version}_x64.msixbundle"
        $packageHash = $validated.Checksums[$name].ToLowerInvariant()
    }
    if ($bundleRecord) {
        $bundlePath = Join-Path $directory $bundleRecord.Name
        if ((Get-FileHash -LiteralPath $bundlePath -Algorithm SHA256).Hash -ine $bundleRecord.Sha256 -or
            $bundleRecord.InnerPackageSha256 -cne $packageHash) { throw 'Bundle differs from the authorized wrapper or original package.' }
        $bundle = [IO.Compression.ZipFile]::OpenRead($bundlePath)
        try {
            $inner = @($bundle.Entries | Where-Object { [IO.Path]::GetExtension($_.FullName) -in @('.msix', '.appx') })
            if ($inner.Count -ne 1 -or $inner[0].FullName -cne $name -or $bundle.GetEntry('AppxSignature.p7x')) {
                throw 'Bundle must contain exactly the original unsigned x64 package.'
            }
            $stream = $inner[0].Open()
            try { $innerHash = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash } finally { $stream.Dispose() }
            if ($innerHash -ine $packageHash) { throw 'Bundle changed the original package bytes.' }
        } finally { $bundle.Dispose() }
        $name = $bundleRecord.Name
        $packageHash = $bundleRecord.Sha256
    }
    $packages = @(
        [pscustomobject]@{
            Name = $name
            Path = Join-Path $directory $name
            Sha256 = $packageHash
            Architecture = 'x64'
        }
    )
    return [pscustomobject]@{
        Version = $Version
        SourceCommit = $validated.Release.sourceCommit
        ReleaseId = [string]$release.id
        Tag = $tag
        Directory = $directory
        Packages = $packages
        LocalApprovalSha256 = (Get-FileHash -LiteralPath (Join-Path $directory 'local-approval.json') -Algorithm SHA256).Hash.ToLowerInvariant()
    }
}

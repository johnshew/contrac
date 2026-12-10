#Requires -Version 5.1

function Test-ReleaseCandidate {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$CandidateDirectory,
        [Parameter(Mandatory = $true)][string]$ApprovalFile,
        [switch]$RequireUnsigned,
        [switch]$AllowLegacyDualArchitecture
    )

    $ErrorActionPreference = 'Stop'
    Set-StrictMode -Version Latest
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $directory = (Resolve-Path -LiteralPath $CandidateDirectory).Path
    $release = Get-Content -LiteralPath (Join-Path $directory 'release.json') -Raw | ConvertFrom-Json
    $approval = Get-Content -LiteralPath $ApprovalFile -Raw | ConvertFrom-Json
    $version = $release.storeVersion
    if ($version -notmatch '\A[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}\.0\z' -or
        $release.sourceCommit -notmatch '\A[0-9a-f]{40}\z') { throw 'Invalid release identity.' }
    $automated = $null -ne $approval.PSObject.Properties['automatedValidation']
    $validation = if ($automated) { $approval.automatedValidation } else { $approval.localInteractiveTest }
    $expectedStatus = if ($automated) { 'passed' } else { 'approved' }
    if ($approval.sourceCommit -ne $release.sourceCommit -or $approval.storeVersion -ne $version -or
        $validation.status -cne $expectedStatus -or $validation.architecture -cne 'x64') {
        throw 'X64 provenance does not match the candidate.'
    }
    if ($automated -and ($approval.schemaVersion -ne 2 -or
        $approval.releaseSha256 -ine (Get-FileHash -LiteralPath (Join-Path $directory 'release.json') -Algorithm SHA256).Hash)) {
        throw 'Automated provenance does not match the release manifest.'
    }
    $expectedNames = @('release.json', 'dependencies-x64.json', "Contrac_${version}_x64.exe", "Contrac_${version}_x64.msix")
    if ($release.schemaVersion -notin @(1, 2)) { throw 'Unsupported release manifest schema.' }
    if ($release.schemaVersion -eq 2) { $expectedNames += "Contrac_${version}_x64.msixbundle" }
    $architectures = @('x64')
    if ($AllowLegacyDualArchitecture) {
        if ($version -cne '1.8.2.0' -or
            $release.sourceCommit -cne '4f0323242efec43c317813a3509672d6cf294719') {
            throw 'Legacy archive validation is restricted to the original 1.8.2.0 candidate.'
        }
        $architectures += 'x86'
        $expectedNames += @('dependencies-x86.json', "Contrac_${version}_x86.exe", "Contrac_${version}_x86.msix")
    }
    $checksums = @{}
    foreach ($line in (Get-Content -LiteralPath (Join-Path $directory 'SHA256SUMS.txt'))) {
        if ($line -notmatch '\A([0-9a-fA-F]{64})  ([A-Za-z0-9_.-]+)\z') { throw 'Invalid checksum line.' }
        $name = $Matches[2]
        if ($checksums.ContainsKey($name) -or $name -notin $expectedNames) { throw 'Unexpected or duplicate checksum entry.' }
        $checksums[$name] = $Matches[1]
    }
    if ($checksums.Count -ne $expectedNames.Count) { throw 'Incomplete checksum set.' }
    foreach ($name in $expectedNames) {
        if ((Get-FileHash -LiteralPath (Join-Path $directory $name) -Algorithm SHA256).Hash -ne $checksums[$name]) {
            throw "Checksum mismatch: $name"
        }
    }
    if (@($release.assets).Count -ne ($expectedNames.Count - 1)) { throw 'Unexpected release asset manifest.' }
    $manifestNames = @()
    foreach ($asset in $release.assets) {
        if ($asset.name -eq 'release.json' -or $asset.name -notin $expectedNames -or $asset.name -in $manifestNames -or
            $asset.sha256 -ne $checksums[$asset.name] -or
            (Get-Item -LiteralPath (Join-Path $directory $asset.name)).Length -ne $asset.bytes) {
            throw 'Release manifest does not match checksummed assets.'
        }
        $manifestNames += $asset.name
    }
    if ($checksums["Contrac_${version}_x64.exe"] -ne $validation.executableSha256) {
        throw 'Approved executable hash does not match the candidate.'
    }
    foreach ($architecture in $architectures) {
        $evidence = Get-Content -LiteralPath (Join-Path $directory "dependencies-$architecture.json") -Raw | ConvertFrom-Json
        if ($evidence.architecture -ne $architecture -or $evidence.packageVersion -ne $version -or
            $evidence.executableSha256 -ne $checksums["Contrac_${version}_${architecture}.exe"]) {
            throw 'Runtime evidence does not match the candidate.'
        }
        $package = [IO.Compression.ZipFile]::OpenRead((Join-Path $directory "Contrac_${version}_${architecture}.msix"))
        try {
            $entries = @{}
            foreach ($entry in $package.Entries) {
                $name = $entry.FullName.Replace('\', '/')
                if ($entries.ContainsKey($name)) { throw 'Duplicate package entry.' }
                $entries[$name] = $true
            }
            if ($RequireUnsigned -and $entries.ContainsKey('AppxSignature.p7x')) {
                throw 'Store uploads must use the original unsigned package, not a test-signed copy.'
            }
            if (-not $package.GetEntry('contrac.exe') -or -not $package.GetEntry('AppxManifest.xml')) {
                throw 'Package is missing its executable or manifest.'
            }
            $stream = $package.GetEntry('contrac.exe').Open()
            $sha = [Security.Cryptography.SHA256]::Create()
            try { $embeddedHash = [BitConverter]::ToString($sha.ComputeHash($stream)).Replace('-', '') }
            finally { $sha.Dispose(); $stream.Dispose() }
            if ($embeddedHash -ne $evidence.executableSha256) { throw 'Packaged executable hash mismatch.' }
            $settings = New-Object Xml.XmlReaderSettings
            $settings.DtdProcessing = [Xml.DtdProcessing]::Prohibit
            $settings.XmlResolver = $null
            $stream = $package.GetEntry('AppxManifest.xml').Open()
            $reader = [Xml.XmlReader]::Create($stream, $settings)
            try {
                $manifest = New-Object Xml.XmlDocument
                $manifest.XmlResolver = $null
                $manifest.Load($reader)
            } finally { $reader.Dispose(); $stream.Dispose() }
            if ($manifest.Package.Identity.Name -ne '16459Vivitap.Contrac' -or
                $manifest.Package.Identity.Publisher -ne 'CN=10CA1446-242A-41D3-B734-1F7976035DD4' -or
                $manifest.Package.Identity.Version -ne $version -or
                $manifest.Package.Identity.ProcessorArchitecture -ne $architecture) { throw 'Package identity mismatch.' }
        } finally { $package.Dispose() }
    }
    if ($release.schemaVersion -eq 2) {
        Test-ReleaseBundle -Path (Join-Path $directory "Contrac_${version}_x64.msixbundle") -Version $version -InnerSha256 $checksums["Contrac_${version}_x64.msix"] -RequireUnsigned:$RequireUnsigned
    }
    return [pscustomobject]@{
        Release = $release
        ExpectedNames = $expectedNames
        Checksums = $checksums
    }
}

function Test-ReleaseBundle {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][string]$Version,
        [Parameter(Mandatory = $true)][string]$InnerSha256,
        [switch]$RequireUnsigned
    )
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $bundle = [IO.Compression.ZipFile]::OpenRead($Path)
    try {
        $names = @($bundle.Entries | ForEach-Object { $_.FullName })
        if (@($names | Select-Object -Unique).Count -ne $names.Count) { throw 'Duplicate bundle entry.' }
        $packages = @($bundle.Entries | Where-Object { [IO.Path]::GetExtension($_.FullName) -in @('.msix', '.appx') })
        $innerName = "Contrac_${Version}_x64.msix"
        if ($packages.Count -ne 1 -or $packages[0].FullName -cne $innerName -or
            ($RequireUnsigned -and $bundle.GetEntry('AppxSignature.p7x'))) { throw 'Unexpected bundle payload.' }
        $stream = $packages[0].Open()
        try { $hash = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash } finally { $stream.Dispose() }
        if ($hash -ine $InnerSha256) { throw 'Bundle inner package hash mismatch.' }
        $settings = [Xml.XmlReaderSettings]::new()
        $settings.DtdProcessing = [Xml.DtdProcessing]::Prohibit
        $settings.XmlResolver = $null
        $stream = $bundle.GetEntry('AppxMetadata/AppxBundleManifest.xml').Open()
        $reader = [Xml.XmlReader]::Create($stream, $settings)
        try {
            $manifest = [Xml.XmlDocument]::new()
            $manifest.XmlResolver = $null
            $manifest.Load($reader)
        } finally { $reader.Dispose(); $stream.Dispose() }
        $entries = @($manifest.Bundle.Packages.Package)
        if ($manifest.Bundle.Identity.Name -cne '16459Vivitap.Contrac' -or
            $manifest.Bundle.Identity.Publisher -cne 'CN=10CA1446-242A-41D3-B734-1F7976035DD4' -or
            $manifest.Bundle.Identity.Version -cne $Version -or $entries.Count -ne 1 -or
            $entries[0].Architecture -cne 'x64' -or $entries[0].Version -cne $Version -or
            $entries[0].FileName -cne $innerName) { throw 'Unexpected bundle identity or architecture.' }
    } finally { $bundle.Dispose() }
}

#Requires -Version 5.1
[CmdletBinding()]
param(
    [string]$PackagePath,
    [ValidatePattern('\A[0-9a-fA-F]{64}\z')][string]$PackageSha256,
    [ValidatePattern('\A[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}\.0\z')][string]$Version
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$missing = @('PackagePath', 'PackageSha256', 'Version') | Where-Object { -not (Get-Variable -Name $_ -ValueOnly) }
if (@($missing).Count) { throw ('Missing bundle inputs: ' + ($missing -join ', ')) }
Add-Type -AssemblyName System.IO.Compression.FileSystem
$source = (Resolve-Path -LiteralPath $PackagePath).Path
if ((Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash -ine $PackageSha256) { throw 'Source MSIX hash mismatch.' }
$makeAppx = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\makeappx.exe" |
    Sort-Object { [version]$_.Directory.Parent.Name } -Descending | Select-Object -First 1 -ExpandProperty FullName
if (-not $makeAppx) { throw 'Windows SDK MakeAppx is required.' }
$directory = Join-Path (Split-Path -Parent $PSScriptRoot) "target\bundles\$Version\$([guid]::NewGuid().ToString('N'))"
$stage = Join-Path $directory 'input'
$null = New-Item -ItemType Directory -Path $stage
$innerName = "Contrac_${Version}_x64.msix"
Copy-Item -LiteralPath $source -Destination (Join-Path $stage $innerName)
$bundlePath = Join-Path $directory "Contrac_${Version}_x64.msixbundle"
& $makeAppx bundle /d $stage /p $bundlePath /bv $Version | Out-Host
if ($LASTEXITCODE -ne 0) { throw "MakeAppx bundle failed: $LASTEXITCODE" }
$bundle = [IO.Compression.ZipFile]::OpenRead($bundlePath)
try {
    $packages = @($bundle.Entries | Where-Object { [IO.Path]::GetExtension($_.FullName) -in @('.msix', '.appx') })
    if ($packages.Count -ne 1 -or $packages[0].FullName -cne $innerName -or $bundle.GetEntry('AppxSignature.p7x')) {
        throw 'Bundle must contain only the original unsigned x64 package.'
    }
    $stream = $packages[0].Open()
    try { $innerHash = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash } finally { $stream.Dispose() }
    if ($innerHash -ine $PackageSha256) { throw 'Bundling changed the original MSIX bytes.' }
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
$result = [ordered]@{
    SchemaVersion = 1
    Version = $Version
    Name = [IO.Path]::GetFileName($bundlePath)
    Path = $bundlePath
    Architecture = 'x64'
    Sha256 = (Get-FileHash -LiteralPath $bundlePath -Algorithm SHA256).Hash.ToLowerInvariant()
    InnerPackageName = $innerName
    InnerPackageSha256 = $innerHash.ToLowerInvariant()
}
$result | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $directory 'bundle.json') -Encoding UTF8
$result | ConvertTo-Json
[CmdletBinding()]
param(
    [ValidateSet('x64')]
    [string]$Architecture,

    [string]$Version
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (-not $Architecture) { throw 'Missing Architecture. Specify x64; no confirmation is requested.' }

[xml]$manifest = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'AppxManifest.xml') -Raw
if (-not $PSBoundParameters.ContainsKey('Version')) {
    $Version = $manifest.Package.Identity.GetAttribute('Version')
}

if ($Version -notmatch '\A[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}\.0\z') {
    throw 'Store version must have four numeric components (for example 1.8.0.0), with the final component equal to 0.'
}
$packageVersion = [System.Version]$Version
if ($packageVersion.Major -lt 1 -or $packageVersion.Major -gt 65535 -or
    $packageVersion.Minor -gt 65535 -or $packageVersion.Build -gt 65535) {
    throw 'Store version components must be at most 65535, and the first component must be greater than 0.'
}

$Architecture = $Architecture.ToLowerInvariant()
$target = @{
    x64 = 'x86_64-pc-windows-msvc'
}[$Architecture]
$repoRoot = Split-Path -Parent $PSScriptRoot
$executable = Join-Path $repoRoot "target/$target/release/contrac.exe"
if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) {
    throw "Executable not found: $executable. Run cargo build --locked --release --target $target first."
}

$dumpbin = Get-Command dumpbin.exe -CommandType Application -ErrorAction SilentlyContinue
$dumpbinPath = if ($dumpbin) { $dumpbin.Source } else { $null }
if (-not $dumpbinPath) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
    if (Test-Path -LiteralPath $vswhere) {
        $installation = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($LASTEXITCODE -ne 0) { throw 'Visual Studio discovery failed.' }
        if ($installation) {
            $dumpbinPath = Get-ChildItem -Path (Join-Path $installation 'VC/Tools/MSVC/*/bin/Hostx64/x64/dumpbin.exe') |
                Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
        }
    }
}
if (-not $dumpbinPath) { throw 'Install MSVC tools with dumpbin.exe to verify runtime dependencies.' }
$imports = & $dumpbinPath /dependents $executable
if ($LASTEXITCODE -ne 0) { throw 'Executable dependency inspection failed.' }
$dependencies = @($imports | Where-Object { $_ -match '^\s+[\w.-]+\.dll\s*$' } | ForEach-Object { $_.Trim() })
if (-not $dependencies.Count) { throw 'No DLL dependencies were detected; cannot verify this executable.' }
$systemDependencies = @(
    'kernel32.dll', 'advapi32.dll', 'shell32.dll', 'combase.dll',
    'api-ms-win-core-synch-l1-2-0.dll', 'bcryptprimitives.dll', 'IPHLPAPI.DLL',
    'USER32.dll', 'COMCTL32.dll', 'GDI32.dll', 'ole32.dll', 'ntdll.dll',
    # In-box since Windows 10 17763; reviewed 2026-12-09 for the Direct2D chart and DWM title bar.
    'dwmapi.dll', 'd2d1.dll', 'dwrite.dll', 'oleaut32.dll',
    # In-box WinRT activation API set (forwards to combase.dll); reviewed 2026-12-10 for StartupTask.
    'api-ms-win-core-winrt-l1-1-0.dll'
)
$unexpected = @($dependencies | Where-Object { $_ -notin $systemDependencies })
if ($unexpected.Count) {
    throw "Undeclared DLL dependencies: $($unexpected -join ', '). Review runtime deployment before packaging."
}

$makeAppx = $null
$command = Get-Command MakeAppx.exe -CommandType Application -ErrorAction SilentlyContinue
if ($command) {
    $makeAppx = $command.Source
} elseif (${env:ProgramFiles(x86)}) {
    $sdkBin = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits/10/bin'
    $hostArchitecture = if ([Environment]::Is64BitOperatingSystem) { 'x64' } else { 'x86' }
    $sdkVersions = Get-ChildItem -LiteralPath $sdkBin -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^10\.[0-9]+\.[0-9]+\.[0-9]+$' } |
        Sort-Object { [System.Version]$_.Name } -Descending
    foreach ($sdkVersion in $sdkVersions) {
        $candidate = Join-Path $sdkVersion.FullName "$hostArchitecture/MakeAppx.exe"
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            $makeAppx = $candidate
            break
        }
    }
}
if (-not $makeAppx) {
    throw 'MakeAppx.exe was not found. Install the Windows 10/11 SDK tools, or add the SDK directory containing MakeAppx.exe to PATH.'
}

$outputDirectory = Join-Path $repoRoot 'target/msix'
$stagingDirectory = Join-Path $outputDirectory "stage-$Architecture"
if (Test-Path -LiteralPath $stagingDirectory) {
    Remove-Item -LiteralPath $stagingDirectory -Recurse -Force
}
New-Item -ItemType Directory -Path $stagingDirectory -Force | Out-Null
Copy-Item -LiteralPath $executable -Destination (Join-Path $stagingDirectory 'contrac.exe')
foreach ($logo in @('logo-50x50.png', 'logo-44x44.png', 'logo-150x150.png')) {
    Copy-Item -LiteralPath (Join-Path $PSScriptRoot $logo) -Destination $stagingDirectory
}

$manifest.Package.Identity.SetAttribute('Version', $packageVersion.ToString())
$manifest.Package.Identity.SetAttribute('ProcessorArchitecture', $Architecture)
$manifest.Save((Join-Path $stagingDirectory 'AppxManifest.xml'))

$evidence = [ordered]@{
    architecture = $Architecture
    packageVersion = $packageVersion.ToString()
    executableSha256 = (Get-FileHash -LiteralPath $executable -Algorithm SHA256).Hash
    dependencies = $dependencies | Sort-Object -Unique
}
$evidence | ConvertTo-Json -Depth 3 | Set-Content -LiteralPath (Join-Path $outputDirectory "dependencies-$Architecture.json") -Encoding utf8

$packagePath = Join-Path $outputDirectory "Contrac_$($packageVersion)_$Architecture.msix"
& $makeAppx pack /d $stagingDirectory /p $packagePath /o
if ($LASTEXITCODE -ne 0) {
    throw "MakeAppx failed with exit code $LASTEXITCODE."
}
if (-not (Test-Path -LiteralPath $packagePath -PathType Leaf)) {
    throw "MakeAppx did not produce the expected package: $packagePath."
}
Write-Host "Unsigned Store package: $packagePath"

[CmdletBinding()]
param(
    [string]$CandidateDirectory,
    [string]$ApprovalFile,
    [string]$CertificateThumbprint
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (-not $CandidateDirectory) { throw 'Missing CandidateDirectory. Supply the prepared candidate path; no confirmation is requested.' }
if (-not $ApprovalFile) { $ApprovalFile = Join-Path $CandidateDirectory 'local-approval.json' }
$directory = (Resolve-Path -LiteralPath $CandidateDirectory).Path
& (Join-Path $PSScriptRoot 'publish-release.ps1') -CandidateDirectory $directory -ApprovalFile $ApprovalFile
$release = Get-Content -LiteralPath (Join-Path $directory 'release.json') -Raw | ConvertFrom-Json
$sdkBin = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits/10/bin'
$signTool = Get-ChildItem -LiteralPath $sdkBin -Directory |
    Where-Object { $_.Name -match '^10\.[0-9]+\.[0-9]+\.[0-9]+$' } |
    Sort-Object { [version]$_.Name } -Descending |
    ForEach-Object { Join-Path $_.FullName 'x64/signtool.exe' } |
    Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } |
    Select-Object -First 1
if (-not $signTool) { throw 'Windows SDK x64 SignTool is required.' }

function Get-PackageEntryHashes([string]$Path) {
    $archive = [IO.Compression.ZipFile]::OpenRead($Path)
    $hashes = @{}
    try {
        foreach ($entry in $archive.Entries) {
            if ($hashes.ContainsKey($entry.FullName)) { throw 'Duplicate package entry.' }
            $stream = $entry.Open()
            $sha = [Security.Cryptography.SHA256]::Create()
            try { $hashes[$entry.FullName] = [Convert]::ToHexString($sha.ComputeHash($stream)) }
            finally { $sha.Dispose(); $stream.Dispose() }
        }
    } finally { $archive.Dispose() }
    return $hashes
}

$output = Join-Path (Split-Path -Parent $PSScriptRoot) "target/local-test/$($release.storeVersion)/$([guid]::NewGuid())"
New-Item -ItemType Directory -Path $output | Out-Null
$certificate = if ($CertificateThumbprint) {
    if ($CertificateThumbprint -notmatch '\A[0-9a-fA-F]{40}\z') { throw 'Invalid certificate thumbprint.' }
    $existing = Get-Item -LiteralPath "Cert:\CurrentUser\My\$CertificateThumbprint"
    if ($existing.Subject -ne 'CN=10CA1446-242A-41D3-B734-1F7976035DD4' -or
        -not $existing.HasPrivateKey -or $existing.NotAfter -le (Get-Date) -or
        $existing.NotBefore -gt (Get-Date) -or
        '1.3.6.1.5.5.7.3.3' -notin @($existing.Extensions |
            Where-Object { $_ -is [Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension] } |
            ForEach-Object { $_.EnhancedKeyUsages } | ForEach-Object { $_.Value })) {
        throw 'Certificate must be valid, match the publisher and have a code-signing private key.'
    }
    $existing
} else {
    New-SelfSignedCertificate -Type CodeSigningCert `
    -Subject 'CN=10CA1446-242A-41D3-B734-1F7976035DD4' `
    -FriendlyName "Contrac local test $($release.storeVersion)" `
    -CertStoreLocation 'Cert:\CurrentUser\My' -KeyAlgorithm RSA -KeyLength 2048 `
    -HashAlgorithm SHA256 -KeyExportPolicy NonExportable -KeyUsage DigitalSignature `
    -NotAfter (Get-Date).AddDays(30)
}
$certificatePath = Join-Path $output 'Contrac-local-test.cer'
Export-Certificate -Cert $certificate -FilePath $certificatePath | Out-Null
Write-Host "Test certificate: $($certificate.Thumbprint); expires $($certificate.NotAfter.ToString('o'))"
Write-Host "Public certificate: $certificatePath"
$evidence = [ordered]@{
    schemaVersion = 1
    sourceCommit = $release.sourceCommit
    storeVersion = $release.storeVersion
    createdAt = (Get-Date).ToString('o')
    certificateThumbprint = $certificate.Thumbprint
    certificateSha256 = (Get-FileHash -LiteralPath $certificatePath -Algorithm SHA256).Hash
    certificateExpires = $certificate.NotAfter.ToString('o')
    privateKeyStore = 'CurrentUser/My; newly created keys are non-exportable; no private key is exported'
    signTool = $signTool
    trustStatus = 'Not installed by this script; trust operations require an already privileged test environment'
    installationStatus = 'Not attempted'
    packages = @()
}
foreach ($architecture in @('x64')) {
    $name = "Contrac_$($release.storeVersion)_$architecture.msix"
    $original = Join-Path $directory $name
    $signed = Join-Path $output $name
    $originalHash = (Get-FileHash -LiteralPath $original -Algorithm SHA256).Hash
    $expectedHash = ($release.assets | Where-Object { $_.name -eq $name }).sha256
    if ($originalHash -ne $expectedHash) { throw 'Original package changed after validation.' }
    $originalEntries = Get-PackageEntryHashes $original
    if ($originalEntries.ContainsKey('AppxSignature.p7x')) { throw 'Expected unsigned original package.' }
    Copy-Item -LiteralPath $original -Destination $signed
    & $signTool sign /fd SHA256 /s My /sha1 $certificate.Thumbprint $signed
    if ($LASTEXITCODE -ne 0) { throw "Signing failed; inspect $output and certificate $($certificate.Thumbprint)." }
    $signedEntries = Get-PackageEntryHashes $signed
    $addedEntries = @($signedEntries.Keys | Where-Object { -not $originalEntries.ContainsKey($_) })
    if ('AppxSignature.p7x' -notin $addedEntries -or
        @($addedEntries | Where-Object { $_ -notin @('AppxSignature.p7x', 'AppxMetadata/CodeIntegrity.cat') }).Count) {
        throw 'Unexpected signed package entries.'
    }
    foreach ($name in $originalEntries.Keys) {
        if ($name -eq '[Content_Types].xml') { continue }
        if ($signedEntries[$name] -ne $originalEntries[$name]) { throw "Signing changed package content: $name" }
    }
    if ((Get-FileHash -LiteralPath $original -Algorithm SHA256).Hash -ne $originalHash) { throw 'Original package was modified.' }
    $signature = Get-AuthenticodeSignature -LiteralPath $signed
    if ($signature.SignerCertificate.Thumbprint -ne $certificate.Thumbprint) { throw 'Unexpected package signer.' }
    $evidence.packages += [ordered]@{
        architecture = $architecture
        file = [IO.Path]::GetFileName($signed)
        originalSha256 = $originalHash
        signedSha256 = (Get-FileHash -LiteralPath $signed -Algorithm SHA256).Hash
        unchangedPayloadEntries = $originalEntries.Count - 1
        signingMetadata = @('[Content_Types].xml') + $addedEntries
        signatureStatusBeforeTrust = [string]$signature.Status
    }
}
$evidence | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $output 'signing.json')
Write-Host "Signed test copies and evidence: $output"
Write-Host 'No trust or installation changes made. Do not publish test-signed copies or the certificate.'
#Requires -Version 7.2
[CmdletBinding()]
param(
    [ValidateSet('Preflight', 'Submit', 'Status')][string]$Phase = 'Preflight',
    [string]$SnapshotPath
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot 'store-release-assets.ps1')
. (Join-Path $PSScriptRoot 'store-api.ps1')
$config = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'release-config.json') -Raw | ConvertFrom-Json
$productId = '9P7D2CC6Q9DH'

function Invoke-StoreCli {
    param([string[]]$Arguments, [switch]$Json)
    if ($env:GITHUB_ACTIONS -eq 'true') {
        if (-not $env:ACTIONS_ID_TOKEN_REQUEST_URL -or -not $env:ACTIONS_ID_TOKEN_REQUEST_TOKEN) { throw 'GitHub OIDC permission is missing.' }
        $token = Invoke-RestMethod -Uri ($env:ACTIONS_ID_TOKEN_REQUEST_URL + '&audience=api%3A%2F%2FAzureADTokenExchange') -Headers @{ Authorization = "Bearer $env:ACTIONS_ID_TOKEN_REQUEST_TOKEN" }
        Write-Host "::add-mask::$($token.value)"
        $env:MSSTORE_CLIENT_ASSERTION = $token.value
    }
    $start = [Diagnostics.ProcessStartInfo]::new()
    $start.FileName = (Get-Command msstore -CommandType Application).Source
    foreach ($argument in $Arguments) { $start.ArgumentList.Add($argument) }
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $true
    $start.RedirectStandardError = $true
    $start.RedirectStandardInput = $true
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $start
    try {
        $null = $process.Start()
        $process.StandardInput.Close()
        $stdout = $process.StandardOutput.ReadToEndAsync()
        $stderr = $process.StandardError.ReadToEndAsync()
        if (-not $process.WaitForExit(600000)) {
            $process.Kill($true)
            throw 'Microsoft Store CLI timed out; reconcile remote state before retrying any write.'
        }
        $output = $stdout.GetAwaiter().GetResult()
        $errorOutput = $stderr.GetAwaiter().GetResult()
        if ($process.ExitCode -ne 0) {
            $operation = if ($Arguments[0] -in @('settings', '--version', 'reconfigure', 'apps', 'submission', 'publish')) { $Arguments[0] } else { 'unknown' }
            $codes = @([regex]::Matches(($output + $errorOutput), '\bAADSTS[0-9]{4,9}\b') | ForEach-Object Value | Sort-Object -Unique)
            throw "Microsoft Store CLI $operation failed (exit $($process.ExitCode); authentication codes: $($codes -join ', ')); raw output withheld because it may contain upload credentials."
        }
        if ($Json) {
            try { return ($output | ConvertFrom-Json -Depth 100) }
            catch { throw 'Microsoft Store CLI returned invalid JSON; raw output withheld because it may contain upload credentials.' }
        }
        return $output.Trim()
    } finally {
        $process.Dispose()
        $env:MSSTORE_CLIENT_ASSERTION = $null
    }
}

function Get-CliApplication {
    $application = Invoke-StoreCli -Arguments @('apps', 'get', $productId) -Json
    if ($application.id -cne $productId -or $application.packageIdentityName -cne '16459Vivitap.Contrac' -or
        $application.packageFamilyName -cne '16459Vivitap.Contrac_362zmdt8kb3c4') { throw 'CLI returned a different Store product identity.' }
    return $application
}

function Invoke-HostedStoreApi {
    param(
        [ValidateSet('Submission', 'Create', 'Update', 'Commit')][string]$Kind,
        [string]$SubmissionId,
        $Body
    )
    if ($Kind -ne 'Submission' -and $Phase -ne 'Submit') { throw 'This phase cannot mutate the Store.' }
    if ($env:GITHUB_ACTIONS -ne 'true' -or $env:GITHUB_REF -cne 'refs/heads/main') { throw 'Store operations require the trusted main workflow.' }
    $client = New-StoreHttpClient -TimeoutSeconds 120
    $assertion = $null
    $token = $null
    try {
        $assertion = Invoke-RestMethod -Uri ($env:ACTIONS_ID_TOKEN_REQUEST_URL + '&audience=api%3A%2F%2FAzureADTokenExchange') -Headers @{ Authorization = "Bearer $env:ACTIONS_ID_TOKEN_REQUEST_TOKEN" }
        Write-Host "::add-mask::$($assertion.value)"
        $token = Invoke-StoreAccessRequest -Client $client -Kind Token -Tenant $env:STORE_TENANT_ID -ApplicationId $env:STORE_CLIENT_ID -Assertion $assertion.value
        Write-Host "::add-mask::$($token.access_token)"
        $parameters = @{ Client = $client; Kind = $Kind; AccessToken = $token.access_token; PermitMutation = ($Phase -eq 'Submit') }
        if ($SubmissionId) { $parameters.SubmissionId = $SubmissionId }
        if ($null -ne $Body) { $parameters.JsonBody = ConvertTo-Json $Body -Depth 100 -Compress }
        return Invoke-StoreAccessRequest @parameters
    } finally {
        $client.Dispose()
        $assertion = $null
        $token = $null
    }
}

function Get-CliSubmission([string]$SubmissionId) {
    if ($SubmissionId) {
        $submission = Invoke-HostedStoreApi -Kind Submission -SubmissionId $SubmissionId
        if ($submission.id -cne $SubmissionId) { throw 'Store returned a different submission than requested.' }
        return $submission
    }
    $submission = Invoke-StoreCli -Arguments @('submission', 'get', $productId) -Json
    if ($submission.id -notmatch '\A[0-9]{1,32}\z') { throw 'CLI returned no trustworthy submission ID.' }
    return Get-CliSubmission $submission.id
}

function Assert-ReleaseConfig {
    if ($config.schemaVersion -ne 1 -or $config.architecture -cne 'x64' -or $config.packageFormat -cne 'msixbundle' -or
        $config.storeVersion -notmatch '\A[1-9][0-9]{0,4}\.[0-9]{1,5}\.[0-9]{1,5}\.0\z') { throw 'Unsupported release configuration.' }
    $version = [version]$config.storeVersion
    if ($version.ToString() -cne $config.storeVersion -or $version.Major -gt 65535 -or $version.Minor -gt 65535 -or $version.Build -gt 65535) { throw 'Invalid Store version components.' }
    if ([string]::IsNullOrWhiteSpace($config.releaseNotes) -or $config.releaseNotes.Length -gt 1500) { throw 'Release notes are missing or too long.' }
    if ($config.PSObject.Properties['description'] -and ([string]::IsNullOrWhiteSpace($config.description) -or $config.description.Length -gt 10000)) { throw 'Store description is empty or exceeds 10000 characters.' }
    if ($config.PSObject.Properties['shortDescription'] -and ([string]::IsNullOrWhiteSpace($config.shortDescription) -or $config.shortDescription.Length -gt 270)) { throw 'Store short description is empty or exceeds 270 characters.' }
    if ($config.PSObject.Properties['features']) {
        $features = @($config.features)
        if ($features.Count -gt 20) { throw 'Store features list exceeds 20 items.' }
        foreach ($feature in $features) {
            if ([string]::IsNullOrWhiteSpace([string]$feature) -or ([string]$feature).Length -gt 200) { throw 'Each Store feature must be 1-200 characters.' }
        }
    }
    if ($config.privacyUrl -cne 'https://vivitap.com/privacy.html') { throw 'Unexpected privacy endpoint.' }
}

function Set-ListingMetadata($Submission) {
    $baseListing = $Submission.listings.($config.locale).baseListing
    $baseListing.releaseNotes = $config.releaseNotes
    if ($config.PSObject.Properties['description']) { $baseListing.description = $config.description }
    if ($config.PSObject.Properties['shortDescription']) { $baseListing.shortDescription = $config.shortDescription }
    if ($config.PSObject.Properties['features']) { $baseListing.features = @($config.features) }
}

function Assert-GitHubReleaseAvailable([string]$Version, [string]$Token) {
    if (-not $Token) { throw 'GitHub authentication is required to check release availability.' }
    $headers = @{ Authorization = "Bearer $Token"; Accept = 'application/vnd.github+json'; 'X-GitHub-Api-Version' = '2022-11-28' }
    $tag = [uri]::EscapeDataString("store-v$Version")
    foreach ($endpoint in @("releases/tags/$tag", "git/ref/tags/$tag")) {
        $response = Invoke-WebRequest -Uri "https://api.github.com/repos/johnshew/contrac/$endpoint" -Headers $headers -SkipHttpErrorCheck
        if ($response.StatusCode -eq 200) { throw 'The configured GitHub release or tag already exists; inspect its immutable assets before resuming.' }
        if ($response.StatusCode -ne 404) { throw 'GitHub release availability could not be verified; no candidate should be rebuilt.' }
    }
}

function Assert-CliBaseline($Application, $Submission) {
    $failures = [Collections.Generic.List[string]]::new()
    if ($Application.pendingApplicationSubmission) { $failures.Add('Store has a pending submission; do not replace it.') }
    if (-not $Application.lastPublishedApplicationSubmission -or $Submission.id -cne $Application.lastPublishedApplicationSubmission.id -or
        $Submission.status -cne 'Published') { $failures.Add('A published baseline with completed first-submission requirements is required.') }
    if ($Submission.pricing.priceId -cne 'Free') { $failures.Add('The pinned CLI supports this pipeline only for free products.') }
    if ($Submission.targetPublishMode -cne 'Immediate') { $failures.Add('The pipeline requires the existing Immediate publication mode.') }
    $delivery = $Submission.packageDeliveryOptions
    if ($delivery -and ($delivery.isMandatoryUpdate -or ($delivery.packageRollout -and $delivery.packageRollout.isPackageRollout))) {
        $failures.Add('Mandatory updates or an active staged rollout require a separate supported workflow.')
    }
    $packages = @($Submission.applicationPackages)
    if ($packages.Count -ne 1 -or [IO.Path]::GetExtension($packages[0].fileName) -cne '.msixbundle' -or
        $packages[0].fileStatus -cne 'Uploaded') { $failures.Add('Expected the established single-bundle published baseline.') }
    foreach ($package in $packages) {
        $publishedVersion = $null
        if (-not [version]::TryParse([string]$package.version, [ref]$publishedVersion)) { $failures.Add('Published package version is unavailable.') }
        elseif ([version]$config.storeVersion -le $publishedVersion) { $failures.Add('The new release must exceed the published package version.') }
    }
    $listing = $Submission.listings.PSObject.Properties[$config.locale]
    if (-not $listing -or @($listing.Value.baseListing.images).Count -eq 0) { $failures.Add('The existing locale and Store images must be present.') }
    if ($Submission.applicationCategory -in @('NotSet', 'None', '') -or -not $Submission.allowTargetFutureDeviceFamilies) { $failures.Add('Complete Store category and device-family setup before release.') }
    if ($failures.Count) { throw ($failures -join "`n") }
}

function Invoke-DeploymentApi {
    param([string]$Endpoint, [string]$Method = 'GET', $Body)
    if (-not $env:GH_TOKEN) { throw 'GitHub authentication is required for deployment state.' }
    if ($Endpoint -notmatch '\A(deployments|releases)(/|\?|$)') { throw 'Unexpected deployment endpoint.' }
    $parameters = @{
        Uri = "https://api.github.com/repos/johnshew/contrac/$Endpoint"
        Method = $Method
        Headers = @{ Authorization = "Bearer $env:GH_TOKEN"; Accept = 'application/vnd.github+json'; 'X-GitHub-Api-Version' = '2022-11-28' }
    }
    if ($null -ne $Body) { $parameters.Body = ConvertTo-Json $Body -Depth 100 -Compress; $parameters.ContentType = 'application/json' }
    $response = Invoke-RestMethod @parameters
    return $response
}

function Get-DeploymentStage($Deployment) {
    $statuses = @(Invoke-DeploymentApi "deployments/$($Deployment.id)/statuses?per_page=1")
    if ($statuses.Count -ne 1) { throw 'Deployment has no durable checkpoint; inspect before resuming.' }
    $latest = $statuses[0]
    $submissionId = $null
    if ($latest.environment_url) {
        if ($latest.environment_url -notmatch '\Ahttps://partner.microsoft.com/en-us/dashboard/products/9P7D2CC6Q9DH/submissions/([0-9]{1,32})\z') { throw 'Invalid deployment submission reference.' }
        $submissionId = $Matches[1]
    }
    [pscustomobject]@{ Stage = $latest.description; SubmissionId = $submissionId }
}

function Set-DeploymentStage($Deployment, [string]$Stage, [string]$SubmissionId, [string]$State = 'in_progress') {
    $body = @{ state = $State; description = $Stage; auto_inactive = $false }
    if ($SubmissionId) { $body.environment_url = "https://partner.microsoft.com/en-us/dashboard/products/$productId/submissions/$SubmissionId" }
    if ($env:GITHUB_RUN_ID -match '\A[0-9]+\z') { $body.log_url = "https://github.com/johnshew/contrac/actions/runs/$env:GITHUB_RUN_ID" }
    $null = Invoke-DeploymentApi "deployments/$($Deployment.id)/statuses" 'POST' $body
    Write-Host "Deployment $($Deployment.id): $Stage"
}

function Get-SettingsHash($Submission) {
    $settings = ConvertTo-Json $Submission -Depth 100 | ConvertFrom-Json -Depth 100
    foreach ($name in @('id', 'fileUploadUrl', 'status', 'statusDetails', 'friendlyName', 'applicationPackages')) { $settings.PSObject.Properties.Remove($name) }
    $settings.pricing.PSObject.Properties.Remove('isAdvancedPricingModel')
    if ($settings.notesForCertification) { $settings.notesForCertification = $settings.notesForCertification.TrimEnd() }
    $bytes = [Text.Encoding]::UTF8.GetBytes((ConvertTo-ReleaseCanonicalJson $settings))
    return [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($bytes)).ToLowerInvariant()
}

function Assert-SubmissionPackages($Submission, $Payload) {
    $active = @($Submission.applicationPackages | Where-Object fileStatus -ne 'PendingDelete')
    if ($active.Count -ne 1 -or $active[0].fileName -cne $Payload.packageName -or
        $active[0].fileStatus -notin @('PendingUpload', 'Uploaded')) { throw 'Remote package selection differs from the deployment.' }
    $versionProperty = $active[0].PSObject.Properties['version']
    if ($versionProperty -and $versionProperty.Value -and [version]$versionProperty.Value -ne [version]$Payload.version) { throw 'Remote package version differs from the deployment.' }
    if ($Submission.status -eq 'Published' -and (-not $versionProperty -or -not $versionProperty.Value)) { throw 'Published package has no version.' }
    if ($Submission.status -eq 'Published' -and $active[0].fileStatus -cne 'Uploaded') { throw 'Published package is not uploaded.' }
}

function Assert-OwnedPending([string]$SubmissionId) {
    $application = Get-CliApplication
    if (-not $application.pendingApplicationSubmission -or $application.pendingApplicationSubmission.id -cne $SubmissionId) {
        throw 'The current pending submission is not owned by this deployment; no mutation performed.'
    }
}

function Complete-Deployment($Deployment, $Submission) {
    Assert-SubmissionPackages $Submission $Deployment.payload
    if ($Submission.status -cne 'Published' -or @($Submission.statusDetails.errors | Where-Object { $null -ne $_ }).Count) { throw 'Store publication is not successful.' }
    $application = Get-CliApplication
    if (-not $application.lastPublishedApplicationSubmission -or $application.lastPublishedApplicationSubmission.id -cne $Submission.id) { throw 'The tracked submission is not the published application baseline.' }
    if ((Get-SettingsHash $Submission) -cne $Deployment.payload.expectedSettingsHash) { throw 'Published Store settings differ from the deployment.' }
    $assets = Get-StoreReleaseAssets -Version $Deployment.payload.version -EvidenceDirectory (Join-Path $env:RUNNER_TEMP "closeout-$($Deployment.id)")
    if ($assets.SourceCommit -cne $Deployment.sha -or $assets.Packages[0].Sha256 -cne $Deployment.payload.packageHash) { throw 'Published release artifacts differ from the deployment.' }
    $null = Invoke-DeploymentApi "releases/$($assets.ReleaseId)" 'PATCH' @{ prerelease = $false; name = "Contrac $($Deployment.payload.version)"; make_latest = 'true' }
    Set-DeploymentStage $Deployment 'Published' $Submission.id 'success'
    if ($env:GITHUB_STEP_SUMMARY) { "Contrac $($Deployment.payload.version) Published. Submission $($Submission.id). GitHub release finalized; immutable assets unchanged." >> $env:GITHUB_STEP_SUMMARY }
}

function Initialize-StoreCli {
    $missing = @()
    if ($env:GITHUB_ACTIONS -eq 'true') {
        $missing = @('STORE_TENANT_ID', 'STORE_CLIENT_ID', 'STORE_SELLER_ID', 'ACTIONS_ID_TOKEN_REQUEST_URL', 'ACTIONS_ID_TOKEN_REQUEST_TOKEN') |
            Where-Object { -not [Environment]::GetEnvironmentVariable($_) }
    }
    if (@($missing).Count) { throw ('Missing Store/OIDC configuration: ' + ($missing -join ', ')) }
    $cliVersion = Invoke-StoreCli -Arguments @('--version')
    $reportedVersion = if ($cliVersion -cmatch '\Av?[0-9]+\.[0-9]+\.[0-9]+(?:\.[0-9]+)?(?:[-+][A-Za-z0-9.+-]+)?\z') { $cliVersion } else { 'unrecognized format' }
    if ($cliVersion -cne $config.storeCliInformationalVersion) { throw "Unexpected Microsoft Store CLI version: $reportedVersion." }
    if ($env:GITHUB_ACTIONS -eq 'true') {
        $null = Invoke-StoreCli -Arguments @('reconfigure', '--tenantId', $env:STORE_TENANT_ID, '--clientId', $env:STORE_CLIENT_ID, '--sellerId', $env:STORE_SELLER_ID, '--clientAssertion', '--verbose')
    }
    $null = Invoke-StoreCli -Arguments @('settings', '--enableTelemetry', 'false')
}

if ($Phase -eq 'Preflight') {
    $failures = [Collections.Generic.List[string]]::new()
    try { Assert-ReleaseConfig } catch { $failures.Add($_.Exception.Message) }
    foreach ($tool in @('cargo', 'rustc', 'gh', 'msstore')) {
        if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) { $failures.Add("Missing tool: $tool") }
    }
    foreach ($tool in @('makeappx.exe', 'signtool.exe')) {
        if (-not (Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\$tool" -ErrorAction SilentlyContinue)) { $failures.Add("Windows SDK tool unavailable: $tool") }
    }
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    $linkers = @()
    if (Test-Path -LiteralPath $vswhere) {
        $linkers = @(& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -find 'VC\Tools\MSVC\**\bin\Hostx64\x64\link.exe')
    }
    if (-not $linkers.Count) { $failures.Add('MSVC x64 build tools are unavailable.') }
    try { Assert-GitHubReleaseAvailable $config.storeVersion $env:GH_TOKEN }
    catch { $failures.Add($_.Exception.Message) }
    try {
        $deployments = @(Invoke-DeploymentApi 'deployments?environment=store&task=contrac-release&per_page=100')
        if ($deployments.Count -ge 100) { throw 'Deployment history requires pagination before release.' }
        foreach ($deployment in $deployments) {
            if ((Get-DeploymentStage $deployment).Stage -ne 'Published') { throw 'An unresolved deployment exists; use status/resume before building another release.' }
        }
    } catch { $failures.Add('Deployment history could not be cleared: ' + $_.Exception.Message) }
    try {
        $response = Invoke-WebRequest -Uri $config.privacyUrl
        if ($response.StatusCode -ne 200 -or $response.Content -notmatch 'ICMP') { throw 'Unexpected privacy content.' }
    } catch { $failures.Add('Published privacy content could not be verified.') }
    try {
        Initialize-StoreCli
        $application = Get-CliApplication
        $submission = Get-CliSubmission
        Assert-CliBaseline $application $submission
    } catch { $failures.Add('Store access/baseline: ' + $_.Exception.Message) }
    if ($failures.Count) {
        if ($env:GITHUB_STEP_SUMMARY) {
            'Release preflight failed before build or publication:' >> $env:GITHUB_STEP_SUMMARY
            foreach ($failure in $failures) { ('- ' + $failure) >> $env:GITHUB_STEP_SUMMARY }
        }
        throw ("Prerequisites failed:`n" + ($failures -join "`n"))
    }
    Write-Host "Prerequisites passed for $($config.storeVersion); no Store mutation performed."
    return
}

Assert-ReleaseConfig
Write-Host "Contrac release $($config.storeVersion): $Phase"
if ($Phase -ne 'Preflight') {
    if ($env:GITHUB_ACTIONS -ne 'true' -or $env:GITHUB_REF -cne 'refs/heads/main') { throw 'Deployment operations require the trusted GitHub main workflow.' }
    $deployments = @(Invoke-DeploymentApi 'deployments?environment=store&task=contrac-release&per_page=100')
    if ($deployments.Count -ge 100) { throw 'Deployment history needs pagination before further releases.' }
    if ($Phase -eq 'Status' -and -not $deployments.Count) { Write-Host 'No tracked Store deployment.'; return }
}
Initialize-StoreCli
if ($Phase -eq 'Status') {
    foreach ($deployment in $deployments) {
        $checkpoint = Get-DeploymentStage $deployment
        if ($checkpoint.Stage -eq 'Published') { continue }
        if (-not $checkpoint.SubmissionId) { throw 'Uncertain submission creation requires inspection; no automatic resubmission.' }
        $submission = Get-CliSubmission $checkpoint.SubmissionId
        if ($submission.id -cne $checkpoint.SubmissionId) { throw 'Tracked submission is no longer the current Store submission; inspect without adopting it.' }
        if ($submission.status -eq 'Published') { Complete-Deployment $deployment $submission; continue }
        if ($submission.status -match 'Failed\z' -or $submission.status -eq 'Canceled') {
            Set-DeploymentStage $deployment $submission.status $submission.id 'failure'
            throw "Store submission $($submission.id) failed: $($submission.status). Inspect the linked Partner Center submission; do not republish blindly."
        }
        Write-Host "Contrac $($deployment.payload.version): $($submission.status), submission $($submission.id)."
        if ($env:GITHUB_STEP_SUMMARY) { "Contrac $($deployment.payload.version): $($submission.status), submission $($submission.id)." >> $env:GITHUB_STEP_SUMMARY }
    }
    return
}
if ($Phase -eq 'Submit') {
    $assets = Get-StoreReleaseAssets -Version $config.storeVersion -EvidenceDirectory (Join-Path $env:RUNNER_TEMP "store-$($config.storeVersion)")
    $matching = @($deployments | Where-Object { $_.payload.version -ceq $config.storeVersion })
    if ($matching.Count -gt 1) { throw 'Multiple deployment records exist for this version.' }
    foreach ($other in @($deployments | Where-Object { $_.payload.version -cne $config.storeVersion })) {
        if ((Get-DeploymentStage $other).Stage -ne 'Published') { throw 'Another deployment remains unresolved; do not create a competing submission.' }
    }
    if (-not $matching.Count) {
        if (-not $SnapshotPath -or -not (Test-Path -LiteralPath $SnapshotPath -PathType Leaf) -or [IO.Path]::GetExtension($SnapshotPath) -notin @('.png', '.jpg', '.jpeg')) { throw 'The existing package workflow must supply a snapshot.' }
        $application = Get-CliApplication
        $submission = Get-CliSubmission
        Assert-CliBaseline $application $submission
        $baselineHash = Get-SettingsHash $submission
        Set-ListingMetadata $submission
        $payload = @{
            schemaVersion = 1; version = $config.storeVersion; packageName = $assets.Packages[0].Name
            packageHash = $assets.Packages[0].Sha256; baselineId = $submission.id; baselineSettingsHash = $baselineHash
            expectedSettingsHash = Get-SettingsHash $submission
            snapshotHash = (Get-FileHash -LiteralPath $SnapshotPath -Algorithm SHA256).Hash.ToLowerInvariant()
        }
        $deployment = Invoke-DeploymentApi 'deployments' 'POST' @{
            ref = $assets.SourceCommit; task = 'contrac-release'; auto_merge = $false; required_contexts = @()
            environment = 'store'; production_environment = $true; payload = $payload
        }
        Set-DeploymentStage $deployment 'Prepared' ''
    } else { $deployment = $matching[0] }
    if ($deployment.sha -cne $assets.SourceCommit -or $deployment.payload.packageHash -cne $assets.Packages[0].Sha256) { throw 'Deployment source or bundle hash mismatch.' }
    $checkpoint = Get-DeploymentStage $deployment
    if ($checkpoint.Stage -eq 'Published') { Write-Host 'This release is already published.'; return }
    if ($checkpoint.Stage -eq 'Prepared') {
        $application = Get-CliApplication
        $submission = Get-CliSubmission
        Assert-CliBaseline $application $submission
        if ($submission.id -cne $deployment.payload.baselineId -or (Get-SettingsHash $submission) -cne $deployment.payload.baselineSettingsHash) { throw 'Store baseline changed since deployment preparation.' }
        Set-DeploymentStage $deployment 'CreateRequested' ''
        $submission = Invoke-HostedStoreApi -Kind Create
        if ($submission.id -notmatch '\A[0-9]{1,32}\z' -or $submission.id -ceq $deployment.payload.baselineId) { throw 'Store did not return a new draft identity; do not repeat creation.' }
        Set-DeploymentStage $deployment 'Created' $submission.id
        $checkpoint = Get-DeploymentStage $deployment
    }
    if ($checkpoint.Stage -eq 'Created') {
        $submission = Get-CliSubmission $checkpoint.SubmissionId
        Assert-OwnedPending $submission.id
        if ($submission.status -cne 'PendingCommit' -or (Get-SettingsHash $submission) -cne $deployment.payload.baselineSettingsHash) { throw 'Created draft differs from the recorded baseline.' }
        $oldPackages = @($submission.applicationPackages)
        if ($oldPackages.Count -ne 1 -or $oldPackages[0].fileStatus -cne 'Uploaded') { throw 'Created draft has an unexpected package layout.' }
        $replacement = [pscustomobject]@{
            fileName = $deployment.payload.packageName; fileStatus = 'PendingUpload'
            minimumDirectXVersion = $oldPackages[0].minimumDirectXVersion
            minimumSystemRam = $oldPackages[0].minimumSystemRam
        }
        $oldPackages[0].fileStatus = 'PendingDelete'
        $submission.applicationPackages = @($oldPackages[0], $replacement)
        Set-DeploymentStage $deployment 'PackageUpdateRequested' $submission.id
        $null = Invoke-HostedStoreApi -Kind Update -SubmissionId $submission.id -Body $submission
        $checkpoint = Get-DeploymentStage $deployment
    }
    if ($checkpoint.Stage -in @('PackageUpdateRequested', 'PackageUpdated')) {
        $submission = Get-CliSubmission $checkpoint.SubmissionId
        Assert-OwnedPending $submission.id
        Assert-SubmissionPackages $submission $deployment.payload
        if ($submission.status -cne 'PendingCommit' -or (Get-SettingsHash $submission) -cne $deployment.payload.baselineSettingsHash) { throw 'Package update changed settings; no write will be replayed.' }
        Set-DeploymentStage $deployment 'PackageUpdated' $submission.id
        $zipPath = Join-Path $env:RUNNER_TEMP ('store-upload-' + [guid]::NewGuid().ToString('N') + '.zip')
        try {
            $archive = [IO.Compression.ZipFile]::Open($zipPath, [IO.Compression.ZipArchiveMode]::Create)
            try { $null = [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $assets.Packages[0].Path, $assets.Packages[0].Name, [IO.Compression.CompressionLevel]::NoCompression) }
            finally { $archive.Dispose() }
            $archive = [IO.Compression.ZipFile]::OpenRead($zipPath)
            try {
                if ($archive.Entries.Count -ne 1 -or $archive.Entries[0].FullName -cne $deployment.payload.packageName) { throw 'Upload archive differs from the deployment.' }
                $stream = $archive.Entries[0].Open()
                try { $hash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($stream)).ToLowerInvariant() }
                finally { $stream.Dispose() }
                if ($hash -cne $deployment.payload.packageHash) { throw 'Upload archive changed the immutable bundle.' }
            } finally { $archive.Dispose() }
            Assert-StoreBlobUri $submission.fileUploadUrl
            $zipHash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash
            Set-DeploymentStage $deployment 'UploadRequested' $submission.id
            Send-StorePackageZip $submission.fileUploadUrl $zipPath $zipHash
        } finally { if (Test-Path -LiteralPath $zipPath) { Remove-Item -LiteralPath $zipPath -Force } }
        Set-DeploymentStage $deployment 'Uploaded' $submission.id
        $checkpoint = Get-DeploymentStage $deployment
    }
    if ($checkpoint.Stage -notin @('Uploaded', 'MetadataRequested', 'MetadataUpdated', 'CommitRequested', 'CommitAccepted')) { throw 'Uncertain or failed deployment checkpoint; no automatic replacement of its draft.' }
    $submission = Get-CliSubmission $checkpoint.SubmissionId
    if ($submission.id -cne $checkpoint.SubmissionId) { throw 'Pending submission is not owned by this deployment.' }
    Assert-SubmissionPackages $submission $deployment.payload
    if ($submission.status -eq 'Published') { Complete-Deployment $deployment $submission; return }
    if ($submission.status -ne 'PendingCommit') {
        if ($checkpoint.Stage -notin @('CommitRequested', 'CommitAccepted') -or $submission.status -notin @('CommitStarted', 'PreProcessing', 'Certification', 'Release', 'PendingPublication', 'Publishing')) { throw "Unexpected Store state: $($submission.status)." }
        Set-DeploymentStage $deployment 'CommitAccepted' $submission.id
        return
    }
    if ($checkpoint.Stage -in @('CommitRequested', 'CommitAccepted')) { throw 'Commit outcome remains uncertain; monitor without replaying commit.' }
    if ($checkpoint.Stage -eq 'Uploaded' -or
        ($checkpoint.Stage -eq 'MetadataRequested' -and (Get-SettingsHash $submission) -ceq $deployment.payload.baselineSettingsHash)) {
        if ((Get-SettingsHash $submission) -cne $deployment.payload.baselineSettingsHash) { throw 'Draft settings changed before metadata update.' }
        Set-ListingMetadata $submission
        if ((Get-SettingsHash $submission) -cne $deployment.payload.expectedSettingsHash) { throw 'Listing metadata differs from the recorded deployment.' }
        Set-DeploymentStage $deployment 'MetadataRequested' $submission.id
        Assert-OwnedPending $submission.id
        $null = Invoke-HostedStoreApi -Kind Update -SubmissionId $submission.id -Body $submission
        $submission = Get-CliSubmission $checkpoint.SubmissionId
    }
    if ($submission.id -cne $checkpoint.SubmissionId -or (Get-SettingsHash $submission) -cne $deployment.payload.expectedSettingsHash) { throw 'Metadata outcome differs from the expected update; do not replay the write.' }
    Assert-SubmissionPackages $submission $deployment.payload
    Set-DeploymentStage $deployment 'MetadataUpdated' $submission.id
    Assert-OwnedPending $submission.id
    Set-DeploymentStage $deployment 'CommitRequested' $submission.id
    $result = Invoke-HostedStoreApi -Kind Commit -SubmissionId $submission.id
    if ($result.status -cne 'CommitStarted') { throw 'Commit outcome is uncertain; monitor without repeating the write.' }
    $committed = Get-CliSubmission $submission.id
    if ($committed.id -cne $submission.id) { throw 'Commit outcome refers to a different submission; inspect without replaying.' }
    Set-DeploymentStage $deployment 'CommitAccepted' $submission.id
    Write-Host 'Commit accepted; dispatch the status operation to confirm publication. Do not upload again.'
    return
}
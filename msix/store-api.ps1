#Requires -Version 5.1
Add-Type -AssemblyName System.Net.Http

function ConvertTo-Base64Url([byte[]]$Bytes) {
    return [Convert]::ToBase64String($Bytes).TrimEnd('=').Replace('+', '-').Replace('/', '_')
}

function New-ClientAssertion(
    [Security.Cryptography.X509Certificates.X509Certificate2]$Certificate,
    [Security.Cryptography.RSA]$Key,
    [string]$Audience,
    [string]$ApplicationId
) {
    $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    $header = @{ alg = 'RS256'; typ = 'JWT'; x5t = (ConvertTo-Base64Url $Certificate.GetCertHash()) }
    $claims = @{
        aud = $Audience
        iss = $ApplicationId
        sub = $ApplicationId
        jti = [guid]::NewGuid().ToString('D')
        nbf = $now - 60
        exp = $now + 300
    }
    $encodedHeader = ConvertTo-Base64Url ([Text.Encoding]::UTF8.GetBytes(($header | ConvertTo-Json -Compress)))
    $encodedClaims = ConvertTo-Base64Url ([Text.Encoding]::UTF8.GetBytes(($claims | ConvertTo-Json -Compress)))
    $unsigned = "$encodedHeader.$encodedClaims"
    try {
        $signature = $Key.SignData(
            [Text.Encoding]::UTF8.GetBytes($unsigned),
            [Security.Cryptography.HashAlgorithmName]::SHA256,
            [Security.Cryptography.RSASignaturePadding]::Pkcs1
        )
    } catch [Security.Cryptography.CryptographicException] {
        throw 'Certificate RSA signing failed. Verify private-key access for the current Windows user.'
    }
    return "$unsigned.$(ConvertTo-Base64Url $signature)"
}

function Get-JsonProperty($Object, [string]$Name, [switch]$Optional) {
    if ($null -eq $Object -or $Object.GetType() -ne [System.Management.Automation.PSCustomObject]) {
        throw 'Unexpected JSON object shape in Store access response.'
    }
    $property = $Object.PSObject.Properties[$Name]
    if ($null -eq $property) {
        if ($Optional) { return $null }
        throw "Missing required response property: $Name."
    }
    return ,$property.Value
}

function Get-SubmissionId($Application, [string]$PropertyName) {
    $reference = Get-JsonProperty $Application $PropertyName -Optional
    if ($null -eq $reference) { return $null }
    $id = Get-JsonProperty $reference 'id'
    if ($id -isnot [string] -or $id -notmatch '\A[0-9]{1,32}\z') {
        throw 'Unexpected submission reference ID in application response.'
    }
    # Never follow resourceLocation or upload URLs supplied by the service.
    return $id
}

function Get-SubmissionSummary($Submission, [string]$ExpectedId, [string]$Kind) {
    $id = Get-JsonProperty $Submission 'id'
    $status = Get-JsonProperty $Submission 'status'
    $packages = Get-JsonProperty $Submission 'applicationPackages'
    if ($id -isnot [string] -or $id -cne $ExpectedId) {
        throw 'Submission response identity does not match the requested submission.'
    }
    if ($status -isnot [string] -or $status -notmatch '\A[A-Za-z][A-Za-z0-9]{0,79}\z') {
        throw 'Unexpected submission status in Store response.'
    }
    if ($packages -isnot [array]) { throw 'Unexpected submission package array in Store response.' }
    $versions = @(
        foreach ($package in $packages) {
            $version = Get-JsonProperty $package 'version'
            if ($version -isnot [string] -or $version -notmatch '\A[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}\.[0-9]{1,5}\z' -or
                @($version.Split('.') | Where-Object { [int]$_ -gt 65535 }).Count -gt 0) {
                throw 'Unexpected package version in Store response.'
            }
            $version
        }
    )
    return [pscustomobject]@{
        Kind = $Kind
        Id = $id
        Status = $status
        PackageVersions = @($versions | Sort-Object -Unique)
    }
}

function Invoke-StoreAccessRequest(
    [Net.Http.HttpClient]$Client,
    [ValidateSet('Token', 'Application', 'Submission', 'Status', 'Create', 'Update', 'Commit', 'Delete')]
    [string]$Kind,
    [string]$Tenant,
    [string]$ApplicationId,
    [string]$Assertion,
    [string]$AccessToken,
    [ValidatePattern('\A[0-9]{1,32}\z')]
    [string]$SubmissionId,
    [string]$JsonBody,
    [switch]$PermitMutation
) {
    $request = $null
    $response = $null
    $body = $null
    $json = $null
    $form = $null
    $endpoint = 'https://manage.devcenter.microsoft.com/v1.0/my/applications/9P7D2CC6Q9DH'
    $method = [Net.Http.HttpMethod]::Get
    if ($Kind -in @('Create', 'Update', 'Commit', 'Delete') -and -not $PermitMutation) {
        throw 'Store mutation was not enabled for this request.'
    }
    if ($JsonBody -and $Kind -ne 'Update') { throw 'Request bodies are only supported for submission updates.' }
    if ($Kind -eq 'Token') {
        if ($Tenant -notmatch '\A[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\z') {
            throw 'Invalid token tenant identifier.'
        }
        $endpoint = "https://login.microsoftonline.com/$Tenant/oauth2/token"
        $method = [Net.Http.HttpMethod]::Post
    } elseif ($Kind -eq 'Create') {
        $endpoint += '/submissions'
        $method = [Net.Http.HttpMethod]::Post
    } elseif ($Kind -in @('Submission', 'Status', 'Update', 'Commit', 'Delete')) {
        if ([string]::IsNullOrEmpty($SubmissionId)) { throw 'A submission ID is required.' }
        $endpoint += "/submissions/$SubmissionId"
        if ($Kind -eq 'Status') { $endpoint += '/status' }
        if ($Kind -eq 'Delete') { $method = [Net.Http.HttpMethod]::Delete }
        if ($Kind -eq 'Update') {
            if ([string]::IsNullOrWhiteSpace($JsonBody)) { throw 'An update body is required.' }
            $method = [Net.Http.HttpMethod]::Put
        }
        if ($Kind -eq 'Commit') {
            $endpoint += '/commit'
            $method = [Net.Http.HttpMethod]::Post
        }
    }
    try {
        $request = [Net.Http.HttpRequestMessage]::new($method, $endpoint)
        $request.Headers.Accept.ParseAdd('application/json')
        if ($Kind -eq 'Token') {
            $form = [Collections.Generic.Dictionary[string, string]]::new()
            $form.Add('client_id', $ApplicationId)
            $form.Add('resource', 'https://manage.devcenter.microsoft.com')
            $form.Add('grant_type', 'client_credentials')
            $form.Add('client_assertion_type', 'urn:ietf:params:oauth:client-assertion-type:jwt-bearer')
            $form.Add('client_assertion', $Assertion)
            $request.Content = [Net.Http.FormUrlEncodedContent]::new($form)
        } else {
            $request.Headers.Authorization = [Net.Http.Headers.AuthenticationHeaderValue]::new('Bearer', $AccessToken)
            if ($Kind -eq 'Update') {
                $request.Content = [Net.Http.StringContent]::new($JsonBody, [Text.Encoding]::UTF8, 'application/json')
            }
        }
        try {
            $response = $Client.SendAsync($request).GetAwaiter().GetResult()
        } catch [Net.Http.HttpRequestException] {
            throw "Store $Kind request transport failed. Check network, TLS and proxy configuration."
        } catch [OperationCanceledException] {
            throw "Store $Kind request timed out or was cancelled."
        }
        if (-not $response.IsSuccessStatusCode) {
            $status = [int]$response.StatusCode
            throw "Store $Kind request failed (HTTP $status). Redirects are not followed. Check certificate registration, directory and Partner Center application permissions; no response body is logged."
        }
        if ($Kind -eq 'Delete') { return }
        if ($null -eq $response.Content.Headers.ContentType -or
            $response.Content.Headers.ContentType.MediaType -ne 'application/json') {
            throw "Expected JSON response for Store $Kind."
        }
        $body = $response.Content.ReadAsStringAsync().GetAwaiter().GetResult()
        try {
            $json = ConvertFrom-Json -InputObject $body -ErrorAction Stop
        } catch [ArgumentException] {
            throw "Invalid JSON response for Store $Kind; response body suppressed."
        } catch [InvalidOperationException] {
            throw "Unsupported JSON response for Store $Kind; response body suppressed."
        }
        if ($null -eq $json -or $json.GetType() -ne [System.Management.Automation.PSCustomObject]) {
            throw "Expected a JSON object for Store $Kind."
        }
        return $json
    } finally {
        if ($null -ne $response) { $response.Dispose() }
        if ($null -ne $request) { $request.Dispose() }
        if ($null -ne $form) { $form.Clear() }
        $Assertion = $null
        $AccessToken = $null
        $body = $null
        $json = $null
        $JsonBody = $null
    }
}

function New-StoreHttpClient([int]$TimeoutSeconds = 30) {
    $handler = [Net.Http.HttpClientHandler]::new()
    $handler.AllowAutoRedirect = $false
    $handler.UseCookies = $false
    $handler.UseDefaultCredentials = $false
    $client = [Net.Http.HttpClient]::new($handler)
    $client.Timeout = [TimeSpan]::FromSeconds($TimeoutSeconds)
    $client.MaxResponseContentBufferSize = 16MB
    return $client
}

function New-StoreApiSession {
param(
    [Parameter(Mandatory = $true)]
    [ValidatePattern('\A[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\z')]
    [ValidateScript({ [guid]$_ -ne [guid]::Empty })][string]$TenantId,
    [Parameter(Mandatory = $true)]
    [ValidatePattern('\A[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\z')]
    [ValidateScript({ [guid]$_ -ne [guid]::Empty })][string]$ClientId,
    [Parameter(Mandatory = $true)]
    [ValidatePattern('\A[0-9a-fA-F]{40}\z')][string]$CertificateThumbprint,
    [switch]$PermitMutation
)
$certificate = $null
$key = $null
$client = $null
$assertion = $null
$tokenResponse = $null
$accessToken = $null
$success = $false
$originalSecurityProtocol = [Net.ServicePointManager]::SecurityProtocol
try {
    $certificatePath = "Cert:\CurrentUser\My\$($CertificateThumbprint.ToUpperInvariant())"
    if (-not (Test-Path -LiteralPath $certificatePath)) {
        throw 'Certificate not found in CurrentUser\My. Run as the Windows user who owns the approved private key.'
    }
    $certificate = Get-Item -LiteralPath $certificatePath
    $now = [DateTime]::UtcNow
    if ($certificate.NotBefore.ToUniversalTime() -gt $now -or $certificate.NotAfter.ToUniversalTime() -le $now) {
        throw 'Certificate is not currently valid. Register a rotated public certificate before retrying.'
    }
    if (-not $certificate.HasPrivateKey) { throw 'Certificate has no private key in CurrentUser\My.' }
    try {
        $key = [Security.Cryptography.X509Certificates.RSACertificateExtensions]::GetRSAPrivateKey($certificate)
    } catch [Security.Cryptography.CryptographicException] {
        throw 'Cannot open the certificate private key. Check current-user access to the approved RSA key.'
    }
    if ($null -eq $key -or $key.KeySize -lt 2048) {
        throw 'Certificate must have an accessible RSA private key of at least 2048 bits.'
    }

    $tokenEndpoint = "https://login.microsoftonline.com/$TenantId/oauth2/token"
    $assertion = New-ClientAssertion $certificate $key $tokenEndpoint $ClientId
    $client = New-StoreHttpClient
    [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    $tokenResponse = Invoke-StoreAccessRequest -Client $client -Kind Token -Tenant $TenantId -ApplicationId $ClientId -Assertion $assertion
    $assertion = $null
    $tokenType = Get-JsonProperty $tokenResponse 'token_type'
    $accessToken = Get-JsonProperty $tokenResponse 'access_token'
    if ($tokenType -isnot [string] -or $tokenType -ine 'Bearer' -or $accessToken -isnot [string] -or
        $accessToken.Length -gt 32768 -or $accessToken -notmatch '\A[A-Za-z0-9._~+/-]+=*\z') {
        throw 'Unexpected OAuth token response shape; response suppressed.'
    }
    $tokenResponse = $null
    $success = $true
    return [pscustomobject]@{
        Client = $client
        AccessToken = $accessToken
        PermitMutation = [bool]$PermitMutation
        OriginalSecurityProtocol = $originalSecurityProtocol
    }
} finally {
    $assertion = $null
    $accessToken = $null
    $tokenResponse = $null
    if (-not $success) {
        if ($null -ne $client) { $client.Dispose() }
        [Net.ServicePointManager]::SecurityProtocol = $originalSecurityProtocol
    }
    if ($null -ne $key) { $key.Dispose() }
    if ($null -ne $certificate) { $certificate.Dispose() }
}
}

function Close-StoreApiSession($Session) {
    if ($null -ne $Session) {
        $Session.AccessToken = $null
        $Session.Client.Dispose()
        [Net.ServicePointManager]::SecurityProtocol = $Session.OriginalSecurityProtocol
    }
}

function Invoke-StoreApi($Session, [string]$Kind, [string]$SubmissionId, [string]$JsonBody) {
    $arguments = @{
        Client = $Session.Client; AccessToken = $Session.AccessToken; Kind = $Kind
        PermitMutation = $Session.PermitMutation
    }
    if ($SubmissionId) { $arguments.SubmissionId = $SubmissionId }
    if ($JsonBody) { $arguments.JsonBody = $JsonBody }
    try { return (Invoke-StoreAccessRequest @arguments) } finally { $JsonBody = $null; $arguments.Clear() }
}

function Get-StoreApplication($Session) {
    $application = Invoke-StoreApi $Session Application
    $applicationId = Get-JsonProperty $application 'id'
    $packageIdentityName = Get-JsonProperty $application 'packageIdentityName'
    $packageFamilyName = Get-JsonProperty $application 'packageFamilyName'
    $primaryName = Get-JsonProperty $application 'primaryName'
    if ($applicationId -isnot [string] -or $applicationId -cne '9P7D2CC6Q9DH') {
        throw 'Application response identity does not match Contrac Store ID.'
    }
    if ($packageIdentityName -isnot [string] -or $packageIdentityName -cne '16459Vivitap.Contrac' -or
        $packageFamilyName -isnot [string] -or $packageFamilyName -cne '16459Vivitap.Contrac_362zmdt8kb3c4') {
        throw 'Application response package identity or family does not match Contrac.'
    }
    if ($primaryName -isnot [string] -or [string]::IsNullOrWhiteSpace($primaryName) -or
        $primaryName.Length -gt 256 -or $primaryName -match '[\p{Cc}\p{Cf}]') {
        throw 'Unexpected application primaryName in Store response.'
    }
    return $application
}

function Get-StoreAccessSummary($Session) {
    $application = Get-StoreApplication $Session
    $publishedId = Get-SubmissionId $application 'lastPublishedApplicationSubmission'
    $pendingId = Get-SubmissionId $application 'pendingApplicationSubmission'
    $summaries = @(
        foreach ($reference in @(
            @{ Kind = 'Published'; Id = $publishedId },
            @{ Kind = 'Pending'; Id = $pendingId }
        )) {
            if ($null -ne $reference.Id) {
                $submission = Invoke-StoreApi $Session Submission $reference.Id
                Get-SubmissionSummary $submission $reference.Id $reference.Kind
                $submission = $null
            }
        }

    )
    [pscustomobject]@{
        ApplicationId = $application.id
        PrimaryName = $application.primaryName
        PublishedSubmissionId = $publishedId
        PendingSubmissionId = $pendingId
        Submissions = $summaries
    }
}

function Get-StoreStatusSummary($Session, [string]$SubmissionId) {
            $response = Invoke-StoreApi $Session Status $SubmissionId
            $status = Get-JsonProperty $response 'status'
            if ($status -isnot [string] -or $status -notmatch '\A[A-Za-z][A-Za-z0-9]{0,79}\z') {
                throw 'Unexpected submission status.'
            }
            $details = Get-JsonProperty $response 'statusDetails'
            $errors = Get-JsonProperty $details 'errors'
            $warnings = Get-JsonProperty $details 'warnings'
            if ($errors -isnot [array] -or $warnings -isnot [array]) { throw 'Unexpected status detail arrays.' }
            # Descriptions and certification report links can contain private URLs.
            $codes = @(
                foreach ($errorItem in $errors) {
                    $code = Get-JsonProperty $errorItem 'code'
                    if ($code -isnot [string] -or $code -notmatch '\A[A-Za-z0-9_.-]{1,100}\z') {
                        'UnrecognizedCode'
                    } else { $code }
                }
            )
            $messages = @(
                foreach ($errorItem in $errors) {
                    $message = Get-JsonProperty $errorItem 'details' -Optional
                    if ($message -is [string]) {
                        $message = $message -replace '(?i)https?://[^\s<>"'']+', '[URL redacted]'
                        $message = $message -replace '(?i)(sig|token|password|secret|authorization)\s*[:=]\s*[^\s,;]+', '$1=[redacted]'
                        $message = $message -replace '[\p{Cc}\p{Cf}]', ' '
                        $message.Substring(0, [Math]::Min(2048, $message.Length))
                    }
                }
            )
            return [pscustomobject]@{
                ApplicationId = '9P7D2CC6Q9DH'
                SubmissionId = $SubmissionId
                Status = $status
                ErrorCount = $errors.Count
                ErrorCodes = $codes
                ErrorMessages = $messages
                WarningCount = $warnings.Count
            }
        }

        function Assert-StoreBlobUri([string]$SasUrl) {
            $uri = $null
            if (-not [uri]::TryCreate($SasUrl, [UriKind]::Absolute, [ref]$uri) -or
                $uri.Scheme -cne 'https' -or $uri.Port -ne 443 -or $uri.UserInfo -or $uri.Fragment -or
                $uri.DnsSafeHost -notmatch '\A[a-z0-9]{3,24}\.blob\.core\.windows\.net\z' -or
                $uri.AbsolutePath -notmatch '\A/[^/]+/.+\z') {
                throw 'Upload destination is not an approved HTTPS Azure blob endpoint; URL suppressed.'
            }
            $query = @{}
            foreach ($part in $uri.Query.TrimStart('?').Split('&')) {
                $pair = $part.Split([char[]]@('='), 2)
                if ($pair.Count -ne 2 -or $query.ContainsKey($pair[0])) { throw 'Invalid upload SAS query; URL suppressed.' }
                $query[$pair[0]] = [uri]::UnescapeDataString($pair[1])
            }
            $expiry = [DateTimeOffset]::MinValue
            if (-not $query.ContainsKey('sr') -or $query.sr -cne 'b' -or
                -not $query.ContainsKey('sig') -or [string]::IsNullOrWhiteSpace($query.sig) -or
                -not $query.ContainsKey('sp') -or $query.sp -cnotmatch 'w' -or
                -not $query.ContainsKey('se') -or
                -not [DateTimeOffset]::TryParse($query.se, [ref]$expiry) -or $expiry -le [DateTimeOffset]::UtcNow) {
                throw 'Upload SAS is missing valid blob write permission or has expired; URL suppressed.'
            }
        }

        function Send-StorePackageZip([string]$SasUrl, [string]$ZipPath, [string]$ExpectedSha256) {
            Assert-StoreBlobUri $SasUrl
            if ($ExpectedSha256 -notmatch '\A[0-9a-fA-F]{64}\z') { throw 'An approved upload ZIP hash is required.' }
            $client = $null
            $request = $null
            $response = $null
            $stream = $null
            try {
                # A separate no-redirect client never receives Store Authorization headers.
                $client = New-StoreHttpClient -TimeoutSeconds 300
                $request = [Net.Http.HttpRequestMessage]::new([Net.Http.HttpMethod]::Put, $SasUrl)
                $request.Headers.Add('x-ms-blob-type', 'BlockBlob')
                $request.Headers.Add('x-ms-version', '2021-12-02')
                $stream = [IO.File]::Open($ZipPath, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
                $sha = [Security.Cryptography.SHA256]::Create()
                try { $actualHash = ([BitConverter]::ToString($sha.ComputeHash($stream))).Replace('-', '') }
                finally { $sha.Dispose() }
                if ($actualHash -ine $ExpectedSha256) { throw 'Upload ZIP changed after package verification.' }
                $stream.Position = 0
                $request.Content = [Net.Http.StreamContent]::new($stream)
                $request.Content.Headers.ContentType = [Net.Http.Headers.MediaTypeHeaderValue]::new('application/zip')
                try {
                    $response = $client.SendAsync($request).GetAwaiter().GetResult()
                } catch [Net.Http.HttpRequestException] {
                    throw 'Azure blob upload transport failed; SAS URL and response suppressed. Do not retry automatically.'
                } catch [OperationCanceledException] {
                    throw 'Azure blob upload timed out; outcome is uncertain. Do not retry automatically.'
                }
                if ([int]$response.StatusCode -ne 201) {
                    throw "Azure blob upload failed (HTTP $([int]$response.StatusCode)); SAS URL and response suppressed. Redirects are not followed."
                }
            } finally {
                if ($null -ne $response) { $response.Dispose() }
                if ($null -ne $request) { $request.Dispose() }
                if ($null -ne $stream) { $stream.Dispose() }
                if ($null -ne $client) { $client.Dispose() }
                $SasUrl = $null
            }
        }

param(
    [Parameter(Mandatory)]
    [string]$Artifact
)

$ErrorActionPreference = 'Stop'
$cert = $env:CLEARDESK_SIGN_CERT
if (!$cert -or !(Test-Path -LiteralPath $cert -PathType Leaf)) {
    throw 'Set CLEARDESK_SIGN_CERT to the code-signing PFX file.'
}
$signtool = (Get-Command signtool.exe -CommandType Application).Source
$timestamp = $env:CLEARDESK_SIGN_TIMESTAMP_URL
if (!$timestamp) { $timestamp = 'http://timestamp.digicert.com' }

$signArgs = @('sign', '/fd', 'sha256', '/tr', $timestamp, '/td', 'sha256', '/f', $cert)
if ($env:CLEARDESK_SIGN_PASSWORD) { $signArgs += @('/p', $env:CLEARDESK_SIGN_PASSWORD) }
& $signtool @signArgs $Artifact
if ($LASTEXITCODE -ne 0) { throw "Code signing failed ($LASTEXITCODE)" }
& $signtool verify /pa $Artifact
if ($LASTEXITCODE -ne 0) { throw "Code signature verification failed ($LASTEXITCODE)" }

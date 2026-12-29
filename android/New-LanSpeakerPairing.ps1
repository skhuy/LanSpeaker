param(
    [string]$LanSpeakerDirectory,
    [ValidateRange(1, 65534)][int]$HttpPort = 8765
)

$ErrorActionPreference = 'Stop'
if (!$LanSpeakerDirectory) {
    $listener = Get-NetTCPConnection -State Listen -LocalPort $HttpPort -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (!$listener) { throw "Start LanSpeaker on HTTP port $HttpPort before generating a pairing address." }
    $process = Get-Process -Id $listener.OwningProcess
    if ($process.ProcessName -notin 'LanSpeaker', 'lan-speaker') {
        throw "Port $HttpPort is not serving LanSpeaker."
    }
    $LanSpeakerDirectory = Split-Path -Parent $process.Path
}

$info = Invoke-RestMethod "http://127.0.0.1:$HttpPort/api/info"
$url = [uri]$info.https_url
if ($url.Scheme -ne 'https') { throw 'The Windows console did not return an HTTPS address.' }
$certificateFile = Join-Path $LanSpeakerDirectory 'lan-speaker-cert.pem'
$pem = Get-Content -LiteralPath $certificateFile -Raw
$encoded = $pem -replace '-----BEGIN CERTIFICATE-----|-----END CERTIFICATE-----|\s', ''
$der = [Convert]::FromBase64String($encoded)
$hash = [Security.Cryptography.SHA256]::Create()
try {
    $fingerprint = [BitConverter]::ToString($hash.ComputeHash($der)).Replace('-', '').ToLowerInvariant()
    "$($url.GetLeftPart([UriPartial]::Authority))/#sha256=$fingerprint"
} finally {
    $hash.Dispose()
}

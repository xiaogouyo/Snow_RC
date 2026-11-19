param(
    [Parameter(Mandatory)]
    [string]$Origin,
    [string]$ClientPath = (Join-Path $PSScriptRoot '../target/debug/snowrc.exe'),
    [switch]$RelayOnly
)

$ErrorActionPreference = 'Stop'
if (!$env:SNOWRC_ACCESS_CODE) { throw 'Set SNOWRC_ACCESS_CODE first.' }
$client = (Resolve-Path -LiteralPath $ClientPath).Path
$folder = Join-Path ([IO.Path]::GetTempPath()) ('snowrc-pilot-' + [guid]::NewGuid().ToString('N'))
New-Item -Path $folder -ItemType Directory | Out-Null
$email = 'deploy-check-' + [guid]::NewGuid().ToString('N') + '@example.test'
$password = [Convert]::ToHexString([Security.Cryptography.RandomNumberGenerator]::GetBytes(24))
$headers = @{ 'X-Snowrc-Access' = $env:SNOWRC_ACCESS_CODE }

function Invoke-PilotRpc($Request) {
    Invoke-RestMethod -Method Post -Uri "$Origin/v1/rpc" -Headers $headers -ContentType 'application/json' -Body ($Request | ConvertTo-Json -Compress) -TimeoutSec 10
}

$originalRelay = $env:SNOWRC_TEST_RELAY_ONLY
try {
    $unauthorized = Invoke-WebRequest -Method Post -Uri "$Origin/v1/rpc" -ContentType 'application/json' -Body '{"op":"devices"}' -SkipHttpErrorCheck -TimeoutSec 10
    if ($unauthorized.StatusCode -ne 404) { throw "Expected 404 without the pilot access code." }
    Invoke-PilotRpc @{ op = 'register'; email = $email; password = $password } | Out-Null
    Write-Output "Created disposable test account: $email"
    $caller = Invoke-PilotRpc @{ op = 'login'; email = $email; password = $password; name = 'Test caller' }
    $target = Invoke-PilotRpc @{ op = 'login'; email = $email; password = $password; name = 'Test target' }
    $callerPath = Join-Path $folder 'caller.json'
    $targetPath = Join-Path $folder 'target.json'
    @{ server = "$Origin/v1/rpc"; credentials = $caller } | ConvertTo-Json -Compress | Set-Content -LiteralPath $callerPath
    @{ server = "$Origin/v1/rpc"; credentials = $target } | ConvertTo-Json -Compress | Set-Content -LiteralPath $targetPath

    $devices = & $client --server $Origin --profile $callerPath devices
    if ($LASTEXITCODE -or ($devices -join ' ') -notmatch [regex]::Escape($target.device)) { throw 'Device listing failed.' }
    & $client --server $Origin --profile $targetPath trust $caller.device
    if ($LASTEXITCODE) { throw 'Device authorization failed.' }
    $paths = if ($RelayOnly) { @('1') } else { @('0', '1') }
    foreach ($relay in $paths) {
        $env:SNOWRC_TEST_RELAY_ONLY = $relay
        $hostError = Join-Path $folder "host-$relay.err"
        $hostProcess = Start-Process -FilePath $client -ArgumentList "--server $Origin --profile `"$targetPath`" host --unattended" -WindowStyle Hidden -PassThru -RedirectStandardError $hostError -RedirectStandardOutput (Join-Path $folder "host-$relay.out")
        try {
            & $client --server $Origin --profile $callerPath connect $target.device --unattended
            if ($LASTEXITCODE) {
                Get-Content -LiteralPath $hostError
                Get-ChildItem -LiteralPath $folder -Filter '*.diagnostics.log' | Get-Content | ForEach-Object { $_ -replace '^session=[^ ]+ ', '' }
                throw "Data-channel probe failed (relay-only=$relay)."
            }
            $diagnostic = Get-Content -LiteralPath (Join-Path $folder 'caller.diagnostics.log') -Tail 1
            if ($relay -eq '1' -and $diagnostic -notmatch 'path=relay$') { throw 'Forced relay did not use TURN.' }
            Write-Output ($diagnostic -replace '^session=[^ ]+ ', '')
        } finally {
            if (!$hostProcess.HasExited) { Stop-Process -Id $hostProcess.Id }
            $hostProcess.WaitForExit()
        }
    }
    & $client --server $Origin --profile $targetPath revoke $caller.device
    if ($LASTEXITCODE) { throw 'Device revocation failed.' }
} finally {
    $env:SNOWRC_TEST_RELAY_ONLY = $originalRelay
    Get-ChildItem -LiteralPath $folder -File | Remove-Item -Force
    Remove-Item -LiteralPath $folder
}

param(
    [Parameter(Mandatory=$true)][ValidatePattern('^v[0-9]+\.[0-9]+\.[0-9]+$')][string]$Version,
    [UInt64]$AssetId=0
)
# Run only after the matching GitHub release and executable are public.
$ErrorActionPreference='Stop'
$repoRoot=Split-Path -Parent $PSScriptRoot
$existingFeed=Join-Path $repoRoot 'updates/latest.json'
if(Test-Path -LiteralPath $existingFeed){
    $policy=Get-Content -LiteralPath $existingFeed -Raw | ConvertFrom-Json
    if($policy.manual_upgrade -and $policy.manual_upgrade.version -eq $Version){
        throw "$Version requires a full installer; in-app update publication is disabled."
    }
}
$name="SnowRC-$Version-windows-x64.exe"
$binary=Join-Path $repoRoot "target/releases/$Version/$name"
$item=Get-Item -LiteralPath $binary
if($item.Length -le 0 -or $item.Length -gt 128MB){throw 'Invalid update binary size'}
$feed=@{
    schema=1
    version=$Version
    windows_x64=@{
        url="https://github.com/xiaogouyo/Snow_RC/releases/download/$Version/$name"
        size=$item.Length
        sha256=(Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash.ToLowerInvariant()
        asset_id=$AssetId
    }
}|ConvertTo-Json -Depth 4
$folder=Join-Path $repoRoot 'updates'
New-Item -ItemType Directory -Path $folder -Force | Out-Null
[IO.File]::WriteAllText((Join-Path $folder 'latest.json'),$feed+"`n",[Text.UTF8Encoding]::new($false))
git -C $repoRoot add -- updates/latest.json
if($LASTEXITCODE -ne 0){throw 'Could not stage update metadata'}
git -C $repoRoot diff --cached --quiet -- updates/latest.json
if($LASTEXITCODE -eq 1){
    git -C $repoRoot commit --only -m "Publish static update metadata for $Version" -- updates/latest.json
    if($LASTEXITCODE -ne 0){throw 'Could not commit update metadata'}
}elseif($LASTEXITCODE -ne 0){throw 'Could not inspect update metadata'}
git -C $repoRoot push origin HEAD:refs/heads/main
if($LASTEXITCODE -ne 0){throw 'Could not push update metadata'}
"Static release metadata published: $Version"

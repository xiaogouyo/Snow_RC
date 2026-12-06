param([string]$AppPath,[switch]$SkipAppBuild,[string]$OutputDirectory,[string]$CliPath)
$ErrorActionPreference='Stop'
$repoRoot=Split-Path -Parent $PSScriptRoot
$version=[regex]::Match([IO.File]::ReadAllText((Join-Path $repoRoot 'Cargo.toml')),'(?m)^version = "([^"]+)"').Groups[1].Value
if(!$version){throw 'Version not found'}
if(!$AppPath){$AppPath=Join-Path $repoRoot 'target/release/snowrc.exe'}
if(!$SkipAppBuild){
    $env:Path="$HOME\.cargo\bin;$env:Path"
    & cargo build --manifest-path (Join-Path $repoRoot 'Cargo.toml') --locked --release --features desktop --bin snowrc --bin snowrc-cli
    if($LASTEXITCODE -ne 0){throw 'Rust application build failed'}
}
if(!$CliPath){$CliPath=Join-Path $repoRoot 'target/release/snowrc-cli.exe'}
if(!(Test-Path -LiteralPath $CliPath)){throw 'Build snowrc-cli.exe first, or pass -CliPath'}
$cliHash=(Get-FileHash -LiteralPath $CliPath -Algorithm SHA256).Hash.ToLowerInvariant()
$compiler=Join-Path $env:WINDIR 'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
if(!(Test-Path -LiteralPath $compiler)){throw 'Windows .NET Framework compiler is required'}
$work=Join-Path $repoRoot "target/installer/v$version"
$release=if($OutputDirectory){[IO.Path]::GetFullPath($OutputDirectory)}else{Join-Path $repoRoot "target/releases/v$version"}
New-Item -ItemType Directory -Path $work,$release -Force | Out-Null
$payload=Join-Path $work 'SnowRC.exe.gz'
$inputStream=[IO.File]::OpenRead($AppPath)
$outputStream=[IO.File]::Create($payload)
try {
    $gzip=[IO.Compression.GZipStream]::new($outputStream,[IO.Compression.CompressionLevel]::Optimal,$true)
    try{$inputStream.CopyTo($gzip)}finally{$gzip.Dispose()}
}finally{$inputStream.Dispose();$outputStream.Dispose()}
$appHash=(Get-FileHash -LiteralPath $AppPath -Algorithm SHA256).Hash.ToLowerInvariant()
$appSize=(Get-Item -LiteralPath $AppPath).Length
$buildInfo=Join-Path $work 'BuildInfo.cs'
function Write-BuildInfo([string]$uninstallerHash){
    $content='namespace SnowRC.Setup {internal static class BuildInfo {internal const string Version="'+$version+'";internal const string PayloadHash="'+$appHash+'";internal const long PayloadSize='+$appSize+'L;internal const string CliHash="'+$cliHash+'";internal const string UninstallerHash="'+$uninstallerHash+'";}}'
    [IO.File]::WriteAllText($buildInfo,$content,[Text.UTF8Encoding]::new($false))
}
Write-BuildInfo 'not-used-by-uninstaller'
$core=Join-Path $repoRoot 'installer/InstallerCore.cs'
$uninstaller=Join-Path $work 'Uninstall.exe'
& $compiler /nologo /codepage:65001 /target:winexe /platform:x64 /optimize+ "/out:$uninstaller" "/win32icon:$(Join-Path $repoRoot 'installer/assets/icon.ico')" "/win32manifest:$(Join-Path $repoRoot 'installer/app.manifest')" /reference:System.Core.dll /reference:System.Windows.Forms.dll $core $buildInfo (Join-Path $repoRoot 'installer/Uninstall.cs')
if($LASTEXITCODE -ne 0){throw 'Uninstaller compilation failed'}
Write-BuildInfo ((Get-FileHash -LiteralPath $uninstaller -Algorithm SHA256).Hash.ToLowerInvariant())
$setup=Join-Path $release "SnowRC-v$version-windows-x64-setup.exe"
$arguments=@('/nologo','/codepage:65001','/target:winexe','/platform:x64','/optimize+',"/out:$setup","/win32icon:$(Join-Path $repoRoot 'installer/assets/icon.ico')","/win32manifest:$(Join-Path $repoRoot 'installer/app.manifest')",'/reference:System.Core.dll','/reference:System.Xaml.dll','/reference:System.Windows.Forms.dll')
foreach($library in @('PresentationFramework','PresentationCore','WindowsBase')){$arguments+="/reference:$(Join-Path $env:WINDIR "Microsoft.NET/Framework64/v4.0.30319/WPF/$library.dll")"}
$arguments+=@("/resource:$CliPath,SnowRC.Cli","/resource:$payload,SnowRC.Payload","/resource:$uninstaller,SnowRC.Uninstaller","/resource:$(Join-Path $repoRoot 'installer/Installer.xaml'),SnowRC.Layout","/resource:$(Join-Path $repoRoot 'installer/assets/character.png'),SnowRC.Character","/resource:$(Join-Path $repoRoot 'installer/assets/logo.png'),SnowRC.Logo",$core,$buildInfo,(Join-Path $repoRoot 'installer/Program.cs'),(Join-Path $repoRoot 'installer/InstallerTests.cs'))
& $compiler @arguments
if($LASTEXITCODE -ne 0){throw 'Installer compilation failed'}
$verify=Start-Process -FilePath $setup -ArgumentList '--verify-payload' -WindowStyle Hidden -PassThru -Wait
if($verify.ExitCode -ne 0){throw 'Embedded payload SHA256 verification failed'}
Get-Item -LiteralPath $setup | Select-Object FullName,Length

[CmdletBinding()]
param(
    [string]$Sdk = $env:ANDROID_HOME,
    [string]$Ndk = $env:ANDROID_NDK_HOME,
    [string]$Jdk = $env:JAVA_HOME,
    [ValidateSet('x86_64','arm64-v8a')][string]$Abi = 'x86_64',
    [string]$OutputDir = (Join-Path $PSScriptRoot '../../target/android-apk'),
    [string]$CargoTargetDir = (Join-Path $PSScriptRoot '../../target'),
    [string]$BuildTools = '36.0.0',
    [int]$CompileSdk = 36,
    [switch]$Release,
    [ValidateRange(0,2100000000)][int]$VersionCode = 0,
    [string]$Keystore,
    [string]$KeyAlias,
    [string]$ExpectedCertificate
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Invoke-Checked($Program, [string[]]$Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE) { throw "$Program exited with code $LASTEXITCODE" }
}
function Get-RequiredFile($File) {
    if (!(Test-Path -LiteralPath $File -PathType Leaf)) { throw "Required file missing: $File" }
    (Resolve-Path -LiteralPath $File).Path
}

function Normalize-Certificate([string]$Digest) {
    ($Digest -replace '[:\s]', '').ToLowerInvariant()
}

if (!$Sdk -or !$Ndk -or !$Jdk) { throw 'Supply Android SDK, NDK and JDK paths.' }
$repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
$manifest = Join-Path $repo 'crates/yinqidao-android-host/Cargo.toml'
$version = $null
$expected = $null
$signPasswords = @{}
if ($Release) {
    if (!$Keystore -or !$KeyAlias -or !$ExpectedCertificate -or
        !$env:YINQIDAO_ANDROID_KS_PASSWORD -or !$env:YINQIDAO_ANDROID_KEY_PASSWORD) {
        throw 'Release signing requires an existing keystore, alias, pinned SHA-256 certificate and both signing password environment variables.'
    }
    if ($KeyAlias -match '(?i)debug') { throw 'A debug key alias cannot be used for a release.' }
    $Keystore = Get-RequiredFile $Keystore
    $expected = Normalize-Certificate $ExpectedCertificate
    if ($expected -notmatch '^[0-9a-f]{64}$') { throw 'Expected certificate must be a SHA-256 fingerprint.' }
    $version = & python -c 'import pathlib,sys,tomllib; print(tomllib.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))["package"]["version"])' (Join-Path $repo 'Cargo.toml')
    if ($LASTEXITCODE -or $version -notmatch '^(\d{1,3})\.(\d{1,3})\.(\d{1,3})$') {
        throw 'Stable Android builds require a numeric Cargo version.'
    }
    $defaultCode = 1 + [int]$Matches[1] * 1000000 + [int]$Matches[2] * 1000 + [int]$Matches[3]
    if (!$VersionCode) { $VersionCode = $defaultCode }
    # Do not inherit production credentials into Cargo build scripts,
    # compiler invocations or other SDK tools.
    foreach ($name in @('YINQIDAO_ANDROID_KS_PASSWORD','YINQIDAO_ANDROID_KEY_PASSWORD')) {
        $signPasswords[$name] = [Environment]::GetEnvironmentVariable($name)
        [Environment]::SetEnvironmentVariable($name, $null)
    }
}
$profile = if ($Release) { 'release' } else { 'android-dev' }

$target = if ($Abi -eq 'x86_64') { 'x86_64-linux-android' } else { 'aarch64-linux-android' }
$suffix = $target.Replace('-', '_')
$bin = Join-Path $Ndk 'toolchains/llvm/prebuilt/windows-x86_64/bin'
$cc = Get-RequiredFile (Join-Path $bin "${target}26-clang.cmd")
$cxx = Get-RequiredFile (Join-Path $bin "${target}26-clang++.cmd")
$buildToolsDir = Join-Path $Sdk "build-tools/$BuildTools"
$aapt = Get-RequiredFile (Join-Path $buildToolsDir 'aapt2.exe')
$d8 = Get-RequiredFile (Join-Path $buildToolsDir 'lib/d8.jar')
$align = Get-RequiredFile (Join-Path $buildToolsDir 'zipalign.exe')
$signer = Get-RequiredFile (Join-Path $buildToolsDir 'lib/apksigner.jar')
$javac = Get-RequiredFile (Join-Path $Jdk 'bin/javac.exe')
$java = Get-RequiredFile (Join-Path $Jdk 'bin/java.exe')
$keytool = Get-RequiredFile (Join-Path $Jdk 'bin/keytool.exe')
$api = Get-RequiredFile (Join-Path $Sdk "platforms/android-$CompileSdk/android.jar")
$output = [IO.Path]::GetFullPath($OutputDir)
$cargoTarget = [IO.Path]::GetFullPath($CargoTargetDir)
$stage = Join-Path $output ([Guid]::NewGuid().ToString('N'))
$classes = Join-Path $stage 'classes'
$dex = Join-Path $stage 'dex'
$resources = Join-Path $stage 'res/drawable-nodpi'
$null = New-Item -ItemType Directory -Force -Path $classes,$dex,$resources
$environment = @{
    'ANDROID_NDK_HOME' = $Ndk
    'ANDROID_NDK_ROOT' = $Ndk
    "CC_$suffix" = $cc
    "CXX_$suffix" = $cxx
    "AR_$suffix" = (Get-RequiredFile (Join-Path $bin 'llvm-ar.exe'))
    "CARGO_TARGET_$($suffix.ToUpperInvariant())_LINKER" = (Get-RequiredFile (Join-Path $bin 'clang.exe'))
    "CARGO_TARGET_$($suffix.ToUpperInvariant())_RUSTFLAGS" = "-C link-arg=--target=${target}26 -C link-arg=-Wl,-z,max-page-size=16384"
    'PATH' = "$bin;$env:PATH"
}
$oldEnvironment = @{}
Push-Location $repo
try {
    foreach ($key in $environment.Keys) {
        $oldEnvironment[$key] = [Environment]::GetEnvironmentVariable($key)
        [Environment]::SetEnvironmentVariable($key, $environment[$key])
    }
    Invoke-Checked 'cargo' @('+1.99.1','build','--locked','--manifest-path',$manifest,
        '--target',$target,'--profile',$profile,'--target-dir',$cargoTarget)
    $native = Get-RequiredFile (Join-Path $cargoTarget "$target/$profile/libyinqidao_android_host.so")
    Copy-Item -LiteralPath (Get-RequiredFile (Join-Path $repo 'assets/brand/app-icon.png')) -Destination (Join-Path $resources 'yinqidao_icon.png')
    $compiledRes = Join-Path $stage 'resources.zip'
    $unsigned = Join-Path $stage 'unsigned.apk'
    $aligned = Join-Path $stage 'aligned.apk'
    Invoke-Checked $aapt @('compile','--dir',(Join-Path $stage 'res'),'-o',$compiledRes)
    $apkManifest = Join-Path $PSScriptRoot 'AndroidManifest.xml'
    if ($Release) {
        [xml]$manifestDocument = Get-Content -LiteralPath $apkManifest -Raw
        $namespace = 'http://schemas.android.com/apk/res/android'
        $manifestDocument.manifest.SetAttribute('versionName', $namespace, $version)
        $manifestDocument.manifest.SetAttribute('versionCode', $namespace, "$VersionCode")
        $manifestDocument.manifest.application.SetAttribute('debuggable', $namespace, 'false')
        $apkManifest = Join-Path $stage 'AndroidManifest.xml'
        $manifestDocument.Save($apkManifest)
    }
    Invoke-Checked $aapt @('link','-o',$unsigned,'-I',$api,'--manifest',$apkManifest,$compiledRes)
    $sources = @(Get-ChildItem -LiteralPath (Join-Path $PSScriptRoot 'src') -Filter '*.java' -File -Recurse | ForEach-Object FullName)
    Invoke-Checked $javac (@('--release','8','-encoding','UTF-8','-cp',$api,'-d',$classes) + $sources)
    $compiled = @(Get-ChildItem -LiteralPath $classes -Filter '*.class' -File -Recurse | ForEach-Object FullName)
    Invoke-Checked $java (@('-cp',$d8,'com.android.tools.r8.D8','--min-api','26','--lib',$api,'--output',$dex) + $compiled)
    $readelf = Get-RequiredFile (Join-Path $bin 'llvm-readelf.exe')
    $needed = & $readelf -d $native
    if ($LASTEXITCODE) { throw 'Cannot inspect Android native dependencies.' }
    $cxxShared = '-'
    if ($needed -match 'Shared library: \[libc\+\+_shared\.so\]') {
        $cxxShared = Get-RequiredFile (Join-Path $bin "../sysroot/usr/lib/$target/libc++_shared.so")
    }
    $zip = 'import pathlib,sys,zipfile; apk,dex,lib,abi,cxx=sys.argv[1:]; z=zipfile.ZipFile(apk,"a",compression=zipfile.ZIP_DEFLATED); [z.write(p,p.name) for p in pathlib.Path(dex).glob("classes*.dex")]; root=f"lib/{abi}/"; z.write(lib,root+"libyinqidao_android_host.so"); z.write(cxx,root+"libc++_shared.so") if cxx!="-" else None; z.close()'
    Invoke-Checked 'python' @('-c',$zip,$unsigned,$dex,$native,$Abi,$cxxShared)
    Invoke-Checked $align @('-P','16','-f','4',$unsigned,$aligned)
    if ($Release) {
        # Do not put the APK under its publishable name until certificate and
        # manifest checks have passed. Passwords are never command arguments.
        $candidate = Join-Path $stage 'signed.apk'
        try {
            foreach ($name in $signPasswords.Keys) {
                [Environment]::SetEnvironmentVariable($name, $signPasswords[$name])
            }
            Invoke-Checked $java @('-jar',$signer,'sign','--ks',$Keystore,'--ks-key-alias',$KeyAlias,
                '--ks-pass','env:YINQIDAO_ANDROID_KS_PASSWORD','--key-pass','env:YINQIDAO_ANDROID_KEY_PASSWORD',
                '--out',$candidate,$aligned)
        } finally {
            foreach ($name in $signPasswords.Keys) { [Environment]::SetEnvironmentVariable($name, $null) }
            $signPasswords.Clear()
        }
        $verified = & $java -jar $signer verify --verbose --print-certs $candidate
        if ($LASTEXITCODE -or ($verified -match 'certificate DN:.*Android Debug')) {
            throw 'APK signature verification failed or used a debug certificate.'
        }
        $fingerprints = @($verified | ForEach-Object {
            if ($_ -match '^Signer #\d+ certificate SHA-256 digest:\s*(.+)$') {
                Normalize-Certificate $Matches[1]
            }
        })
        if ($fingerprints.Count -ne 1 -or $fingerprints[0] -cne $expected) {
            throw 'APK signer does not match the pinned Android release certificate.'
        }
        $badging = & $aapt dump badging $candidate
        if ($LASTEXITCODE -or ($badging -match '^application-debuggable') -or
            !($badging | Where-Object {
                $_ -like "package: name='io.yinqidao.app' versionCode='$VersionCode' versionName='$version'*"
            })) {
            throw 'Release APK package, version or debuggable flag is incorrect.'
        }
        $apk = Join-Path $output "YinQiDao-android-$Abi.apk"
        Copy-Item -LiteralPath $candidate -Destination $apk -Force
        $digest = (Get-FileHash -LiteralPath $apk -Algorithm SHA256).Hash.ToLowerInvariant()
        [IO.File]::WriteAllText("$apk.sha256", "$digest  $([IO.Path]::GetFileName($apk))"+[char]10, [Text.Encoding]::ASCII)
        Write-Output "Verified Android release certificate SHA-256: $expected"
    } else {
        $key = Join-Path $output 'debug.keystore'
        if (!(Test-Path -LiteralPath $key)) {
            Invoke-Checked $keytool @('-genkeypair','-keystore',$key,'-storepass','android','-keypass','android','-alias','androiddebugkey','-keyalg','RSA','-keysize','2048','-validity','10000','-dname','CN=YinQiDao Android Debug')
        }
        $apk = Join-Path $output "YinQiDao-android-dev-$Abi.apk"
        Invoke-Checked $java @('-jar',$signer,'sign','--ks',$key,'--ks-pass','pass:android','--key-pass','pass:android','--out',$apk,$aligned)
        Invoke-Checked $java @('-jar',$signer,'verify','--verbose',$apk)
    }
    Get-Item -LiteralPath $apk
} finally {
    Pop-Location
    foreach ($key in $oldEnvironment.Keys) {
        [Environment]::SetEnvironmentVariable($key, $oldEnvironment[$key])
    }
}

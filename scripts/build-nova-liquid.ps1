[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$GpuiSource,
    [switch]$Offline,
    [switch]$Test
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$repo = (Resolve-Path -LiteralPath $GpuiSource).Path.Replace('\', '/')
$pin = '565afb556b1ba42f6753c460ad67dca84895c117'
$upstream = 'https://github.com/Chlna6666/Better-Minecraft-Bedrock-Launcher.git'
$patch = Join-Path $root 'patches/gpui-nova-liquid-backdrop.patch'
if (($repo.TrimEnd('/') + '/').StartsWith($root.Replace('\','/').TrimEnd('/')+'/', [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Use a separate GPUI worktree outside the YinQiDao workspace.'
}
$actualPin = git -C $repo rev-parse HEAD
if ($LASTEXITCODE -ne 0 -or $actualPin -ne $pin) { throw "Expected a separate GPUI worktree at $pin" }
git -C $repo apply --reverse --check $patch 2>$null
if ($LASTEXITCODE -ne 0) {
    git -C $repo apply --check $patch
    if ($LASTEXITCODE -ne 0) { throw 'Patch does not match the GPUI worktree. No changes made.' }
    git -C $repo apply $patch
    if ($LASTEXITCODE -ne 0) { throw 'Could not apply the GPUI patch.' }
}
$packages = [ordered]@{
    gpui = 'crates/gpui/gpui'
    gpui_platform = 'crates/gpui/gpui_platform'
    gpui_tokio = 'crates/gpui/gpui_tokio'
    gpui_3d = 'crates/gpui/gpui_3d'
    'gfx-core' = 'crates/nova-gfx/gfx-core'
    'gfx-shader-build' = 'crates/nova-gfx/gfx-shader-build'
    'gpu-allocator' = 'vendor/gpu-allocator'
}
$config = @("[patch.'$upstream']")
foreach ($name in $packages.Keys) {
    $path = ConvertTo-Json -Compress -InputObject "$repo/$($packages[$name])"
    $config += "$name = { path = $path }"
}
$config += '[patch.crates-io]'
foreach ($name in @('gpui','gpu-allocator')) {
    $path = ConvertTo-Json -Compress -InputObject "$repo/$($packages[$name])"
    $config += "$name = { path = $path }"
}
$config += '[env]', "YINQIDAO_GPUI_LIQUID_BACKDROP = '1'"
$scratch = Join-Path $root "target/tmp/nova-lens-build-$PID"
$null = New-Item -ItemType Directory -Path $scratch -Force
$overlay = Join-Path $scratch 'gpui-overlay.toml'
[IO.File]::WriteAllLines($overlay, [string[]]$config)
$lock = Join-Path $root 'Cargo.lock'
$savedLock = [IO.File]::ReadAllBytes($lock)
[IO.File]::WriteAllBytes((Join-Path $scratch 'Cargo.lock.original'), $savedLock)
$resolvedHash = $null
$argsForCargo = @('--config', $overlay)
if ($Offline) { $argsForCargo += '--offline' }
Push-Location $root
try {
    # Let Cargo resolve only the overlay, then use the resulting exact lock for compilation.
    # Do not start another Cargo or IDE build in this workspace while running this script.
    cargo metadata --format-version 1 @argsForCargo > (Join-Path $scratch 'metadata.json')
    $resolvedHash = (Get-FileHash -LiteralPath $lock).Hash
    if ($LASTEXITCODE -ne 0) { throw 'Could not resolve the temporary GPUI overlay.' }
    if ($Test) {
        cargo test --locked @argsForCargo lens_spring_tracks_press_and_settles_after_exit
        if ($LASTEXITCODE -ne 0) { throw 'Dock lens test failed.' }
    } else {
        cargo build --locked @argsForCargo
        if ($LASTEXITCODE -ne 0) { throw 'Local GPUI build failed.' }
        if ($IsWindows -or $env:OS -eq 'Windows_NT') {
            Write-Output 'Local build: target/debug/yin_qi_dao.exe'
        }
    }
} finally {
    Pop-Location
    if ($resolvedHash -and (Get-FileHash -LiteralPath $lock).Hash -eq $resolvedHash) {
        [IO.File]::WriteAllBytes($lock, $savedLock)
    } elseif ($resolvedHash) {
        Write-Warning "Cargo.lock changed during the build. Left it untouched; original: $scratch/Cargo.lock.original"
    }
}

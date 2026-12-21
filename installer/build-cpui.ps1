$ErrorActionPreference = "Stop"

param(
    [string]$Version = "0.7.0"
)

$root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$iscc = "C:\Program Files (x86)\Inno Setup 6\ISCC.exe"

if (-not (Test-Path $iscc)) {
    throw "没找到 Inno Setup：$iscc（https://jrsoftware.org/isinfo.php）"
}

Push-Location $root
try {
    Write-Host "== cargo build --release (sprypic-cpui)" -ForegroundColor Cyan
    Push-Location (Join-Path $root "sprypic-cpui")
    try {
        cargo build --release
        if ($LASTEXITCODE -ne 0) { throw "编译失败" }
    } finally {
        Pop-Location
    }
} finally {
    Pop-Location
}

$exe = Join-Path $root "sprypic-cpui\target\release\sprypic-cpui.exe"
if (-not (Test-Path $exe)) { throw "没找到 $exe" }

Write-Host "== Inno Setup" -ForegroundColor Cyan
& $iscc "/DAppVersion=$Version" (Join-Path $root "installer\SpryPic-CPUI.iss")
if ($LASTEXITCODE -ne 0) { throw "ISCC 失败" }

$setup = Join-Path $root "dist\installer\SpryPic-CPUI-Setup-$Version.exe"
Write-Host ""
Write-Host "完成：" -ForegroundColor Green
@($exe, $setup) | Where-Object { $_ -and (Test-Path $_) } |
    Get-Item |
    Select-Object Name, @{n = "MB"; e = { [math]::Round($_.Length / 1MB, 2) } }, LastWriteTime |
    Format-Table -AutoSize

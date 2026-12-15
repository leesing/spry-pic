# SpryPic 打包脚本：编译 →（可选）签名 → Inno Setup 打安装包 → 再签名
#
# 用法（在仓库根目录）：
#   powershell -ExecutionPolicy Bypass -File installer\build.ps1
#   powershell -ExecutionPolicy Bypass -File installer\build.ps1 -Version 0.8.0
#
# 代码签名（可选，没证书自动跳过）：
#   $env:SPRYPIC_CERT       = "C:\path\mycert.pfx"
#   $env:SPRYPIC_CERT_PASS  = "证书密码"
#   $env:SPRYPIC_TIMESTAMP  = "http://timestamp.digicert.com"   # 不填用默认
#
# 没有证书时安装包能装能用，只是 Windows 仍会把它当"未知发布者"——
# 那正是「受控文件夹访问」会拦写入的原因，拿到证书后重跑本脚本即可。

param(
    [string]$Version = "0.9.13"
)

$ErrorActionPreference = "Stop"

# 仓库根目录 = 本脚本的上一级
$root = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$iscc = "C:\Program Files (x86)\Inno Setup 6\ISCC.exe"

if (-not (Test-Path $iscc)) {
    throw "没找到 Inno Setup：$iscc（https://jrsoftware.org/isinfo.php）"
}

# ---- signtool（有证书时才用）----
$signtool = $null
$kits = "C:\Program Files (x86)\Windows Kits\10\bin"
if (Test-Path $kits) {
    $signtool = Get-ChildItem $kits -Recurse -Filter "signtool.exe" -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -like "*\x64\*" } |
        Sort-Object FullName -Descending |
        Select-Object -First 1 -ExpandProperty FullName
}

function Sign-File([string]$path) {
    $cert = $env:SPRYPIC_CERT
    if (-not $cert) {
        Write-Host "  跳过签名（未设置 SPRYPIC_CERT）" -ForegroundColor Yellow
        return
    }
    if (-not (Test-Path $cert)) {
        Write-Host "  跳过签名（找不到证书文件 $cert）" -ForegroundColor Yellow
        return
    }
    if (-not $signtool) {
        Write-Host "  跳过签名（找不到 signtool.exe）" -ForegroundColor Yellow
        return
    }
    $ts = $env:SPRYPIC_TIMESTAMP
    $argList = @("sign", "/fd", "sha256", "/f", $cert)
    if ($env:SPRYPIC_CERT_PASS) { $argList += @("/p", $env:SPRYPIC_CERT_PASS) }
    if ($ts) {
        $argList += @("/tr", $ts, "/td", "sha256")
    } else {
        $argList += @("/t", "http://timestamp.digicert.com")
    }
    $argList += $path
    Write-Host "  签名 $(Split-Path -Leaf $path) ..."
    & $signtool @argList | Out-Null
    if ($LASTEXITCODE -ne 0) { throw "签名失败：$path" }
}

# ---- 1. 编译 ----
Push-Location $root
try {
    Write-Host "== cargo build --release" -ForegroundColor Cyan
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "编译失败" }
} finally {
    Pop-Location
}

$exe = Join-Path $root "target\release\SpryPic.exe"
if (-not (Test-Path $exe)) { throw "没找到 $exe" }

# ---- 2. 签 exe（可选）----
Sign-File $exe

# ---- 3. 打安装包 ----
Write-Host "== Inno Setup" -ForegroundColor Cyan
& $iscc "/DAppVersion=$Version" (Join-Path $root "installer\SpryPic.iss")
if ($LASTEXITCODE -ne 0) { throw "ISCC 失败" }

$setup = Join-Path $root "dist\installer\SpryPic-Setup-$Version.exe"

# ---- 4. 签安装包（可选）----
if (Test-Path $setup) { Sign-File $setup }

Write-Host ""
Write-Host "完成：" -ForegroundColor Green
@($exe, $setup) | Where-Object { $_ -and (Test-Path $_) } |
    Get-Item |
    Select-Object Name, @{n = "MB"; e = { [math]::Round($_.Length / 1MB, 2) } }, LastWriteTime |
    Format-Table -AutoSize

$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true

# Assemble portable DirStat Windows 10/11 release zip (zero installer, zero Registry writes).
$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RootDir = (Resolve-Path (Join-Path $ScriptDir "..\..")).Path
$CargoToml = Get-Content (Join-Path $RootDir "Cargo.toml") -Raw
if ($CargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
    $Version = $Matches[1]
} else {
    throw "Could not parse workspace version from Cargo.toml"
}
$OutDir = Join-Path $RootDir "build\windows"
$StageDir = Join-Path $OutDir "DirStat-$Version-windows-x86_64"
$ZipPath = Join-Path $OutDir "DirStat-$Version-windows-x86_64.zip"

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

Write-Host ">>> Building shared Web UI..."
Push-Location (Join-Path $RootDir "web")
try {
    npm run build
    if ($LASTEXITCODE -ne 0) {
        throw "npm run build failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

Write-Host ">>> Building DirStat release binary (Windows x86_64)..."
Push-Location $RootDir
try {
    cargo build --release -p dirstat-win
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

if (Test-Path $StageDir) { Remove-Item -Recurse -Force $StageDir }
if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }
New-Item -ItemType Directory -Force -Path $StageDir | Out-Null

Copy-Item (Join-Path $RootDir "target\release\dirstat.exe") (Join-Path $StageDir "dirstat.exe")
Copy-Item (Join-Path $RootDir "LICENSE") (Join-Path $StageDir "LICENSE.txt")
Copy-Item (Join-Path $RootDir "THIRD_PARTY_NOTICES.md") (Join-Path $StageDir "THIRD_PARTY_NOTICES.md")

# Optional Authenticode signing when WINDOWS_SIGN_PFX or WINDOWS_SIGN_THUMBPRINT is set.
if ($env:WINDOWS_SIGN_PFX -or $env:WINDOWS_SIGN_THUMBPRINT) {
    $SignTool = (Get-Command "signtool.exe" -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -First 1)
    if (-not $SignTool) {
        $SignTool = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
            Sort-Object FullName -Descending |
            Select-Object -ExpandProperty FullName -First 1
    }
    if (-not $SignTool) {
        throw "Authenticode signing requested but signtool.exe was not found."
    }
    $TimestampUrl = if ($env:WINDOWS_TIMESTAMP_URL) { $env:WINDOWS_TIMESTAMP_URL } else { "http://timestamp.digicert.com" }
    $ExePath = Join-Path $StageDir "dirstat.exe"
    $SignArgs = @("sign", "/fd", "SHA256", "/tr", $TimestampUrl, "/td", "SHA256")
    if ($env:WINDOWS_SIGN_PFX) {
        $SignArgs += @("/f", $env:WINDOWS_SIGN_PFX)
        if ($env:WINDOWS_SIGN_PASSWORD) {
            $SignArgs += @("/p", $env:WINDOWS_SIGN_PASSWORD)
        }
    } else {
        $SignArgs += @("/sha1", $env:WINDOWS_SIGN_THUMBPRINT)
    }
    $SignArgs += $ExePath
    Write-Host ">>> Signing dirstat.exe with Authenticode..."
    & $SignTool @SignArgs
    if ($LASTEXITCODE -ne 0) {
        throw "signtool.exe failed with exit code $LASTEXITCODE"
    }
}

@"
DirStat $Version (Windows 10 / 11 Portable)

- Run dirstat.exe to launch the native desktop window (uses built-in Edge WebView2).
- Run "dirstat.exe --browser" to open in your default browser instead of WebView2.
- Run "dirstat.exe --serve" to run in headless web-server mode.
- Create an empty file named portable.txt next to dirstat.exe (or pass --portable)
  to keep SQLite history and settings inside a local dirstat-data folder.
- Writes zero Windows Registry keys.

Need Windows XP SP3 through Windows 8.1 support? Download dirstat-classic-$Version-win32-xp.exe
from https://github.com/cwmoriarty/dirstat/releases
"@ | Set-Content -Encoding UTF8 (Join-Path $StageDir "README.txt")

Compress-Archive -Path "$StageDir\*" -DestinationPath $ZipPath -CompressionLevel Optimal
Remove-Item -Recurse -Force $StageDir

Write-Host ">>> Created $ZipPath"
Get-Item $ZipPath | Select-Object Name, Length

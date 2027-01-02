<#
    Verify that the listen address and the listen port are configurable.

    Usage:
        .\scripts\verify-listen.ps1 -Bind 127.0.0.1 -Port 6699 -Exe .\target\release\local-api-switch.exe

    The script writes the given address/port into the user config, starts the
    application, and checks that
      - /health answers on the new address and reports it,
      - a real request through the proxy works on the new port,
      - the old port is no longer served.
    The original config is restored afterwards.
#>
param(
    [string]$Bind = '127.0.0.1',
    [int]$Port = 6699,
    [string]$Exe = "$PSScriptRoot\..\target\release\local-api-switch.exe",
    [int]$OldPort = 6688,
    # The address used to reach the proxy. `0.0.0.0` is a bind address, not a
    # connectable destination, so the probes go to the loopback by default.
    [string]$ProbeHost = '127.0.0.1'
)

$ErrorActionPreference = 'Stop'
$cfgDir = Join-Path $env:APPDATA 'local-api-switch'
$cfgPath = Join-Path $cfgDir 'config.toml'
$backup = "$cfgPath.verify-listen-backup"

function Stop-App {
    Get-Process local-api-switch -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Milliseconds 600
}

if (-not (Test-Path $cfgPath)) { throw "config not found: $cfgPath" }
Copy-Item $cfgPath $backup -Force

try {
    Stop-App
    $text = Get-Content $cfgPath -Raw -Encoding UTF8
    $text = [regex]::Replace($text, '(?m)^bind\s*=\s*".*"$', "bind = `"$Bind`"")
    $text = [regex]::Replace($text, '(?m)^port\s*=\s*\d+$', "port = $Port")
    [System.IO.File]::WriteAllText($cfgPath, $text, (New-Object System.Text.UTF8Encoding($false)))

    Start-Process $Exe -WindowStyle Hidden
    Start-Sleep -Seconds 3

    $health = curl.exe -s -m 8 "http://$ProbeHost`:$Port/health"
    Write-Host "health : $health"
    if (-not $health) { throw "no answer on $ProbeHost`:$Port" }
    if ($health -notmatch [regex]::Escape(":$Port")) { throw "the health answer does not mention the configured port: $health" }

    $models = curl.exe -s -m 20 "http://$ProbeHost`:$Port/v1/models"
    if (-not $models) { throw "no model list on $Bind`:$Port" }
    Write-Host "models : $($models.Substring(0, [Math]::Min(120, $models.Length)))"

    $old = curl.exe -s -m 4 "http://127.0.0.1`:$OldPort/health"
    # curl exits with 7 when nothing answers; that is the expected result here.
    $global:LASTEXITCODE = 0
    if ($old) { throw "the old port $OldPort still answers" }
    Write-Host "old port $OldPort is closed"

    Write-Host 'LISTEN CHECKS PASSED'
}
finally {
    Stop-App
    Copy-Item $backup $cfgPath -Force
    Remove-Item $backup -Force
    $global:LASTEXITCODE = 0
}
exit 0

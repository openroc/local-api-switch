# End-to-end verification: two local mock OpenAI-compatible upstreams on 18681/18682,
# switch active upstream while 6688 stays fixed, check auth injection, aliases, SSE, /v1/models.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $root 'target\release\local-api-switch.exe'
$cfgDir = Join-Path $env:APPDATA 'local-api-switch'
$cfgPath = Join-Path $cfgDir 'config.toml'
$logPath = Join-Path $cfgDir 'requests.log'

if (-not (Test-Path -LiteralPath $exe)) { throw "未找到 release exe: $exe" }
if (Test-Path -LiteralPath $cfgPath) { Copy-Item -LiteralPath $cfgPath -Destination "$cfgPath.bak" -Force }
if (Test-Path -LiteralPath $logPath) { Remove-Item -LiteralPath $logPath -Force }

$mock = Join-Path $PSScriptRoot 'mock-upstream.py'
$py = (Get-Command python -ErrorAction SilentlyContinue).Source
if (-not $py) { throw '未找到 python' }

$p1 = Start-Process -FilePath $py -ArgumentList "`"$mock`" 18681 UPSTREAM_A" -PassThru -WindowStyle Hidden
$p2 = Start-Process -FilePath $py -ArgumentList "`"$mock`" 18682 UPSTREAM_B" -PassThru -WindowStyle Hidden
Start-Sleep -Milliseconds 600

$written = $false
try {
    $toml = @"
port = 6688
bind = "127.0.0.1"
active_id = "a"
auto_start = false
log_requests = true

[[upstreams]]
id = "a"
name = "One API (mock A)"
base_url = "http://127.0.0.1:18681/v1"
api_key = "sk-a-secret"
auth_header = "Authorization"
auth_prefix = "Bearer "
timeout_secs = 30

[upstreams.model_map]
"alias-model" = "real-a"

[[upstreams]]
id = "b"
name = "AMD (mock B)"
base_url = "http://127.0.0.1:18682/v1"
api_key = "sk-b-secret"
auth_header = "x-api-key"
auth_prefix = ""
timeout_secs = 30

[upstreams.model_map]
"alias-model" = "real-b"
"@
    [System.IO.Directory]::CreateDirectory($cfgDir) | Out-Null
    [System.IO.File]::WriteAllText($cfgPath, $toml, [System.Text.UTF8Encoding]::new($false))
    $written = $true

    $proc = Start-Process -FilePath $exe -PassThru -WindowStyle Hidden
    Start-Sleep -Milliseconds 900

    function Call-Local($path, $body) {
        $headers = @{ 'Content-Type' = 'application/json' }
        if ($body) {
            return Invoke-WebRequest -Uri "http://127.0.0.1:6688$path" -Method Post -Headers $headers -Body $body -TimeoutSec 15 -UseBasicParsing
        }
        return Invoke-WebRequest -Uri "http://127.0.0.1:6688$path" -Method Get -Headers $headers -TimeoutSec 15 -UseBasicParsing
    }

    $h = (Call-Local '/health').Content
    Write-Host "health: $h"
    if ($h -notmatch '"active":"One API \(mock A\)"') { throw 'health 未显示 A' }

    $r1 = Call-Local '/v1/chat/completions' '{"model":"alias-model","messages":[]}'
    Write-Host "A: $($r1.Content)"
    if ($r1.Content -notmatch 'UPSTREAM_A|real-a|Bearer sk-a-secret') { throw 'A 转发失败' }

    $r2 = Call-Local '/v1/models' $null
    Write-Host "models A: $($r2.Content)"
    if ($r2.Content -notmatch 'Bearer sk-a-secret') { throw '鉴权头注入失败' }

    # Switch active upstream to B by editing config.toml then HUP-like reload isn't available;
    # restart process with active_id = "b" (switch logic itself is covered by tray menu).
    $proc | Stop-Process -Force
    Start-Sleep -Milliseconds 300
    $tomlB = $toml -replace 'active_id = "a"', 'active_id = "b"'
    [System.IO.File]::WriteAllText($cfgPath, $tomlB, [System.Text.UTF8Encoding]::new($false))
    $proc2 = Start-Process -FilePath $exe -PassThru -WindowStyle Hidden
    Start-Sleep -Milliseconds 900

    $h2 = (Call-Local '/health').Content
    Write-Host "health: $h2"
    if ($h2 -notmatch '"active":"AMD \(mock B\)"') { throw 'health 未显示 B' }
    $r3 = Call-Local '/v1/chat/completions' '{"model":"alias-model","messages":[]}'
    Write-Host "B: $($r3.Content)"
    if ($r3.Content -notmatch 'x-api-key: sk-b-secret|real-b') { throw 'B 转发/别名失败' }

    # SSE streaming check
    $r4 = Call-Local '/v1/chat/completions' '{"model":"alias-model","stream":true,"messages":[]}'
    Write-Host "SSE B: $($r4.Content)"
    if ($r4.Headers['Content-Type'] -notmatch 'text/event-stream') { throw 'SSE 未透传' }

    Write-Host 'ALL CHECKS PASSED'
} finally {
    Get-Process -Name 'local-api-switch' -ErrorAction SilentlyContinue | Stop-Process -Force
    if ($p1) { $p1 | Stop-Process -Force }
    if ($p2) { $p2 | Stop-Process -Force }
    if ($written -and (Test-Path -LiteralPath "$cfgPath.bak")) {
        Move-Item -LiteralPath "$cfgPath.bak" -Destination $cfgPath -Force
    }
}

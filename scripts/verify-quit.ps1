# Check that the tray menu still quits the app: the "Quit" item is the last id
# of the current menu. The ids shift by the length of the menu (upstreams + 5)
# with every rebuild, and every open of the settings window rebuilds it.
param(
    [int]$Upstreams = 0,
    [int]$Rebuilds = 0
)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices;
public class CQ {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
}
'@

$proc = Get-Process local-api-switch -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { Write-Host 'NO PROCESS'; exit 1 }

if ($Upstreams -eq 0) {
    $config = "$env:APPDATA\local-api-switch\config.toml"
    if (Test-Path $config) {
        $Upstreams = (Select-String -Path $config -Pattern '^\[\[upstreams\]\]').Count
    }
}
if ($Upstreams -eq 0) { $Upstreams = 1 }

$list = New-Object System.Collections.ArrayList
$cb = [CQ+EnumProc]{
    param($h, $l)
    $p = 0
    [void][CQ]::GetWindowThreadProcessId($h, [ref]$p)
    if ($p -eq $proc.Id) {
        $cls = New-Object System.Text.StringBuilder 256
        [void][CQ]::GetClassName($h, $cls, 256)
        [void]$list.Add([pscustomobject]@{ H = $h; Class = $cls.ToString() })
    }
    return $true
}
[void][CQ]::EnumWindows($cb, [IntPtr]::Zero)
$tray = $list | Where-Object { $_.Class -eq 'tray_icon_app' } | Select-Object -First 1
if (-not $tray) { Write-Host 'NO TRAY WINDOW'; exit 1 }

# The quit item is the last id of the menu: upstream items + settings + start at
# login + two languages + quit.
$quitId = 1000 + ($Rebuilds * ($Upstreams + 5)) + $Upstreams + 4
Write-Host "posting quit id $quitId"
[void][CQ]::PostMessage($tray.H, 0x0111, [IntPtr]$quitId, [IntPtr]::Zero)
Start-Sleep -Seconds 3
$alive = $null -ne (Get-Process -Id $proc.Id -ErrorAction SilentlyContinue)
Write-Host "process alive=$alive"

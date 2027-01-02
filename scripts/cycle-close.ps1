# Clean open/close cycle on a fresh instance.
# The tray menu ids are handed out sequentially (1000, 1001, ...) and every
# menu rebuild shifts them, so the "Settings..." id is only valid as long as
# the menu was not rebuilt: post it before anything else.
param(
    [int]$SettingsId = 1003,
    [int]$Rounds = 4
)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices;
public class GY {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
}
'@

$proc = Get-Process local-api-switch -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { Write-Host 'NO PROCESS'; exit 1 }

function Find-Windows($procId) {
    $list = New-Object System.Collections.ArrayList
    $cb = [GY+EnumProc]{
        param($h, $l)
        $p = 0
        [void][GY]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -eq $procId) {
            $t = New-Object System.Text.StringBuilder 512
            [void][GY]::GetWindowText($h, $t, 512)
            $cls = New-Object System.Text.StringBuilder 256
            [void][GY]::GetClassName($h, $cls, 256)
            [void]$list.Add([pscustomobject]@{ H = $h; Title = $t.ToString(); Class = $cls.ToString() })
        }
        return $true
    }
    [void][GY]::EnumWindows($cb, [IntPtr]::Zero)
    return $list
}
function Settings-Window($procId) {
    (Find-Windows $procId) | Where-Object { $_.Title -like '*Forwarder Settings*' -or $_.Title -like '*转发层*' } | Select-Object -First 1
}
function Show-State($label, $hwnd) {
    $r = New-Object GY+RECT
    [void][GY]::GetWindowRect($hwnd, [ref]$r)
    Write-Host ("{0}: visible={1} iconic={2} rect={3},{4}-{5},{6}" -f `
        $label, [GY]::IsWindowVisible($hwnd), [GY]::IsIconic($hwnd), $r.Left, $r.Top, $r.Right, $r.Bottom)
}

$tray = (Find-Windows $proc.Id) | Where-Object { $_.Class -eq 'tray_icon_app' } | Select-Object -First 1
if (-not $tray) { Write-Host 'NO TRAY WINDOW'; exit 1 }
$w = Settings-Window $proc.Id
if (-not $w) { Write-Host 'NO SETTINGS WINDOW'; exit 1 }
Show-State 'initial      ' $w.H

for ($i = 1; $i -le $Rounds; $i++) {
    [void][GY]::PostMessage($tray.H, 0x0111, [IntPtr]$SettingsId, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 900
    $w = Settings-Window $proc.Id
    Show-State ("round $i open  ") $w.H

    [void][GY]::PostMessage($w.H, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)   # WM_CLOSE
    Start-Sleep -Milliseconds 900
    Show-State ("round $i closed") $w.H
}
Write-Host '--- log tail ---'
Get-Content "$env:APPDATA\local-api-switch\startup.log" -Tail 8

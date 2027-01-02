# End-to-end check of the close button and of the "stuck minimized" repair.
#
# 1. open the settings window through the tray menu
# 2. click the real X with the mouse: the window must disappear
# 3. open it again: it must come back
# 4. minimize it (the window has no task bar button, so a minimized window
#    would be unreachable) and open it from the tray again: it must come back
#    restored, not minimized
# 5. the process must still be alive: closing the window means "hide to tray"
param(
    [int]$Upstreams = 0
)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices;
public class CR {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, uint d, IntPtr e);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
}
'@

function Find-Windows($procId) {
    $list = New-Object System.Collections.ArrayList
    $cb = [CR+EnumProc]{
        param($h, $l)
        $p = 0
        [void][CR]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -eq $procId) {
            $t = New-Object System.Text.StringBuilder 512
            [void][CR]::GetWindowText($h, $t, 512)
            $cls = New-Object System.Text.StringBuilder 256
            [void][CR]::GetClassName($h, $cls, 256)
            [void]$list.Add([pscustomobject]@{ H = $h; Title = $t.ToString(); Class = $cls.ToString() })
        }
        return $true
    }
    [void][CR]::EnumWindows($cb, [IntPtr]::Zero)
    return $list
}

$proc = Get-Process local-api-switch -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { Write-Host 'NO PROCESS'; exit 1 }

# The tray menu hands out its command ids from a global counter that starts at
# 1000: one id per upstream, then "Settings...", "Start at login", the two
# languages and "Quit". Every rebuild of the menu (every time the window is
# opened) shifts all ids by the length of the menu, so the id of the n-th open
# is 1000 + n * (upstreams + 5) + upstreams.
if ($Upstreams -eq 0) {
    $config = "$env:APPDATA\local-api-switch\config.toml"
    if (Test-Path $config) {
        $Upstreams = (Select-String -Path $config -Pattern '^\[\[upstreams\]\]').Count
    }
}
if ($Upstreams -eq 0) { $Upstreams = 1 }
$script:MenuStep = $Upstreams + 5
$script:OpenCount = 0

$tray = (Find-Windows $proc.Id) | Where-Object { $_.Class -eq 'tray_icon_app' } | Select-Object -First 1
if (-not $tray) { Write-Host 'NO TRAY WINDOW'; exit 1 }

function Settings-Window($procId) {
    (Find-Windows $procId) | Where-Object { $_.Title -like '*Forwarder Settings*' -or $_.Title -like '*转发层*' } | Select-Object -First 1
}
function Show-State($label, $hwnd) {
    $r = New-Object CR+RECT
    [void][CR]::GetWindowRect($hwnd, [ref]$r)
    Write-Host ("{0}: visible={1} iconic={2} rect={3},{4}-{5},{6}" -f `
        $label, [CR]::IsWindowVisible($hwnd), [CR]::IsIconic($hwnd), $r.Left, $r.Top, $r.Right, $r.Bottom)
}
function Open-Settings {
    $id = 1000 + ($script:OpenCount * $script:MenuStep) + $Upstreams
    $script:OpenCount++
    Write-Host ("  open #{0} -> menu id {1}" -f $script:OpenCount, $id)
    [void][CR]::PostMessage($tray.H, 0x0111, [IntPtr]$id, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 1200
}

# 1. open through the tray menu
Open-Settings
$w = Settings-Window $proc.Id
if (-not $w) { Write-Host 'NO SETTINGS WINDOW'; exit 1 }
Show-State 'STEP1 opened   ' $w.H
if (-not [CR]::IsWindowVisible($w.H)) { Write-Host 'STEP1 FAILED: window did not show'; exit 1 }

# 2. click the real X button with the mouse
$r = New-Object CR+RECT
[void][CR]::GetWindowRect($w.H, [ref]$r)
$old = New-Object CR+POINT
[void][CR]::GetCursorPos([ref]$old)
[void][CR]::SetForegroundWindow($w.H)
Start-Sleep -Milliseconds 400
$x = $r.Right - 10
$y = $r.Top + 10
[void][CR]::SetCursorPos($x, $y)
Start-Sleep -Milliseconds 300
[CR]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
[CR]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
Start-Sleep -Milliseconds 1500
[void][CR]::SetCursorPos($old.X, $old.Y)
Show-State 'STEP2 after X  ' $w.H
if ([CR]::IsWindowVisible($w.H)) { Write-Host 'STEP2 FAILED: the window did not close' }

# 3. open it again
Open-Settings
$w = Settings-Window $proc.Id
Show-State 'STEP3 reopened ' $w.H
if (-not [CR]::IsWindowVisible($w.H)) { Write-Host 'STEP3 FAILED: the window did not come back' }

# 4. minimize it and open it again: it must come back restored
[void][CR]::PostMessage($w.H, 0x0112, [IntPtr]0xF020, [IntPtr]::Zero)   # WM_SYSCOMMAND SC_MINIMIZE
Start-Sleep -Milliseconds 1200
Show-State 'STEP4 minimized' $w.H
Open-Settings
$w = Settings-Window $proc.Id
Show-State 'STEP4 restored' $w.H
if (-not [CR]::IsWindowVisible($w.H)) { Write-Host 'STEP4 FAILED: the window did not come back' }
if ([CR]::IsIconic($w.H)) { Write-Host 'STEP4 FAILED: the window came back minimized' }

# 5. the process must still be alive
Write-Host ("STEP5 process alive={0}" -f ($null -ne (Get-Process -Id $proc.Id -ErrorAction SilentlyContinue)))

Write-Host '--- startup.log tail ---'
Get-Content "$env:APPDATA\local-api-switch\startup.log" -Tail 10

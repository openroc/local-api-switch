# End-to-end check of the "close" button of the settings window:
# open it through the tray menu, click the real X with the mouse, and see
# whether the window goes away (and the process stays alive).
param(
    [int]$SettingsId = 1003
)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices;
public class CX {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, uint d, IntPtr e);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(POINT p);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
}
'@

function Find-Windows($procId) {
    $list = New-Object System.Collections.ArrayList
    $cb = [CX+EnumProc]{
        param($h, $l)
        $p = 0
        [void][CX]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -eq $procId) {
            $t = New-Object System.Text.StringBuilder 512
            [void][CX]::GetWindowText($h, $t, 512)
            $title = $t.ToString()
            $cls = New-Object System.Text.StringBuilder 256
            [void][CX]::GetClassName($h, $cls, 256)
            [void]$list.Add([pscustomobject]@{
                H = $h; Title = $title; Class = $cls.ToString(); Visible = [CX]::IsWindowVisible($h)
            })
        }
        return $true
    }
    [void][CX]::EnumWindows($cb, [IntPtr]::Zero)
    return $list
}

$proc = Get-Process local-api-switch -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { Write-Host 'NO PROCESS'; exit 1 }

$tray = (Find-Windows $proc.Id) | Where-Object { $_.Class -eq 'tray_icon_app' } | Select-Object -First 1
if (-not $tray) { Write-Host 'NO TRAY WINDOW'; exit 1 }

function Settings-Window($procId) {
    (Find-Windows $procId) | Where-Object { $_.Title -like '*Forwarder Settings*' -or $_.Title -like '*转发层*' } | Select-Object -First 1
}

# 1. open through the tray menu
[void][CX]::PostMessage($tray.H, 0x0111, [IntPtr]$SettingsId, [IntPtr]::Zero)
Start-Sleep -Milliseconds 900
$w = Settings-Window $proc.Id
if (-not $w) { Write-Host 'NO SETTINGS WINDOW'; exit 1 }
Write-Host ("STEP1 opened: visible={0} hwnd=0x{1}" -f $w.Visible, $w.H.ToInt64().ToString('X'))
if (-not $w.Visible) { Write-Host 'STEP1 FAILED: window did not show'; exit 1 }

# 2. click the real X button with the mouse
$r = New-Object CX+RECT
[void][CX]::GetWindowRect($w.H, [ref]$r)
$old = New-Object CX+POINT
[void][CX]::GetCursorPos([ref]$old)
[void][CX]::SetForegroundWindow($w.H)
Start-Sleep -Milliseconds 400
$x = $r.Right - 10
$y = $r.Top + 10
[void][CX]::SetCursorPos($x, $y)
Start-Sleep -Milliseconds 300
$fg = [CX]::GetForegroundWindow()
$pt = New-Object CX+POINT
$pt.X = $x; $pt.Y = $y
$at = [CX]::WindowFromPoint($pt)
Write-Host ("STEP2 focus: foreground=0x{0} windowAtPoint=0x{1} target=0x{2}" -f $fg.ToInt64().ToString('X'), $at.ToInt64().ToString('X'), $w.H.ToInt64().ToString('X'))
[CX]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
[CX]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
Write-Host ("STEP2 clicked X at ({0},{1}) rect={2},{3}-{4},{5}" -f $x, $y, $r.Left, $r.Top, $r.Right, $r.Bottom)
Start-Sleep -Milliseconds 1500
[void][CX]::SetCursorPos($old.X, $old.Y)
$w2 = Settings-Window $proc.Id
Write-Host ("STEP2 after: visible={0}" -f $w2.Visible)

# 2b. the same thing the caption button sends
[void][CX]::PostMessage($w.H, 0x0112, [IntPtr]0xF060, [IntPtr]::Zero)   # WM_SYSCOMMAND SC_CLOSE
Start-Sleep -Milliseconds 1200
$w3 = Settings-Window $proc.Id
Write-Host ("STEP2b after WM_SYSCOMMAND SC_CLOSE: visible={0}" -f $w3.Visible)

# 3. the process must still be alive (close = hide to tray)
$alive = $null -ne (Get-Process -Id $proc.Id -ErrorAction SilentlyContinue)
Write-Host "STEP3 process alive=$alive"

Write-Host '--- startup.log tail ---'
Get-Content "$env:APPDATA\local-api-switch\startup.log" -Tail 6

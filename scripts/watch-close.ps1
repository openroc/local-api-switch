# Click the X and then watch the window for a while: does something bring it
# back after it was hidden?
param(
    [int]$SettingsId = 1003,
    [int]$WatchMs = 8000
)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices;
public class WX {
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
    $cb = [WX+EnumProc]{
        param($h, $l)
        $p = 0
        [void][WX]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -eq $procId) {
            $t = New-Object System.Text.StringBuilder 512
            [void][WX]::GetWindowText($h, $t, 512)
            $cls = New-Object System.Text.StringBuilder 256
            [void][WX]::GetClassName($h, $cls, 256)
            [void]$list.Add([pscustomobject]@{ H = $h; Title = $t.ToString(); Class = $cls.ToString(); Visible = [WX]::IsWindowVisible($h) })
        }
        return $true
    }
    [void][WX]::EnumWindows($cb, [IntPtr]::Zero)
    return $list
}

$proc = Get-Process local-api-switch -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { Write-Host 'NO PROCESS'; exit 1 }
$tray = (Find-Windows $proc.Id) | Where-Object { $_.Class -eq 'tray_icon_app' } | Select-Object -First 1
function Settings-Window($procId) {
    (Find-Windows $procId) | Where-Object { $_.Title -like '*Forwarder Settings*' -or $_.Title -like '*转发层*' } | Select-Object -First 1
}

$w = Settings-Window $proc.Id
if (-not $w) { Write-Host 'NO SETTINGS WINDOW'; exit 1 }
Write-Host ("start: visible={0}" -f $w.Visible)
if (-not $w.Visible) {
    [void][WX]::PostMessage($tray.H, 0x0111, [IntPtr]$SettingsId, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 900
    $w = Settings-Window $proc.Id
    Write-Host ("after open: visible={0}" -f $w.Visible)
}

$r = New-Object WX+RECT
[void][WX]::GetWindowRect($w.H, [ref]$r)
$old = New-Object WX+POINT
[void][WX]::GetCursorPos([ref]$old)
[void][WX]::SetForegroundWindow($w.H)
Start-Sleep -Milliseconds 500
$x = $r.Right - 10
$y = $r.Top + 10
[void][WX]::SetCursorPos($x, $y)
Start-Sleep -Milliseconds 300
$fg = [WX]::GetForegroundWindow()
$pt = New-Object WX+POINT; $pt.X = $x; $pt.Y = $y
$at = [WX]::WindowFromPoint($pt)
Write-Host ("click X at ({0},{1}) fg=0x{2} at=0x{3} target=0x{4}" -f $x, $y, $fg.ToInt64().ToString('X'), $at.ToInt64().ToString('X'), $w.H.ToInt64().ToString('X'))
[WX]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
[WX]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
Start-Sleep -Milliseconds 200
[void][WX]::SetCursorPos($old.X, $old.Y)

$last = $null
$sw = [Diagnostics.Stopwatch]::StartNew()
while ($sw.ElapsedMilliseconds -lt $WatchMs) {
    $cur = Settings-Window $proc.Id
    $v = if ($cur) { $cur.Visible } else { 'gone' }
    if ($v -ne $last) {
        Write-Host ("t={0}ms visible={1}" -f $sw.ElapsedMilliseconds, $v)
        $last = $v
    }
    Start-Sleep -Milliseconds 200
}
Write-Host '--- startup.log tail ---'
Get-Content "$env:APPDATA\local-api-switch\startup.log" -Tail 8

# Click the real X button of the settings window (mouse, not PostMessage).
param(
    [switch]$Open
)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices;
public class MX {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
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

$proc = Get-Process local-api-switch -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { Write-Host 'NO PROCESS'; exit 1 }

function Find-SettingsWindow($procId) {
    $list = New-Object System.Collections.ArrayList
    $cb = [MX+EnumProc]{
        param($h, $l)
        $p = 0
        [void][MX]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -eq $procId) {
            $sb = New-Object System.Text.StringBuilder 512
            [void][MX]::GetWindowText($h, $sb, 512)
            $t = $sb.ToString()
            if ($t -like '*Forwarder Settings*' -or $t -like '*转发层*') {
                [void]$list.Add($h)
            }
        }
        return $true
    }
    [void][MX]::EnumWindows($cb, [IntPtr]::Zero)
    return $list
}

$hwnd = (Find-SettingsWindow $proc.Id) | Select-Object -First 1
if (-not $hwnd) { Write-Host 'NO SETTINGS WINDOW'; exit 1 }
Write-Host ("WINDOW=0x{0} visible={1}" -f $hwnd.ToInt64().ToString('X'), [MX]::IsWindowVisible($hwnd))

if ($Open) {
    # Wake the window through the tray: muda posts WM_COMMAND with the item id.
    Write-Host 'use drive-tray-menu.ps1 to open the window'
}

$r = New-Object MX+RECT
[void][MX]::GetWindowRect($hwnd, [ref]$r)
Write-Host ("RECT left={0} top={1} right={2} bottom={3}" -f $r.Left, $r.Top, $r.Right, $r.Bottom)

$old = New-Object MX+POINT
[void][MX]::GetCursorPos([ref]$old)
[void][MX]::SetForegroundWindow($hwnd)
Start-Sleep -Milliseconds 400
$x = $r.Right - 10
$y = $r.Top + 10
[void][MX]::SetCursorPos($x, $y)
Start-Sleep -Milliseconds 300
[MX]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)  # LEFTDOWN
[MX]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)  # LEFTUP
Write-Host "clicked X at ($x,$y)"
Start-Sleep -Milliseconds 1500
Write-Host ("after click: visible={0}" -f [MX]::IsWindowVisible($hwnd))
[void][MX]::SetCursorPos($old.X, $old.Y)

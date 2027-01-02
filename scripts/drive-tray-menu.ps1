# Drive the real tray menu without a mouse.
#
# muda translates a tray menu click into a `WM_COMMAND` message that carries the
# menu item's command id (handed out from 1000 upwards). The message goes to
# muda's hidden `tray_icon_app` window, which subclasses the menu and turns it
# back into a `MenuEvent`. Posting the message by hand therefore exercises the
# same path as a real click.
param(
    [int[]]$Ids = @(1000, 1001, 1002),
    [string]$ClassName = 'tray_icon_app'
)

$ErrorActionPreference = 'Stop'

Add-Type @"
using System;
using System.Text;
using System.Collections.Generic;
using System.Runtime.InteropServices;

public static class TrayDrive {
    public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    [DllImport("user32.dll")]
    public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
    [DllImport("user32.dll")]
    public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern int GetClassName(IntPtr hWnd, StringBuilder s, int max);
    [DllImport("user32.dll")]
    public static extern bool PostMessage(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);

    public static IntPtr Find(uint targetPid, string wanted) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint pid;
            GetWindowThreadProcessId(h, out pid);
            if (pid != targetPid) return true;
            var cls = new StringBuilder(256);
            GetClassName(h, cls, cls.Capacity);
            if (cls.ToString() == wanted) { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
}
"@

$proc = Get-Process -Name 'local-api-switch' -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) {
    Write-Output 'NO_PROCESS'
    exit 1
}

$hwnd = [TrayDrive]::Find([uint32]$proc.Id, $ClassName)
if ($hwnd -eq [IntPtr]::Zero) {
    Write-Output "NO_WINDOW_OF_CLASS=$ClassName"
    exit 1
}
Write-Output "TRAY_WINDOW=0x$($hwnd.ToInt64().ToString('X')) PID=$($proc.Id)"

foreach ($id in $Ids) {
    # WM_COMMAND = 0x0111, the item id travels in the low word of wParam.
    $ok = [TrayDrive]::PostMessage($hwnd, 0x0111, [IntPtr]$id, [IntPtr]::Zero)
    Write-Output "POSTED id=$id ok=$ok"
    Start-Sleep -Milliseconds 700
}

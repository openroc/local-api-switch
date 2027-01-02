# Enumerate the top level windows of a process to check that the settings
# window stays hidden in the tray and that a release build has no console.
param(
    [int]$ProcessId = 0,
    [int]$TimeoutMs = 8000
)

$ErrorActionPreference = 'Stop'

Add-Type @"
using System;
using System.Text;
using System.Collections.Generic;
using System.Runtime.InteropServices;

public static class WinEnum {
    public delegate bool EnumWindowsProc(IntPtr hWnd, IntPtr lParam);

    [DllImport("user32.dll")]
    public static extern bool EnumWindows(EnumWindowsProc lpEnumFunc, IntPtr lParam);
    [DllImport("user32.dll")]
    public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern int GetClassName(IntPtr hWnd, StringBuilder s, int max);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    public static extern int GetWindowText(IntPtr hWnd, StringBuilder s, int max);
    [DllImport("user32.dll")]
    public static extern bool IsWindowVisible(IntPtr hWnd);

    public static List<string> List(uint targetPid) {
        var rows = new List<string>();
        EnumWindows((h, l) => {
            uint pid;
            GetWindowThreadProcessId(h, out pid);
            if (targetPid == 0 || pid == targetPid) {
                var cls = new StringBuilder(256);
                var txt = new StringBuilder(512);
                GetClassName(h, cls, cls.Capacity);
                GetWindowText(h, txt, txt.Capacity);
                rows.Add(string.Format("pid={0} visible={1} class={2} title={3}",
                    pid, IsWindowVisible(h), cls, txt));
            }
            return true;
        }, IntPtr.Zero);
        return rows;
    }
}
"@

if ($ProcessId -le 0) {
    $proc = Get-Process -Name 'local-api-switch' -ErrorAction SilentlyContinue | Select-Object -First 1
    if (-not $proc) {
        Write-Output 'NO_PROCESS'
        exit 0
    }
    $ProcessId = $proc.Id
}

Write-Output "PID=$ProcessId"
$rows = [WinEnum]::List([uint32]$ProcessId)
if ($rows.Count -eq 0) {
    Write-Output 'NO_WINDOWS'
    exit 0
}
$rows | ForEach-Object { Write-Output $_ }

$visible = $rows | Where-Object {
    $_ -match 'visible=True' -and
    $_ -notmatch 'class=ConsoleWindowClass' -and
    $_ -notmatch 'class=Winit Thread Event Target'
}
if ($visible.Count -gt 0) {
    Write-Output 'RESULT=VISIBLE_WINDOW_PRESENT'
} else {
    Write-Output 'RESULT=NO_VISIBLE_WINDOW'
}
if ($rows -match 'class=ConsoleWindowClass') {
    Write-Output 'RESULT=CONSOLE_PRESENT'
} else {
    Write-Output 'RESULT=NO_CONSOLE'
}

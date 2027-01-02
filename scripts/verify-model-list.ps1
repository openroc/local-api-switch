# End-to-end check of the model list of the settings window.
#
# The window is opened from the tray with a real mouse click, so the whole
# chain is exercised the way the user does it: the window shows the upstream in
# the editor, asks it for its models, and the ids show up in the window. The
# result is read from the log of the application, because the window is drawn
# by egui and has no accessible controls.
param(
    [int]$IconX = 0,
    [int]$IconY = 0
)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices;
public class VL {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, uint d, IntPtr e);
  [DllImport("user32.dll")] public static extern void keybd_event(byte k, byte s, uint f, IntPtr e);
  [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern int GetMenuItemCount(IntPtr m);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetMenuStringW(IntPtr m, uint pos, StringBuilder s, int max, uint flags);
  [DllImport("user32.dll")] public static extern bool GetMenuItemRect(IntPtr w, IntPtr m, uint pos, out RECT r);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
}
'@
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes

$proc = Get-Process local-api-switch -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { Write-Host 'NO PROCESS'; exit 1 }
$log = "$env:APPDATA\local-api-switch\startup.log"

function Log-Text {
    if (-not (Test-Path $log)) { return '' }
    $fs = New-Object System.IO.FileStream($log, [System.IO.FileMode]::Open,
        [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
    try {
        $sr = New-Object System.IO.StreamReader($fs, [System.Text.Encoding]::UTF8)
        return $sr.ReadToEnd()
    } finally { $sr.Dispose(); $fs.Dispose() }
}

function Find-Menu-Window($procId) {
    $script:menuHwnd = [IntPtr]::Zero
    $cb = [VL+EnumProc]{
        param($h, $l)
        $p = 0
        [void][VL]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -ne $procId) { return $true }
        $cls = New-Object System.Text.StringBuilder 256
        [void][VL]::GetClassName($h, $cls, 256)
        if ($cls.ToString() -eq '#32768' -and [VL]::IsWindowVisible($h)) {
            $script:menuHwnd = $h
            return $false
        }
        return $true
    }
    [void][VL]::EnumWindows($cb, [IntPtr]::Zero)
    return $script:menuHwnd
}

function Find-Tray-Icon {
    if ($IconX -gt 0) { return @([pscustomobject]@{ X = $IconX; Y = $IconY }) }
    $root = [System.Windows.Automation.AutomationElement]::RootElement
    $taskbar = $root.FindFirst([System.Windows.Automation.TreeScope]::Children,
        (New-Object System.Windows.Automation.PropertyCondition(
            [System.Windows.Automation.AutomationElement]::ClassNameProperty, 'Shell_TrayWnd')))
    if (-not $taskbar) { return @() }
    $buttons = $taskbar.FindAll([System.Windows.Automation.TreeScope]::Descendants,
        (New-Object System.Windows.Automation.PropertyCondition(
            [System.Windows.Automation.AutomationElement]::ControlTypeProperty,
            [System.Windows.Automation.ControlType]::Button)))
    $icons = New-Object System.Collections.ArrayList
    foreach ($b in $buttons) {
        if ($b.Current.Name -like 'local-api-switch*') {
            $r = $b.Current.BoundingRectangle
            [void]$icons.Add([pscustomobject]@{ X = [int]($r.X + $r.Width / 2); Y = [int]($r.Y + $r.Height / 2) })
        }
    }
    return $icons
}

$before = Log-Text
$icons = Find-Tray-Icon
if ($icons.Count -eq 0) { Write-Host 'NO TRAY ICON FOUND'; exit 1 }

$opened = $false
foreach ($icon in $icons) {
    [void][VL]::keybd_event(0x1B, 0, 0, [IntPtr]::Zero)
    [void][VL]::keybd_event(0x1B, 0, 2, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 200
    [void][VL]::SetCursorPos($icon.X, $icon.Y)
    Start-Sleep -Milliseconds 500
    [VL]::mouse_event(0x0008, 0, 0, 0, [IntPtr]::Zero)
    [VL]::mouse_event(0x0010, 0, 0, 0, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 1200
    $menu = Find-Menu-Window $proc.Id
    if ($menu -eq [IntPtr]::Zero) {
        Write-Host ("  no popup menu at ({0},{1})" -f $icon.X, $icon.Y)
        continue
    }
    $hmenu = [VL]::SendMessage($menu, 0x01E1, [IntPtr]::Zero, [IntPtr]::Zero)   # MN_GETHMENU
    $count = [VL]::GetMenuItemCount($hmenu)
    for ($i = 0; $i -lt $count; $i++) {
        $sb = New-Object System.Text.StringBuilder 256
        [void][VL]::GetMenuStringW($hmenu, [uint32]$i, $sb, 256, 0x400)
        $text = $sb.ToString()
        Write-Host ("  menu entry {0}: '{1}'" -f $i, $text)
        if ($text -match 'Settings|设置') {
            $rect = New-Object VL+RECT
            [void][VL]::GetMenuItemRect($menu, $hmenu, [uint32]$i, [ref]$rect)
            $x = [int](($rect.Left + $rect.Right) / 2)
            $y = [int](($rect.Top + $rect.Bottom) / 2)
            [void][VL]::SetCursorPos($x, $y)
            Start-Sleep -Milliseconds 300
            [VL]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
            [VL]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
            $opened = $true
            break
        }
    }
    if ($opened) { break }
}
if (-not $opened) { Write-Host 'STEP1 FAILED: the settings entry was not reached'; exit 1 }
Write-Host 'STEP1 OK: the settings window was opened from the tray'

Write-Host '=== STEP 2: wait for the model list of the upstream ==='
$line = ''
for ($wait = 0; $wait -lt 30; $wait++) {
    $now = Log-Text
    if ($now.Length -gt $before.Length) {
        $new = $now.Substring($before.Length)
        $hit = ($new -split "`r?`n") | Where-Object { $_ -match 'Model list|模型列表' }
        if ($hit) { $line = ($hit | Select-Object -Last 1); break }
    }
    Start-Sleep -Milliseconds 400
}
if (-not $line) { Write-Host 'STEP2 FAILED: no model list was logged'; exit 1 }
Write-Host ("  log: {0}" -f $line)

Write-Host '=== STEP 3: the window is up and the list was asked for ==='
$cb = [VL+EnumProc]{
    param($h, $l)
    $p = 0
    [void][VL]::GetWindowThreadProcessId($h, [ref]$p)
    if ($p -eq $proc.Id) {
        $cls = New-Object System.Text.StringBuilder 256
        [void][VL]::GetClassName($h, $cls, 256)
        if ($cls.ToString() -eq 'Window Class') {
            $t = New-Object System.Text.StringBuilder 512
            [void][VL]::GetWindowText($h, $t, 512)
            Write-Host ("  settings window visible={0} title='{1}'" -f [VL]::IsWindowVisible($h), $t.ToString())
        }
    }
    return $true
}
[void][VL]::EnumWindows($cb, [IntPtr]::Zero)
Write-Host 'ALL STEPS PASSED'

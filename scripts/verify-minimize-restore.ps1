# End-to-end check of the settings window: open it from the tray, minimize it,
# and open it from the tray again.
#
# The tray menu is driven with a real mouse click on the tray icon and the
# real keyboard, so the whole chain is exercised the way the user does it:
# muda shows the menu, the menu sends the event, the tray thread brings the
# window back. (Driving the menu through its numeric Win32 command ids is not
# usable: muda hands out those ids from a counter that shifts every time the
# menu is rebuilt.)
param(
    [int]$IconX = 0,
    [int]$IconY = 0,
    [switch]$SkipIcons
)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices;
public class VM {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumChildWindows(IntPtr p, EnumProc cb, IntPtr l);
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
  [DllImport("user32.dll")] public static extern void keybd_event(byte k, byte s, uint f, IntPtr e);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(POINT p);
  [DllImport("user32.dll")] public static extern IntPtr GetMenu(IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr SendMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern int GetMenuItemCount(IntPtr m);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetMenuStringW(IntPtr m, uint pos, StringBuilder s, int max, uint flags);
  [DllImport("user32.dll")] public static extern bool GetMenuItemRect(IntPtr w, IntPtr m, uint pos, out RECT r);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
}
'@

$proc = Get-Process local-api-switch -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { Write-Host 'NO PROCESS'; exit 1 }
$log = "$env:APPDATA\local-api-switch\startup.log"

function Find-Windows($procId) {
    $list = New-Object System.Collections.ArrayList
    $cb = [VM+EnumProc]{
        param($h, $l)
        $p = 0
        [void][VM]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -eq $procId) {
            $t = New-Object System.Text.StringBuilder 512
            [void][VM]::GetWindowText($h, $t, 512)
            $cls = New-Object System.Text.StringBuilder 256
            [void][VM]::GetClassName($h, $cls, 256)
            [void]$list.Add([pscustomobject]@{ H = $h; Title = $t.ToString(); Class = $cls.ToString() })
        }
        return $true
    }
    [void][VM]::EnumWindows($cb, [IntPtr]::Zero)
    return $list
}

function Settings-Window($procId) {
    (Find-Windows $procId) | Where-Object { $_.Class -eq 'Window Class' } | Select-Object -First 1
}

function State($label, $hwnd) {
    $r = New-Object VM+RECT
    [void][VM]::GetWindowRect($hwnd, [ref]$r)
    Write-Host ("{0}: visible={1} iconic={2} rect={3},{4}-{5},{6}" -f `
        $label, [VM]::IsWindowVisible($hwnd), [VM]::IsIconic($hwnd), $r.Left, $r.Top, $r.Right, $r.Bottom)
}

function Log-Length {
    if (-not (Test-Path $log)) { return 0 }
    $fs = New-Object System.IO.FileStream($log, [System.IO.FileMode]::Open,
        [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
    try {
        $sr = New-Object System.IO.StreamReader($fs, [System.Text.Encoding]::UTF8)
        $all = $sr.ReadToEnd()
    } finally { $sr.Dispose(); $fs.Dispose() }
    return $all.Length
}

function Log-Since($mark) {
    if (-not (Test-Path $log)) { return '' }
    # The application keeps the log file open, so it is read with sharing.
    $fs = New-Object System.IO.FileStream($log, [System.IO.FileMode]::Open,
        [System.IO.FileAccess]::Read, [System.IO.FileShare]::ReadWrite)
    try {
        $sr = New-Object System.IO.StreamReader($fs, [System.Text.Encoding]::UTF8)
        $all = $sr.ReadToEnd()
    } finally { $sr.Dispose(); $fs.Dispose() }
    if ($all.Length -le $mark) { return '' }
    $all.Substring($mark)
}

function Log-Tail {
    if (Test-Path $log) { Get-Content $log -Tail 8 } else { Write-Host '(no log file)' }
}

# The popup menu of the tray icon is a classic Win32 menu window. Only the
# menus of the running instance are of interest.
function Find-Menu-Window($procId) {
    $script:menuHwnd = [IntPtr]::Zero
    $cb = [VM+EnumProc]{
        param($h, $l)
        $p = 0
        [void][VM]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -ne $procId) { return $true }
        $cls = New-Object System.Text.StringBuilder 256
        [void][VM]::GetClassName($h, $cls, 256)
        if ($cls.ToString() -eq '#32768' -and [VM]::IsWindowVisible($h)) {
            $script:menuHwnd = $h
            return $false
        }
        return $true
    }
    [void][VM]::EnumWindows($cb, [IntPtr]::Zero)
    return $script:menuHwnd
}

function Send-Key([byte]$key, [int]$times = 1) {
    for ($i = 0; $i -lt $times; $i++) {
        [VM]::keybd_event($key, 0, 0, [IntPtr]::Zero)
        [VM]::keybd_event($key, 0, 2, [IntPtr]::Zero)
        Start-Sleep -Milliseconds 120
    }
}

# Right click the tray icon and click the "Settings..." entry of the menu.
#
# The popup is a classic Win32 menu window, so its entries are read with the
# menu API: the entry is found by its text and clicked where it really is.
function Open-From-Tray($icons, [int]$label) {
    foreach ($icon in $icons) {
        $mark = Log-Length
        $old = New-Object VM+POINT
        [void][VM]::GetCursorPos([ref]$old)
        Send-Key 0x1B 1                    # close a menu that is still open
        Start-Sleep -Milliseconds 200
        [void][VM]::SetCursorPos($icon.X, $icon.Y)
        Start-Sleep -Milliseconds 250
        [VM]::mouse_event(0x0008, 0, 0, 0, [IntPtr]::Zero)   # right button down
        [VM]::mouse_event(0x0010, 0, 0, 0, [IntPtr]::Zero)   # right button up
        Start-Sleep -Milliseconds 800
        $menu = Find-Menu-Window $proc.Id
        if ($menu -eq [IntPtr]::Zero) {
            Write-Host ("  no popup menu appeared at ({0},{1})" -f $icon.X, $icon.Y)
            [void][VM]::SetCursorPos($old.X, $old.Y)
            continue
        }
        # MN_GETHMENU gives the menu of the popup window.
        $hmenu = [VM]::SendMessage($menu, 0x01E1, [IntPtr]::Zero, [IntPtr]::Zero)
        $count = if ($hmenu -ne [IntPtr]::Zero) { [VM]::GetMenuItemCount($hmenu) } else { 0 }
        $mr = New-Object VM+RECT
        [void][VM]::GetWindowRect($menu, [ref]$mr)
        Write-Host ("  popup 0x{0:x} rect={1},{2}-{3},{4} menu=0x{5:x} entries={6}" -f `
            [int64]$menu, $mr.Left, $mr.Top, $mr.Right, $mr.Bottom, [int64]$hmenu, $count)
        $clicked = $false
        for ($i = 0; $i -lt $count; $i++) {
            $sb = New-Object System.Text.StringBuilder 256
            [void][VM]::GetMenuStringW($hmenu, [uint32]$i, $sb, 256, 0x400)   # MF_BYPOSITION
            $text = $sb.ToString()
            Write-Host ("  menu entry {0}: '{1}'" -f $i, $text)
            if ($text -match 'Settings|设置') {
                $rect = New-Object VM+RECT
                [void][VM]::GetMenuItemRect($menu, $hmenu, [uint32]$i, [ref]$rect)
                $x = [int](($rect.Left + $rect.Right) / 2)
                $y = [int](($rect.Top + $rect.Bottom) / 2)
                Write-Host ("  clicking '{0}' at ({1},{2})" -f $text, $x, $y)
                [void][VM]::SetCursorPos($x, $y)
                Start-Sleep -Milliseconds 250
                [VM]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
                [VM]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
                $clicked = $true
                break
            }
        }
        Start-Sleep -Milliseconds 900
        # The application writes the line from its own threads, so the log is
        # watched for a moment instead of read once.
        $new = ''
        for ($wait = 0; $wait -lt 20; $wait++) {
            $new = Log-Since $mark
            if ($new -match 'open the settings window|shown right away|打开设置窗口|立即显示') { break }
            Start-Sleep -Milliseconds 300
        }
        [void][VM]::SetCursorPos($old.X, $old.Y)
        if ($clicked -and ($new -match 'open the settings window|shown right away|打开设置窗口|立即显示')) {
            Write-Host ("  the tray menu opened the settings window (icon {0},{1})" -f $icon.X, $icon.Y)
            return $true
        }
        Write-Host ("  the settings entry was not reached: {0}" -f (($new -replace '\s+', ' ').Trim()))
    }
    Write-Host ("STEP{0} FAILED: the settings entry of the tray menu was not reached" -f $label)
    return $false
}

# The tray icons of the running instance, taken from the taskbar.
function Find-Tray-Icons {
    if ($IconX -gt 0) { return @([pscustomobject]@{ X = $IconX; Y = $IconY }) }
    Add-Type -AssemblyName UIAutomationClient
    Add-Type -AssemblyName UIAutomationTypes
    $root = [System.Windows.Automation.AutomationElement]::RootElement
    $taskbar = $root.FindFirst([System.Windows.Automation.TreeScope]::Children,
        (New-Object System.Windows.Automation.PropertyCondition(
            [System.Windows.Automation.AutomationElement]::ClassNameProperty, 'Shell_TrayWnd')))
    if (-not $taskbar) { Write-Host 'NO TASKBAR ELEMENT'; return @() }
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

Write-Host '=== STEP 0: find the tray icons ==='
$icons = Find-Tray-Icons
foreach ($i in $icons) { Write-Host ("  tray icon at ({0},{1})" -f $i.X, $i.Y) }
if ($icons.Count -eq 0) { Write-Host 'NO TRAY ICON FOUND'; exit 1 }

$w = Settings-Window $proc.Id
if (-not $w) { Write-Host 'NO SETTINGS WINDOW'; exit 1 }

Write-Host '=== STEP 1: open the window from the tray menu ==='
if (-not (Open-From-Tray $icons 1)) { Log-Tail; exit 1 }
Start-Sleep -Milliseconds 800
$w = Settings-Window $proc.Id
State 'STEP1 open      ' $w.H
if (-not [VM]::IsWindowVisible($w.H)) { Write-Host 'STEP1 FAILED: the window is not visible'; Log-Tail; exit 1 }

Write-Host '=== STEP 2: minimize the window ==='
$r = New-Object VM+RECT
[void][VM]::GetWindowRect($w.H, [ref]$r)
$old = New-Object VM+POINT
[void][VM]::GetCursorPos([ref]$old)
foreach ($dx in 115, 95, 75, 55, 35) {
    $x = $r.Right - $dx
    $y = $r.Top + 10
    [void][VM]::SetForegroundWindow($w.H)
    Start-Sleep -Milliseconds 250
    [void][VM]::SetCursorPos($x, $y)
    Start-Sleep -Milliseconds 200
    Write-Host ("  clicking minimize at ({0},{1})" -f $x, $y)
    [VM]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
    [VM]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 1000
    if ([VM]::IsIconic($w.H)) { break }
}
[void][VM]::SetCursorPos($old.X, $old.Y)
State 'STEP2 minimized ' $w.H
if (-not [VM]::IsIconic($w.H)) {
    Write-Host '  the title bar button was not found, minimizing with WM_SYSCOMMAND'
    [void][VM]::PostMessage($w.H, 0x0112, [IntPtr]0xF020, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 900
    State 'STEP2 minimized ' $w.H
}
if (-not [VM]::IsIconic($w.H)) { Write-Host 'STEP2 FAILED: the window was not minimized'; exit 1 }

Write-Host '=== STEP 3: open the window from the tray menu again ==='
if (-not (Open-From-Tray $icons 3)) { Log-Tail; exit 1 }
Start-Sleep -Milliseconds 1200
State 'STEP3 reopened  ' $w.H
$ok = $true
if (-not [VM]::IsWindowVisible($w.H)) { Write-Host 'STEP3 FAILED: the window is not visible'; $ok = $false }
if ([VM]::IsIconic($w.H)) { Write-Host 'STEP3 FAILED: the window came back minimized'; $ok = $false }
# The window has to stay restored: winit still thinks it is minimized and
# would put it back on the next style change.
Start-Sleep -Seconds 3
State 'STEP3 settled  ' $w.H
if ([VM]::IsIconic($w.H)) { Write-Host 'STEP3 FAILED: the window went back to the minimized state'; $ok = $false }
if (-not $ok) { Log-Tail; exit 1 }
Write-Host 'STEP3 OK: the minimized window came back from the tray and stayed restored'

Write-Host '=== STEP 4: the close button still hides the window, the tray brings it back ==='
$r = New-Object VM+RECT
[void][VM]::GetWindowRect($w.H, [ref]$r)
$cx = $r.Right - 16
$cy = $r.Top + 10
[void][VM]::SetForegroundWindow($w.H)
Start-Sleep -Milliseconds 300
[void][VM]::SetCursorPos($cx, $cy)
Start-Sleep -Milliseconds 200
[VM]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
[VM]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
Start-Sleep -Milliseconds 1200
[void][VM]::SetCursorPos($old.X, $old.Y)
State 'STEP4 closed   ' $w.H
if ([VM]::IsWindowVisible($w.H)) {
    Write-Host '  the window is still visible, sending WM_CLOSE'
    [void][VM]::PostMessage($w.H, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 1200
    State 'STEP4 closed   ' $w.H
}
if ([VM]::IsWindowVisible($w.H)) { Write-Host 'STEP4 FAILED: the close button did not hide the window'; Log-Tail; exit 1 }
if (-not (Open-From-Tray $icons 4)) { Log-Tail; exit 1 }
Start-Sleep -Milliseconds 1000
State 'STEP4 reopened ' $w.H
if (-not [VM]::IsWindowVisible($w.H)) { Write-Host 'STEP4 FAILED: the window did not come back'; Log-Tail; exit 1 }
Write-Host 'STEP4 OK: the hidden window came back from the tray'

Write-Host '=== startup.log tail ==='
Log-Tail
Write-Host 'ALL STEPS PASSED'

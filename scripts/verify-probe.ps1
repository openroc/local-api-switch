# End-to-end check of the connectivity test in the real window.
#
# The button cannot be found by name (egui paints itself, there are no native
# controls), so the click is done on the predicted position and the answer is
# taken from the log of the program: every finished test writes a line.
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System;
using System.Text;
using System.Runtime.InteropServices;
public class PB {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, uint dx, uint dy, uint d, IntPtr e);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int n);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
}
'@

$log = Join-Path $env:APPDATA 'local-api-switch\startup.log'
function Get-LogText {
  if (Test-Path $log) { return (Get-Content -Raw -Encoding UTF8 $log) }
  return ''
}

$proc = Get-Process -Name 'local-api-switch' -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { throw 'the program is not running' }
Write-Host "PID=$($proc.Id)"

function Find-SettingsWindow {
  $script:handle = [IntPtr]::Zero
  $cb = [PB+EnumProc] {
    param($h, $l)
    $pid2 = 0
    [PB]::GetWindowThreadProcessId($h, [ref]$pid2) | Out-Null
    if ($pid2 -eq $proc.Id) {
      $sb = New-Object Text.StringBuilder 256
      [PB]::GetWindowText($h, $sb, 256) | Out-Null
      if ($sb.ToString() -like '*转发层*') { $script:handle = $h; return $false }
    }
    return $true
  }
  [PB]::EnumWindows($cb, [IntPtr]::Zero) | Out-Null
  return $script:handle
}

$handle = Find-SettingsWindow
if ($handle -eq [IntPtr]::Zero) {
  # Open the window through the tray menu. The ids are handed out from 1000
  # upwards in the order of the menu items, so "Settings..." is found before
  # "Quit" - the loop never reaches it.
  Write-Host 'opening the settings window through the tray menu...'
  for ($id = 1000; $id -le 1004; $id++) {
    & '.\scripts\drive-tray-menu.ps1' -Ids $id | Out-Null
    Start-Sleep -Milliseconds 600
    $handle = Find-SettingsWindow
    if ($handle -ne [IntPtr]::Zero) { Write-Host "the settings window was opened by menu id $id"; break }
  }
}
if ($handle -eq [IntPtr]::Zero) { throw 'the settings window was not found' }

$rect = New-Object PB+RECT
[PB]::GetClientRect($handle, [ref]$rect) | Out-Null
$clientW = $rect.R - $rect.L
$clientH = $rect.B - $rect.T
$origin = New-Object PB+POINT
$origin.X = 0; $origin.Y = 0
[PB]::ClientToScreen($handle, [ref]$origin) | Out-Null
Write-Host "WINDOW=$handle client=${clientW}x${clientH} origin=($($origin.X),$($origin.Y))"

[PB]::ShowWindow($handle, 9) | Out-Null
[PB]::SetForegroundWindow($handle) | Out-Null
Start-Sleep -Milliseconds 600

function Click-At($x, $y) {
  [PB]::SetCursorPos($x, $y) | Out-Null
  Start-Sleep -Milliseconds 120
  [PB]::mouse_event(0x0002, 0, 0, 0, [IntPtr]::Zero)
  Start-Sleep -Milliseconds 40
  [PB]::mouse_event(0x0004, 0, 0, 0, [IntPtr]::Zero)
  Start-Sleep -Milliseconds 250
}

# The headless layout puts the button at (842, 54); the real window shows one
# line more above the editor, so the button sits a bit lower. The neighbourhood
# is scanned, the log tells when the test was started.
$before = (Get-LogText).Length
$hit = $null
for ($dy = 58; $dy -le 92 -and -not $hit; $dy += 4) {
  for ($dx = 812; $dx -le 884; $dx += 6) {
    Click-At ($origin.X + $dx) ($origin.Y + $dy)
    $now = Get-LogText
    if ($now.Length -gt $before -and $now.Substring($before) -match '连通性测试') {
      $hit = "$dx,$dy"
      break
    }
  }
}
if (-not $hit) { Write-Host 'RESULT: the connectivity test button was not found'; exit 1 }
Write-Host "the test was started by a click at client ($hit)"

# Wait for the answer of the test.
$deadline = (Get-Date).AddSeconds(40)
$line = ''
while ((Get-Date) -lt $deadline) {
  Start-Sleep -Milliseconds 500
  $text = Get-LogText
  if ($text.Length -gt $before) {
    $new = $text.Substring($before)
    $m = [regex]::Match($new, '连通性测试[^\r\n]*')
    if ($m.Success) { $line = $m.Value; break }
  }
}
if (-not $line) { Write-Host 'RESULT: the test was started but never reported a result'; exit 1 }
Write-Host "RESULT: $line"

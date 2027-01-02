$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices;
public class CW {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
}
'@

$proc = Get-Process local-api-switch -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { Write-Host 'NO PROCESS'; exit 1 }
Write-Host "PID=$($proc.Id)"

$found = New-Object System.Collections.ArrayList
$cb = [CW+EnumProc]{
  param($h, $l)
  $pid2 = 0
  [void][CW]::GetWindowThreadProcessId($h, [ref]$pid2)
  if ($pid2 -eq $proc.Id) {
    $sb = New-Object System.Text.StringBuilder 512
    [void][CW]::GetWindowText($h, $sb, 512)
    [void]$found.Add([pscustomobject]@{ H = $h; Title = $sb.ToString(); Visible = [CW]::IsWindowVisible($h) })
  }
  return $true
}
[void][CW]::EnumWindows($cb, [IntPtr]::Zero)
$found | ForEach-Object { Write-Host ("H={0} visible={1} title='{2}'" -f $_.H, $_.Visible, $_.Title) }

$target = $found | Where-Object { $_.Title -like '*Forwarder Settings*' -or $_.Title -like '*转发层*' } | Select-Object -First 1
if (-not $target) { $target = $found | Where-Object { $_.Visible -and $_.Title -ne '' } | Select-Object -First 1 }
if (-not $target) { Write-Host 'NO TARGET WINDOW'; exit 1 }

Write-Host "posting WM_CLOSE to $($target.H)"
[void][CW]::PostMessage($target.H, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)
Start-Sleep -Milliseconds 1500
$after = [CW]::IsWindowVisible($target.H)
Write-Host "after 1.5s: visible=$after"
Write-Host '--- startup.log tail ---'
Get-Content "$env:APPDATA\local-api-switch\startup.log" -Tail 12

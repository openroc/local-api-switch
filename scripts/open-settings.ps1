# Open the settings window through the real tray menu, whatever the current
# command ids are, by posting WM_COMMAND ids until the window shows up.
param(
    [int]$First = 1000,
    [int]$Last = 1040
)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices;
public class TO {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
}
'@

$proc = Get-Process local-api-switch -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { Write-Host 'NO PROCESS'; exit 1 }

$tray = [IntPtr]::Zero
$settings = [IntPtr]::Zero
$cb = [TO+EnumProc]{
    param($h, $l)
    $p = 0
    [void][TO]::GetWindowThreadProcessId($h, [ref]$p)
    if ($p -eq $proc.Id) {
        $cls = New-Object System.Text.StringBuilder 256
        [void][TO]::GetClassName($h, $cls, 256)
        if ($cls.ToString() -eq 'tray_icon_app') { $script:tray = $h }
        $t = New-Object System.Text.StringBuilder 512
        [void][TO]::GetWindowText($h, $t, 512)
        $title = $t.ToString()
        if ($title -like '*Forwarder Settings*' -or $title -like '*转发层*') { $script:settings = $h }
    }
    return $true
}
[void][TO]::EnumWindows($cb, [IntPtr]::Zero)

if ($tray -eq [IntPtr]::Zero) { Write-Host 'NO TRAY WINDOW'; exit 1 }
Write-Host ("TRAY=0x{0}" -f $tray.ToInt64().ToString('X'))

for ($id = $First; $id -le $Last; $id++) {
    [void][TO]::PostMessage($tray, 0x0111, [IntPtr]$id, [IntPtr]::Zero)
    Start-Sleep -Milliseconds 350
    $cb2 = [TO+EnumProc]{
        param($h, $l)
        $p = 0
        [void][TO]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -eq $proc.Id) {
            $t = New-Object System.Text.StringBuilder 512
            [void][TO]::GetWindowText($h, $t, 512)
            $title = $t.ToString()
            if (($title -like '*Forwarder Settings*' -or $title -like '*转发层*') -and [TO]::IsWindowVisible($h)) {
                $script:settings = $h
                return $false
            }
        }
        return $true
    }
    [void][TO]::EnumWindows($cb2, [IntPtr]::Zero)
    if ($settings -ne [IntPtr]::Zero -and [TO]::IsWindowVisible($settings)) {
        Write-Host ("OPENED with id={0} window=0x{1}" -f $id, $settings.ToInt64().ToString('X'))
        exit 0
    }
}
Write-Host 'NOT OPENED'
exit 1

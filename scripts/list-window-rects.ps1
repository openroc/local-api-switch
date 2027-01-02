# Print every top level window of the app with its class, title, rect and
# visibility: a stray visible window could swallow the click on "X".
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @'
using System; using System.Text; using System.Runtime.InteropServices;
public class WI {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int m);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
}
'@

$proc = Get-Process local-api-switch -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $proc) { Write-Host 'NO PROCESS'; exit 1 }

$cb = [WI+EnumProc]{
    param($h, $l)
    $p = 0
    [void][WI]::GetWindowThreadProcessId($h, [ref]$p)
    if ($p -eq $proc.Id) {
        $cls = New-Object System.Text.StringBuilder 256
        [void][WI]::GetClassName($h, $cls, 256)
        $t = New-Object System.Text.StringBuilder 512
        [void][WI]::GetWindowText($h, $t, 512)
        $r = New-Object WI+RECT
        [void][WI]::GetWindowRect($h, [ref]$r)
        Write-Host ("hwnd=0x{0} vis={1} class='{2}' title='{3}' rect={4},{5}-{6},{7}" -f `
            $h.ToInt64().ToString('X'), [WI]::IsWindowVisible($h), $cls.ToString(), $t.ToString(), $r.Left, $r.Top, $r.Right, $r.Bottom)
    }
    return $true
}
[void][WI]::EnumWindows($cb, [IntPtr]::Zero)

param(
  [Parameter(Mandatory = $true)][string]$Exe,
  [string]$Language = "",
  [Parameter(Mandatory = $true)][string]$Output
)

# Launch the settings window in CI test mode, wait for it to appear and save a
# cropped screenshot. Works without a GPU driver thanks to Mesa llvmpipe,
# which the caller places next to the exe.

$env:GALLIUM_DRIVER = "llvmpipe"
$env:MESA_LOADER_DRIVER_OVERRIDE = "llvmpipe"
$env:LIBGL_ALWAYS_SOFTWARE = "1"
$env:MESA_GL_VERSION_OVERRIDE = "4.5"
$env:PATH = "$PWD\testrun;$PWD\dist;$env:PATH"

$arguments = "--test-mode"
if ($Language) {
  $arguments = "$arguments --lang $Language"
}

Write-Host "Exe: $Exe; args: $arguments; local opengl32: $(Test-Path 'testrun\opengl32.dll')"
$proc = Start-Process -FilePath $Exe -ArgumentList $arguments -WorkingDirectory (Split-Path $Exe) -PassThru

Add-Type @"
using System;
using System.Runtime.InteropServices;
public class WinCap {
  [StructLayout(LayoutKind.Sequential)]
  public struct RECT { public int Left; public int Top; public int Right; public int Bottom; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hWnd, out RECT rect);
  [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr hWnd, int attr, out RECT rect, int size);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hWnd, IntPtr hdc, uint flags);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int cmd);
}
"@

try {
  $hwnd = [IntPtr]::Zero
  for ($i = 0; $i -lt 30; $i++) {
    Start-Sleep -Milliseconds 500
    $proc.Refresh()
    if ($proc.HasExited) { break }
    if ($proc.MainWindowHandle -ne [IntPtr]::Zero) {
      $hwnd = $proc.MainWindowHandle
      break
    }
  }

  if ($hwnd -eq [IntPtr]::Zero) {
    $log = Join-Path $env:APPDATA "DesktopCleaner\test-mode.log"
    if (Test-Path $log) { Get-Content $log }
    throw "settings window did not appear"
  }

  # Let egui render the first frame.
  Start-Sleep -Seconds 2
  [WinCap]::ShowWindow($hwnd, 9) | Out-Null
  $foregrounded = [WinCap]::SetForegroundWindow($hwnd)
  Start-Sleep -Seconds 1

  # DWMWA_EXTENDED_FRAME_BOUNDS excludes the invisible DWM shadow, which a
  # plain GetWindowRect would include and show the desktop bleeding through.
  $rect = New-Object WinCap+RECT
  $dwm = [WinCap]::DwmGetWindowAttribute(
    $hwnd, 9, [ref]$rect, [System.Runtime.InteropServices.Marshal]::SizeOf($rect))
  if ($dwm -ne 0) {
    [WinCap]::GetWindowRect($hwnd, [ref]$rect) | Out-Null
  }
  $width = $rect.Right - $rect.Left
  $height = $rect.Bottom - $rect.Top

  Add-Type -AssemblyName System.Drawing
  $bitmap = New-Object System.Drawing.Bitmap $width, $height
  $graphics = [System.Drawing.Graphics]::FromImage($bitmap)

  if ($foregrounded) {
    # Foreground window: capture the real GPU frame.
    $graphics.CopyFromScreen($rect.Left, $rect.Top, 0, 0, (New-Object System.Drawing.Size $width, $height))
  } else {
    # Otherwise ask the window to render itself into memory.
    $hdc = $graphics.GetHdc()
    [WinCap]::PrintWindow($hwnd, $hdc, 2) | Out-Null
    $graphics.ReleaseHdc($hdc)
  }

  $graphics.Dispose()
  $bitmap.Save($Output, [System.Drawing.Imaging.ImageFormat]::Png)
  $bitmap.Dispose()
  Write-Host "Saved screenshot to $Output"
} finally {
  if (-not $proc.HasExited) { Stop-Process -Id $proc.Id -Force }
}

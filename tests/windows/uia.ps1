# Use Windows' built-in UI Automation to inspect GPUI controls via AccessKit cross-process.
param([long]$Window, [string]$Invoke, [string]$Focus, [string]$Screenshot)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$root = [System.Windows.Automation.AutomationElement]::FromHandle([IntPtr]$Window)
if ($Screenshot) {
    Add-Type -AssemblyName System.Drawing
    $rect = $root.Current.BoundingRectangle
    $image = New-Object System.Drawing.Bitmap ([int]$rect.Width), ([int]$rect.Height)
    $graphics = [System.Drawing.Graphics]::FromImage($image)
    $graphics.CopyFromScreen([int]$rect.X, [int]$rect.Y, 0, 0, $image.Size)
    $image.Save($Screenshot, [System.Drawing.Imaging.ImageFormat]::Png)
    $graphics.Dispose()
    $image.Dispose()
    exit 0
}
$items = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants,
    [System.Windows.Automation.Condition]::TrueCondition)
if ($Focus) {
    foreach ($item in $items) {
        if ($item.Current.Name -eq $Focus -and $item.Current.IsKeyboardFocusable) {
            $item.SetFocus()
            # GPUI queues the focus action. Wait for its next accessibility update.
            $timer = [System.Diagnostics.Stopwatch]::StartNew()
            while (-not $item.Current.HasKeyboardFocus) {
                if ($timer.Elapsed.TotalSeconds -ge 10) { throw "Timed out focusing $Focus" }
                Start-Sleep -Milliseconds 25
            }
            exit 0
        }
    }
    throw "Field not found: $Focus"
}
if ($Invoke) {
    foreach ($item in $items) {
        if ($item.Current.Name -eq $Invoke -and $item.Current.ControlType -eq [System.Windows.Automation.ControlType]::Button) {
            $pattern = $item.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
            $pattern.Invoke()
            exit 0
        }
    }
    throw "Button not found: $Invoke"
}
$items | ForEach-Object { $_.Current.Name }

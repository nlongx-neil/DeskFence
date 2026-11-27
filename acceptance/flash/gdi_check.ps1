Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Windows.Forms
$b = [System.Windows.Forms.SystemInformation]::VirtualScreen
$bmp = New-Object System.Drawing.Bitmap 640, 360
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $bmp.Size, [System.Drawing.CopyPixelOperation]::SourceCopy)
$bmp.Save("$PSScriptRoot\gdi-check.png")
$g.Dispose()
$bmp.Dispose()
"ok $b"

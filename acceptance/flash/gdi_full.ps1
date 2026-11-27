Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Windows.Forms
$b = [System.Windows.Forms.SystemInformation]::VirtualScreen
$bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size, [System.Drawing.CopyPixelOperation]::SourceCopy)
$small = New-Object System.Drawing.Bitmap 1280, 720
$g2 = [System.Drawing.Graphics]::FromImage($small)
$g2.DrawImage($bmp, 0, 0, 1280, 720)
$small.Save("$PSScriptRoot\gdi-full.png")
$g.Dispose(); $g2.Dispose(); $bmp.Dispose(); $small.Dispose()
"ok $b"

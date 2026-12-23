param([string]$Src = 'C:\Users\hai-3\Downloads\health-white-1024.png')
# Renders the Glass Home master logo into every Windows icon size (PNG),
# for both the in-app brand set and the taskbar/exe icon set.
Add-Type -AssemblyName System.Drawing
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$sizes = 16, 20, 24, 32, 40, 48, 64, 96, 128, 256
$srcBmp = [System.Drawing.Bitmap]::FromFile($Src)
foreach ($dir in @('assets\icons', 'assets\taskbar')) {
    $outDir = Join-Path $root $dir
    if (-not (Test-Path $outDir)) { New-Item -ItemType Directory -Path $outDir | Out-Null }
    foreach ($s in $sizes) {
        $bmp = New-Object System.Drawing.Bitmap $s, $s, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $g.CompositingMode = [System.Drawing.Drawing2D.CompositingMode]::SourceCopy
        $g.CompositingQuality = [System.Drawing.Drawing2D.CompositingQuality]::HighQuality
        $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $g.PixelOffsetMode = [System.Drawing.Drawing2D.PixelOffsetMode]::HighQuality
        $g.SmoothingMode = [System.Drawing.Drawing2D.SmoothingMode]::HighQuality
        $g.Clear([System.Drawing.Color]::Transparent)
        $attr = New-Object System.Drawing.Imaging.ImageAttributes
        $attr.SetWrapMode([System.Drawing.Drawing2D.WrapMode]::TileFlipXY)
        $g.DrawImage($srcBmp, (New-Object System.Drawing.Rectangle 0, 0, $s, $s), 0, 0, $srcBmp.Width, $srcBmp.Height, [System.Drawing.GraphicsUnit]::Pixel, $attr)
        $attr.Dispose()
        $g.Dispose()
        $out = Join-Path $outDir ("icon_{0}.png" -f $s)
        $bmp.Save($out, [System.Drawing.Imaging.ImageFormat]::Png)
        $bmp.Dispose()
    }
}
$srcBmp.Dispose()
Write-Output "rendered logo icons for $($sizes -join ', ')"

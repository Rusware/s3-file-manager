# Builds the app icons from assets/icon-art.jpg (square artwork, generated with Google Gemini):
# rounds the corners onto a transparent background and writes icon.ico, icon.png and icons/*.png.
# Run from the repo root on Windows: powershell -File assets/make-icon.ps1
$assets = Join-Path $PSScriptRoot '.'
Add-Type -AssemblyName System.Drawing
$art = [System.Drawing.Image]::FromFile((Join-Path $assets 'icon-art.jpg'))

function Draw-Icon([int]$size) {
    $bmp = New-Object System.Drawing.Bitmap($size, $size, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'; $g.InterpolationMode = 'HighQualityBicubic'; $g.PixelOffsetMode = 'HighQuality'
    $g.Clear([System.Drawing.Color]::Transparent)
    # A small margin, as app icons have, and corners rounded to about a fifth of the width.
    $inset = [math]::Max(0, [math]::Round($size * 0.04)); $w = $size - 2 * $inset; $r = $w * 0.22
    $path = New-Object System.Drawing.Drawing2D.GraphicsPath
    $path.AddArc($inset, $inset, 2 * $r, 2 * $r, 180, 90)
    $path.AddArc($inset + $w - 2 * $r, $inset, 2 * $r, 2 * $r, 270, 90)
    $path.AddArc($inset + $w - 2 * $r, $inset + $w - 2 * $r, 2 * $r, 2 * $r, 0, 90)
    $path.AddArc($inset, $inset + $w - 2 * $r, 2 * $r, 2 * $r, 90, 90)
    $path.CloseFigure()
    $g.SetClip($path)
    $g.DrawImage($art, $inset, $inset, $w, $w)
    $g.Dispose()
    return $bmp
}

function Png([System.Drawing.Bitmap]$bmp) {
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    return , $ms.ToArray()
}

New-Item -ItemType Directory -Force (Join-Path $assets 'icons') | Out-Null
foreach ($s in 32, 128, 256, 512, 1024) {
    # macOS takes 1024 px as a "2x" 512 px icon, and knows that by the name.
    $b = Draw-Icon $s
    $name = if ($s -eq 1024) { "512x512@2x" } else { "$($s)x$($s)" }
    $b.Save((Join-Path $assets "icons/$name.png"), [System.Drawing.Imaging.ImageFormat]::Png)
    if ($s -eq 256) { $b.Save((Join-Path $assets 'icon.png'), [System.Drawing.Imaging.ImageFormat]::Png) }
    $b.Dispose()
}

# ICO: header, one 16-byte directory entry per image, then the PNG data.
$sizes = 16, 24, 32, 48, 64, 128, 256
$pngs = @(foreach ($s in $sizes) { $b = Draw-Icon $s; , (Png $b); $b.Dispose() })
$out = New-Object System.IO.MemoryStream
$bw = New-Object System.IO.BinaryWriter($out)
$bw.Write([uint16]0); $bw.Write([uint16]1); $bw.Write([uint16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $s = $sizes[$i]; $dim = if ($s -ge 256) { 0 } else { $s }
    $bw.Write([byte]$dim); $bw.Write([byte]$dim); $bw.Write([byte]0); $bw.Write([byte]0)
    $bw.Write([uint16]1); $bw.Write([uint16]32); $bw.Write([uint32]$pngs[$i].Length); $bw.Write([uint32]$offset)
    $offset += $pngs[$i].Length
}
foreach ($p in $pngs) { $bw.Write($p) }
$bw.Flush()
[System.IO.File]::WriteAllBytes((Join-Path $assets 'icon.ico'), $out.ToArray())
$art.Dispose()
"icon.ico $($out.Length) bytes"

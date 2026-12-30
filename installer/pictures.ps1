# Draws the icon of the executable and the two pictures of the installer. To be
# run again, with PowerShell 7, to change them. icon.png is the one that eframe
# gives to the window of the application (MIT or Apache 2.0).
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing.Common
$root = Split-Path $PSScriptRoot -Parent

function Get-Color([string]$Hex, [int]$Alpha = 255) {
    [System.Drawing.Color]::FromArgb($Alpha, [System.Drawing.ColorTranslator]::FromHtml($Hex))
}
function New-Canvas([int]$Width, [int]$Height) {
    $picture = [System.Drawing.Bitmap]::new($Width, $Height, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $canvas = [System.Drawing.Graphics]::FromImage($picture)
    $canvas.SmoothingMode = 'AntiAlias'
    $canvas.InterpolationMode = 'HighQualityBicubic'
    $canvas.PixelOffsetMode = 'HighQuality'
    $picture, $canvas
}
function Add-Rounded($Canvas, $Brush, [single]$X, [single]$Y, [single]$Width, [single]$Height, [single]$Radius) {
    $path = [System.Drawing.Drawing2D.GraphicsPath]::new()
    $d = 2 * $Radius
    $path.AddArc($X, $Y, $d, $d, 180, 90)
    $path.AddArc($X + $Width - $d, $Y, $d, $d, 270, 90)
    $path.AddArc($X + $Width - $d, $Y + $Height - $d, $d, $d, 0, 90)
    $path.AddArc($X, $Y + $Height - $d, $d, $d, 90, 90)
    $path.CloseFigure()
    $Canvas.FillPath($Brush, $path)
}

# --- The icon ---------------------------------------------------------------
$icon = [System.Drawing.Image]::FromFile("$PSScriptRoot/icon.png")
$pictures = foreach ($size in 256, 128, 64, 48, 32, 24, 16) {
    $small, $canvas = New-Canvas $size $size
    $canvas.DrawImage($icon, 0, 0, $size, $size)
    $canvas.Dispose()
    $stream = [System.IO.MemoryStream]::new()
    $small.Save($stream, [System.Drawing.Imaging.ImageFormat]::Png)
    @{ Size = $size; Bytes = $stream.ToArray() }
}
# An .ico file: a header, an entry for each size, then the pictures.
$writer = [System.IO.BinaryWriter]::new([System.IO.File]::Create("$root/crates/vegars/icon.ico"))
foreach ($number in 0, 1, $pictures.Count) { $writer.Write([uint16]$number) }
$offset = 6 + 16 * $pictures.Count
foreach ($picture in $pictures) {
    # 256 does not fit in a byte: it is written 0.
    foreach ($number in ($picture.Size % 256), ($picture.Size % 256), 0, 0) { $writer.Write([byte]$number) }
    foreach ($number in 1, 32) { $writer.Write([uint16]$number) }
    foreach ($number in $picture.Bytes.Length, $offset) { $writer.Write([uint32]$number) }
    $offset += $picture.Bytes.Length
}
foreach ($picture in $pictures) { $writer.Write([byte[]]$picture.Bytes) }
$writer.Dispose()

# --- The installer: a timeline seen from above, and the icon --------------------
$side, $canvas = New-Canvas 480 918
$canvas.Clear((Get-Color '#1E1E1E'))
$random = [Random]::new(7)
for ($track = 0; $track -lt 13; $track++) {
    $y = 24 + 70 * $track
    $canvas.FillRectangle([System.Drawing.SolidBrush]::new((Get-Color '#242424')), 0, $y, 480, 58)
    $hex = if ($track % 2) { '#4C8E69' } else { '#4B74A6' }
    for ($x = - $random.Next(120); $x -lt 480) {
        $width = $random.Next(70, 230)
        Add-Rounded $canvas ([System.Drawing.SolidBrush]::new((Get-Color $hex 90))) $x $y $width 58 6
        $x += $width + 4 + $random.Next(3) * 18
    }
}
$canvas.FillRectangle([System.Drawing.SolidBrush]::new((Get-Color '#1E1E1E' 120)), 0, 0, 480, 918)
$canvas.DrawImage($icon, 90, 309, 300, 300)
$canvas.Dispose()
$side.Save("$root/installer/image.png")
$small, $canvas = New-Canvas 174 174
$canvas.DrawImage($icon, 0, 0, 174, 174)
$canvas.Dispose()
$small.Save("$root/installer/small.png")

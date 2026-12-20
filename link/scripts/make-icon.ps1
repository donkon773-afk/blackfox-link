# Иконка BlackFox Link: тёмный скруглённый квадрат, геометричная лиса в акцентном оранжевом,
# глаза и «связь» — цвет SIGNAL из темы приложения. Каждый размер рисуется заново, мелкие — без «связи».
#
#   .\make-icon.ps1 -Out ..\crates\bflink-app\assets\bflink.ico -Png64 ..\crates\bflink-app\assets\bflink-64.png
#
# ICO вшивается в bflink.exe (build.rs), PNG 64 px — иконка окна и панели задач.
param([string]$Out, [string]$PreviewPng, [string]$Png64)
Add-Type -AssemblyName System.Drawing

function C([int]$rgb, [int]$a = 255) { [System.Drawing.Color]::FromArgb($a, ($rgb -shr 16) -band 255, ($rgb -shr 8) -band 255, $rgb -band 255) }
function P([float[]]$xy, [float]$s) {
    $pts = New-Object 'System.Drawing.PointF[]' ($xy.Count / 2)
    for ($i = 0; $i -lt $pts.Count; $i++) { $pts[$i] = New-Object System.Drawing.PointF ($xy[2 * $i] * $s), ($xy[2 * $i + 1] * $s) }
    , $pts
}
function RoundRect([float]$x, [float]$y, [float]$w, [float]$h, [float]$r) {
    $p = New-Object System.Drawing.Drawing2D.GraphicsPath
    $p.AddArc($x, $y, 2 * $r, 2 * $r, 180, 90); $p.AddArc($x + $w - 2 * $r, $y, 2 * $r, 2 * $r, 270, 90)
    $p.AddArc($x + $w - 2 * $r, $y + $h - 2 * $r, 2 * $r, 2 * $r, 0, 90); $p.AddArc($x, $y + $h - 2 * $r, 2 * $r, 2 * $r, 90, 90)
    $p.CloseFigure(); $p
}

function Render([int]$size) {
    $s = $size / 256.0
    $bmp = New-Object System.Drawing.Bitmap $size, $size, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.SmoothingMode = 'AntiAlias'; $g.PixelOffsetMode = 'HighQuality'; $g.Clear([System.Drawing.Color]::Transparent)

    # фон
    $bg = RoundRect (8 * $s) (8 * $s) (240 * $s) (240 * $s) (52 * $s)
    $bgBrush = New-Object System.Drawing.Drawing2D.LinearGradientBrush (New-Object System.Drawing.PointF 0, 0), (New-Object System.Drawing.PointF $size, $size), (C 0x1b1e36), (C 0x07070d)
    $g.FillPath($bgBrush, $bg)
    if ($size -ge 48) { $g.DrawPath((New-Object System.Drawing.Pen (C 0x2c3050), ([Math]::Max(1, 3 * $s))), $bg) }

    # «связь»: две точки и линия под мордой (только на крупных размерах)
    if ($size -ge 48) {
        $pen = New-Object System.Drawing.Pen (C 0x22d3ee 170), (6 * $s)
        $g.DrawLine($pen, 46 * $s, 214 * $s, 210 * $s, 214 * $s)
        $dot = New-Object System.Drawing.SolidBrush (C 0x22d3ee)
        foreach ($x in 46, 210) { $g.FillEllipse($dot, ($x - 11) * $s, 203 * $s, 22 * $s, 22 * $s) }
    }

    # голова лисы
    $head = P @(50, 36, 104, 92, 152, 92, 206, 36, 218, 124, 128, 200, 38, 124) $s
    $fox = New-Object System.Drawing.Drawing2D.LinearGradientBrush (New-Object System.Drawing.PointF 0, (36 * $s)), (New-Object System.Drawing.PointF 0, (200 * $s)), (C 0xfb923c), (C 0xea580c)
    $g.FillPolygon($fox, $head)
    # внутренняя часть ушей
    $earIn = New-Object System.Drawing.SolidBrush (C 0x7c2d12)
    $g.FillPolygon($earIn, (P @(64, 58, 96, 92, 78, 104) $s))
    $g.FillPolygon($earIn, (P @(192, 58, 160, 92, 178, 104) $s))
    # светлая морда
    $muzzle = New-Object System.Drawing.SolidBrush (C 0xfff1e6)
    $g.FillPolygon($muzzle, (P @(38, 124, 102, 140, 128, 200) $s))
    $g.FillPolygon($muzzle, (P @(218, 124, 154, 140, 128, 200) $s))
    # нос
    $g.FillPolygon((New-Object System.Drawing.SolidBrush (C 0x07070d)), (P @(116, 182, 140, 182, 128, 200) $s))
    # глаза цвета SIGNAL
    $eye = New-Object System.Drawing.SolidBrush (C 0x22d3ee)
    $g.FillPolygon($eye, (P @(82, 116, 112, 126, 86, 132) $s))
    $g.FillPolygon($eye, (P @(174, 116, 144, 126, 170, 132) $s))

    $g.Dispose(); $bmp
}

$sizes = 256, 64, 48, 32, 24, 16
# 256 — PNG, меньшие — классический DIB (BGRA снизу вверх + пустая маска AND): его читает всё
function Dib($b) {
    $n = $b.Width; $ms = New-Object System.IO.MemoryStream; $w = New-Object System.IO.BinaryWriter $ms
    $mask = [int]([Math]::Ceiling($n / 32.0) * 4) * $n
    $w.Write([uint32]40); $w.Write([int32]$n); $w.Write([int32](2 * $n)); $w.Write([uint16]1); $w.Write([uint16]32)
    $w.Write([uint32]0); $w.Write([uint32](4 * $n * $n + $mask)); $w.Write([int32]0); $w.Write([int32]0); $w.Write([uint32]0); $w.Write([uint32]0)
    for ($y = $n - 1; $y -ge 0; $y--) { for ($x = 0; $x -lt $n; $x++) { $c = $b.GetPixel($x, $y); $w.Write([byte]$c.B); $w.Write([byte]$c.G); $w.Write([byte]$c.R); $w.Write([byte]$c.A) } }
    $w.Write((New-Object byte[] $mask)); $w.Flush(); , $ms.ToArray()
}
$pngs = foreach ($n in $sizes) {
    $b = Render $n
    if ($n -ge 256) { $ms = New-Object System.IO.MemoryStream; $b.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png); $data = $ms.ToArray() } else { $data = Dib $b }
    if ($n -eq 64 -and $Png64) { $b.Save($Png64, [System.Drawing.Imaging.ImageFormat]::Png) }
    if ($n -eq 256 -and $PreviewPng) { $b.Save($PreviewPng, [System.Drawing.Imaging.ImageFormat]::Png) }
    $b.Dispose(); , $data
}
# ICO: заголовок, каталог, затем PNG каждого размера
$fs = [System.IO.File]::Create($Out); $w = New-Object System.IO.BinaryWriter $fs
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $n = $sizes[$i]; $d = $pngs[$i]
    $w.Write([byte]($(if ($n -ge 256) { 0 } else { $n }))); $w.Write([byte]($(if ($n -ge 256) { 0 } else { $n })))
    $w.Write([byte]0); $w.Write([byte]0); $w.Write([uint16]1); $w.Write([uint16]32)
    $w.Write([uint32]$d.Length); $w.Write([uint32]$offset); $offset += $d.Length
}
foreach ($d in $pngs) { $w.Write($d) }
$w.Close()
"ico: $Out ($((Get-Item $Out).Length) байт, размеры $($sizes -join ', '))"

# Общий пролог встроенных плагинов BFCode (добавляется установщиком в начало tools.ps1).
# Continue: предупреждения нативных программ в stderr (git, nvidia-smi) не должны обрывать скрипт.
# Исключения .NET и throw по-прежнему ловит try/catch в каждом инструменте.
$ErrorActionPreference = 'Continue'
try { [Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false } catch {}
$A = $null
if ($env:BFCODE_ARGS) { try { $A = $env:BFCODE_ARGS | ConvertFrom-Json } catch {} }
function Arg([string]$Name, $Default) {
    if ($null -ne $A -and $null -ne $A.$Name -and "$($A.$Name)" -ne '') { return $A.$Name }
    return $Default
}
$Root = if ($env:BFCODE_WORK_DIR) { $env:BFCODE_WORK_DIR } else { (Get-Location).Path }
$Skip = @('.git', '.hg', '.svn', 'node_modules', 'target', '__pycache__', '.venv', 'venv', 'dist', 'build', '.idea', '.vs', 'bin', 'obj', '.next', '.cache')
# То же, что закрыто для самого BFCode: иначе плагин показал бы модели ключи и пароли проекта.
# dist, build и bin из $Skip сюда не входят: их только не обходят, но прочитать можно.
$Closed = @('.git', '.hg', '.svn', '.venv', 'venv', 'node_modules', '__pycache__', 'target', '.ssh', '.aws', '.gnupg', 'id_rsa', 'id_ed25519', 'credentials.json')
function Test-Closed([string]$Name) {
    return ($Closed -contains $Name) -or ($Name -match '^\.env|\.(pem|key|pfx|p12)$')
}
function InRoot([string]$Rel) {
    if (-not $Rel) { $Rel = '.' }
    $p = if ([IO.Path]::IsPathRooted($Rel)) { $Rel } else { Join-Path $Root $Rel }
    $full = [IO.Path]::GetFullPath($p).TrimEnd('\')
    $r = [IO.Path]::GetFullPath($Root).TrimEnd('\')
    if (-not ($full -eq $r -or $full.StartsWith($r + '\', [StringComparison]::OrdinalIgnoreCase))) { throw "Путь вне папки проекта: $Rel" }
    $at = $r
    foreach ($part in $full.Substring($r.Length).Split([char[]]'\', [StringSplitOptions]::RemoveEmptyEntries)) {
        # двоеточие — другой поток того же файла: `.env::$DATA`
        if ((Test-Closed $part) -or $part.Contains(':')) { throw "Путь закрыт для плагинов: $Rel" }
        $at = Join-Path $at $part
        $item = Get-Item -LiteralPath $at -Force -ErrorAction SilentlyContinue
        if (-not $item) { continue }
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Путь идёт через ссылку: $Rel" }
        # короткое имя (ENV~1) обошло бы проверку: сверяем с настоящим
        if ($part -match '~\d') {
            $real = @([IO.Directory]::GetFileSystemEntries((Split-Path -Parent $at), $part) | ForEach-Object { Split-Path -Leaf $_ })
            if ($real -notcontains $part) { throw "Путь закрыт для плагинов: $Rel" }
        }
    }
    return $full
}
function RelPath([string]$Full) {
    $r = [IO.Path]::GetFullPath($Root).TrimEnd('\')
    if ($Full.StartsWith($r, [StringComparison]::OrdinalIgnoreCase)) { $rel = $Full.Substring($r.Length).TrimStart('\').Replace('\', '/'); if ($rel) { return $rel } else { return '.' } }
    return $Full
}
function Get-ProjectFiles([string]$Dir, [int]$Max = 20000) {
    $out = New-Object System.Collections.Generic.List[System.IO.FileInfo]
    $queue = New-Object System.Collections.Generic.Queue[System.IO.DirectoryInfo]
    $queue.Enqueue((New-Object System.IO.DirectoryInfo $Dir))
    while ($queue.Count -gt 0 -and $out.Count -lt $Max) {
        $d = $queue.Dequeue()
        try { $items = $d.GetFileSystemInfos() } catch { continue }
        foreach ($i in $items) {
            if ($i.Attributes -band [IO.FileAttributes]::ReparsePoint) { continue }
            if ($i.Name.StartsWith('.') -and $i.Name -ne '.github') { continue }
            if ($i -is [System.IO.DirectoryInfo]) {
                if ($Skip -notcontains $i.Name.ToLower()) { $queue.Enqueue($i) }
            } elseif (-not (Test-Closed $i.Name) -and $i.Name -notmatch '^id_(rsa|ed25519)') {
                $out.Add($i)
            }
        }
    }
    # массив, а не ,$out: иначе конвейер получит один объект-список и Sort-Object не сработает
    return $out.ToArray()
}
function Size([double]$b) {
    if ($b -lt 1KB) { return "$b Б" }
    if ($b -lt 1MB) { return ('{0:N1} КБ' -f ($b / 1KB)) }
    if ($b -lt 1GB) { return ('{0:N1} МБ' -f ($b / 1MB)) }
    return ('{0:N2} ГБ' -f ($b / 1GB))
}


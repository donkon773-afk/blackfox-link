# BFCode plugin bf-code-stats: размер кода по языкам и самые большие файлы.
$Code = @('.rs', '.py', '.js', '.jsx', '.ts', '.tsx', '.mjs', '.cjs', '.c', '.h', '.cc', '.cpp', '.hpp', '.cs', '.java', '.kt', '.go', '.swift',
    '.rb', '.php', '.lua', '.sh', '.ps1', '.psm1', '.bat', '.cmd', '.sql', '.html', '.htm', '.css', '.scss', '.vue', '.svelte',
    '.sqf', '.sqs', '.hpp', '.ext', '.toml', '.yaml', '.yml', '.json', '.xml', '.md', '.txt', '.ini', '.cfg', '.gradle', '.cmake', '.r', '.dart', '.zig')

try {
    switch ($env:BFCODE_TOOL) {
        'loc' {
            $dir = InRoot (Arg 'path' '.')
            $top = [int](Arg 'top' 20)
            $stats = @{}
            $dirs = @{}
            foreach ($f in (Get-ProjectFiles $dir)) {
                $ext = $f.Extension.ToLower()
                if ($Code -notcontains $ext -or $f.Length -gt 2MB) { continue }
                $n = 0
                try { $n = [System.Linq.Enumerable]::Count([IO.File]::ReadLines($f.FullName)) } catch { continue }
                if (-not $stats.ContainsKey($ext)) { $stats[$ext] = [pscustomobject]@{ Ext = $ext; Files = 0; Lines = 0; Bytes = 0 } }
                $s = $stats[$ext]; $s.Files++; $s.Lines += $n; $s.Bytes += $f.Length
                $rel = RelPath $f.DirectoryName
                $first = if ($rel) { ($rel -split '/')[0] } else { '.' }
                if (-not $dirs.ContainsKey($first)) { $dirs[$first] = 0 }
                $dirs[$first] += $n
            }
            if ($stats.Count -eq 0) { 'Файлов с кодом не найдено.'; break }
            $rows = $stats.Values | Sort-Object Lines -Descending
            $total = ($rows | Measure-Object Lines -Sum).Sum
            "Строк кода и текста: $total в $(($rows | Measure-Object Files -Sum).Sum) файлах ($(RelPath $dir))"
            ''
            'Расширение   Файлов    Строк   Доля   Размер'
            foreach ($r in ($rows | Select-Object -First $top)) {
                $share = if ($total) { [math]::Round(100.0 * $r.Lines / $total, 1) } else { 0 }
                '{0,-11} {1,7} {2,8} {3,5}%   {4}' -f $r.Ext, $r.Files, $r.Lines, $share, (Size $r.Bytes)
            }
            ''
            'Строк по папкам верхнего уровня:'
            foreach ($d in ($dirs.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 12)) {
                '  {0,-28} {1,8}' -f $d.Key, $d.Value
            }
        }
        'big_files' {
            $dir = InRoot (Arg 'path' '.')
            $count = [int](Arg 'count' 15)
            $files = Get-ProjectFiles $dir | Sort-Object Length -Descending | Select-Object -First $count
            "Самые большие файлы ($(RelPath $dir)):"
            foreach ($f in $files) { '{0,10}  {1}' -f (Size $f.Length), (RelPath $f.FullName) }
        }
        default { throw "Неизвестный инструмент: $($env:BFCODE_TOOL)" }
    }
} catch {
    "Ошибка: $($_.Exception.Message)"
    exit 1
}

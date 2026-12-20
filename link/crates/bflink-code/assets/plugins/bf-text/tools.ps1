# BFCode plugin bf-text: статистика текста, кодировки и переводы строк, дубликаты файлов.
$TextExt = @('.rs', '.py', '.js', '.jsx', '.ts', '.tsx', '.c', '.h', '.cpp', '.hpp', '.cs', '.java', '.go', '.lua', '.sh', '.ps1', '.bat',
    '.sql', '.html', '.css', '.sqf', '.ext', '.toml', '.yaml', '.yml', '.json', '.xml', '.md', '.txt', '.ini', '.cfg', '.csv')
try {
    switch ($env:BFCODE_TOOL) {
        'text_stats' {
            $path = [string](Arg 'path' '')
            if (-not $path) { throw 'Нужен path к текстовому файлу' }
            $full = InRoot $path
            $text = [IO.File]::ReadAllText($full)
            $lines = $text -split "`r?`n"
            $words = [regex]::Matches($text, '[\p{L}\p{N}_''-]+')
            "$(RelPath $full): строк $($lines.Count), слов $($words.Count), символов $($text.Length)"
            if ($lines.Count) { "Средняя длина строки: $([math]::Round(($lines | Measure-Object Length -Average).Average, 1)), самая длинная: $(($lines | Measure-Object Length -Maximum).Maximum)" }
            $freq = @{}
            foreach ($w in $words) {
                $k = $w.Value.ToLower()
                if ($k.Length -lt 4) { continue }
                if ($freq.ContainsKey($k)) { $freq[$k]++ } else { $freq[$k] = 1 }
            }
            'Частые слова (от 4 букв):'
            ($freq.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 20 | ForEach-Object { "$($_.Key) $($_.Value)" }) -join ', '
        }
        'encoding_check' {
            $dir = InRoot (Arg 'path' '.')
            $strict = New-Object System.Text.UTF8Encoding($false, $true)
            $issues = New-Object System.Collections.Generic.List[string]
            $n = 0
            foreach ($f in (Get-ProjectFiles $dir)) {
                if ($TextExt -notcontains $f.Extension.ToLower() -or $f.Length -gt 2MB -or $f.Length -eq 0) { continue }
                $n++
                $b = [IO.File]::ReadAllBytes($f.FullName)
                $notes = @()
                if ($b.Length -ge 3 -and $b[0] -eq 0xEF -and $b[1] -eq 0xBB -and $b[2] -eq 0xBF) { $notes += 'UTF-8 с BOM' }
                elseif ($b.Length -ge 2 -and (($b[0] -eq 0xFF -and $b[1] -eq 0xFE) -or ($b[0] -eq 0xFE -and $b[1] -eq 0xFF))) { $notes += 'UTF-16' }
                else { try { [void]$strict.GetString($b) } catch { $notes += 'не UTF-8 (вероятно, Windows-1251)' } }
                # Latin-1: каждый байт — один символ, переводы строк считаются регулярками .NET
                $s = [Text.Encoding]::GetEncoding(28591).GetString($b)
                $crlf = [regex]::Matches($s, "`r`n").Count
                $lf = [regex]::Matches($s, "(?<!`r)`n").Count
                if ($crlf -and $lf) { $notes += "смешанные переводы строк (CRLF $crlf, LF $lf)" }
                if ($notes) { $issues.Add(('{0}: {1}' -f (RelPath $f.FullName), ($notes -join '; '))) }
            }
            "Проверено текстовых файлов: $n, с замечаниями: $($issues.Count)"
            $issues | Select-Object -First 150
        }
        'find_dupes' {
            $dir = InRoot (Arg 'path' '.')
            $min = [int](Arg 'min_bytes' 1)
            $groups = Get-ProjectFiles $dir | Where-Object { $_.Length -ge $min } | Group-Object Length | Where-Object { $_.Count -gt 1 }
            $found = 0
            foreach ($g in $groups) {
                $byHash = $g.Group | ForEach-Object { [pscustomobject]@{ F = $_; H = (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash } } | Group-Object H | Where-Object { $_.Count -gt 1 }
                foreach ($h in $byHash) {
                    $found++
                    "Одинаковые ($(Size $h.Group[0].F.Length)):"
                    foreach ($x in $h.Group) { "  $(RelPath $x.F.FullName)" }
                    if ($found -ge 50) { break }
                }
                if ($found -ge 50) { '… показаны первые 50 групп'; break }
            }
            if ($found -eq 0) { 'Одинаковых файлов не найдено.' }
        }
        default { throw "Неизвестный инструмент: $($env:BFCODE_TOOL)" }
    }
} catch {
    "Ошибка: $($_.Exception.Message)"
    exit 1
}

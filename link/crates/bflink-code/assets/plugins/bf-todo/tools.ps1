# BFCode plugin bf-todo: TODO / FIXME / HACK / XXX / BUG в проекте.
$Text = @('.rs', '.py', '.js', '.jsx', '.ts', '.tsx', '.mjs', '.c', '.h', '.cc', '.cpp', '.hpp', '.cs', '.java', '.kt', '.go', '.swift',
    '.rb', '.php', '.lua', '.sh', '.ps1', '.psm1', '.bat', '.sql', '.html', '.css', '.scss', '.vue', '.svelte', '.sqf', '.sqs', '.ext',
    '.toml', '.yaml', '.yml', '.md', '.txt', '.ini', '.cfg', '.dart', '.zig', '.r')
try {
    switch ($env:BFCODE_TOOL) {
        'todos' {
            $dir = InRoot (Arg 'path' '.')
            $tags = [string](Arg 'tags' 'TODO|FIXME|HACK|XXX|BUG')
            $max = [int](Arg 'max' 100)
            # метка считается только в комментарии: //, #, --, /*, *, ;, <!--, REM, ' (иначе ловит строки кода)
            $re = New-Object System.Text.RegularExpressions.Regex ("(?://+|#|--|/\*+|^\s*\*|;|<!--|\bREM\b|^\s*')\s*@?\b(" + $tags + ")\b[:\s(]*(.*)")
            $found = New-Object System.Collections.Generic.List[string]
            $count = @{}
            foreach ($f in (Get-ProjectFiles $dir)) {
                if ($Text -notcontains $f.Extension.ToLower() -or $f.Length -gt 1MB) { continue }
                $n = 0
                try {
                    foreach ($line in [IO.File]::ReadLines($f.FullName)) {
                        $n++
                        $m = $re.Match($line)
                        if (-not $m.Success) { continue }
                        $tag = $m.Groups[1].Value.ToUpper()
                        if (-not $count.ContainsKey($tag)) { $count[$tag] = 0 }
                        $count[$tag]++
                        if ($found.Count -lt $max) {
                            $msg = $m.Groups[2].Value.Trim()
                            if ($msg.Length -gt 160) { $msg = $msg.Substring(0, 160) + '…' }
                            $found.Add(('{0}:{1}: {2} {3}' -f (RelPath $f.FullName), $n, $tag, $msg))
                        }
                    }
                } catch { continue }
            }
            if ($found.Count -eq 0) { "Меток $tags не найдено."; break }
            $summary = ($count.GetEnumerator() | Sort-Object Value -Descending | ForEach-Object { "$($_.Key): $($_.Value)" }) -join ', '
            "Найдено: $summary"
            $found
            $total = ($count.Values | Measure-Object -Sum).Sum
            if ($total -gt $found.Count) { "… показано $($found.Count) из $total (параметр max)" }
        }
        default { throw "Неизвестный инструмент: $($env:BFCODE_TOOL)" }
    }
} catch {
    "Ошибка: $($_.Exception.Message)"
    exit 1
}

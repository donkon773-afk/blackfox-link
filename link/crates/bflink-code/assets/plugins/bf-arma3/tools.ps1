# BFCode plugin bf-arma3: журналы RPT Arma 3 (только чтение).
function Get-RptDir {
    $d = [string](Arg 'dir' '')
    if ($d) { return $d }
    return (Join-Path $env:LOCALAPPDATA 'Arma 3')
}
function Get-Rpts {
    $d = Get-RptDir
    if (-not (Test-Path -LiteralPath $d)) { throw "Нет папки журналов: $d (передайте dir, если сервер пишет RPT в другое место)" }
    return Get-ChildItem -LiteralPath $d -Filter *.rpt -File | Sort-Object LastWriteTime -Descending
}
$ErrRe = 'Error|error in expression|Undefined variable|Warning Message|Bad conversion|Cannot|No entry|missing|Script .* not found|Suspending not allowed|Generic error'
try {
    switch ($env:BFCODE_TOOL) {
        'rpt_list' {
            $files = Get-Rpts
            "Журналы RPT в $(Get-RptDir): $(@($files).Count)"
            foreach ($f in ($files | Select-Object -First 20)) {
                '  {0:yyyy-MM-dd HH:mm}  {1,10}  {2}' -f $f.LastWriteTime, (Size $f.Length), $f.Name
            }
        }
        'rpt_tail' {
            $lines = [int](Arg 'lines' 80)
            $f = Get-Rpts | Select-Object -First 1
            if (-not $f) { 'Журналов RPT нет.'; break }
            "$($f.Name) (изменён $('{0:yyyy-MM-dd HH:mm}' -f $f.LastWriteTime)), последние $lines строк:"
            Get-Content -LiteralPath $f.FullName -Tail $lines -Encoding UTF8
        }
        'rpt_errors' {
            $count = [int](Arg 'count' 40)
            $f = Get-Rpts | Select-Object -First 1
            if (-not $f) { 'Журналов RPT нет.'; break }
            $hits = Select-String -LiteralPath $f.FullName -Pattern $ErrRe -Context 1, 2 -Encoding UTF8
            "$($f.Name): строк с ошибками и предупреждениями — $(@($hits).Count); последние ${count}:"
            $seen = @{}
            foreach ($h in ($hits | Select-Object -Last $count)) {
                $key = ($h.Line -replace '^\s*\d+:\d+:\d+\s*', '')
                if ($seen.ContainsKey($key)) { $seen[$key]++; continue }
                $seen[$key] = 1
                '--- строка {0}' -f $h.LineNumber
                foreach ($c in $h.Context.PreContext) { "  $c" }
                "> $($h.Line)"
                foreach ($c in $h.Context.PostContext) { "  $c" }
            }
            $rep = $seen.GetEnumerator() | Where-Object { $_.Value -gt 1 } | Sort-Object Value -Descending | Select-Object -First 10
            if ($rep) {
                ''
                'Повторяются чаще всего:'
                foreach ($r in $rep) { '  x{0}  {1}' -f $r.Value, $r.Key }
            }
        }
        default { throw "Неизвестный инструмент: $($env:BFCODE_TOOL)" }
    }
} catch {
    "Ошибка: $($_.Exception.Message)"
    exit 1
}

# BFCode plugin bf-logs: хвост журнала и ошибки группами (только чтение, только папка проекта).

function Open-Log {
    $p = InRoot ([string](Arg 'path' ''))
    if (-not (Test-Path -LiteralPath $p -PathType Leaf)) { throw "Нет файла: $(Arg 'path' '')" }
    if ([IO.Path]::GetFileName($p) -match '^\.env|\.(pem|key|pfx|p12)$|^id_(rsa|ed25519)') { throw 'Это файл с секретами, а не журнал' }
    # программа ещё пишет в журнал; кодировка — по метке в начале файла, иначе UTF-8
    $script:Skipped = $false
    $fs = New-Object IO.FileStream $p, 'Open', 'Read', 'ReadWrite, Delete'
    if ($fs.Length -gt 64MB) { [void]$fs.Seek(-64MB, 'End'); $script:Skipped = $true }
    $r = New-Object IO.StreamReader $fs, ([Text.Encoding]::UTF8), $true
    if ($script:Skipped) { [void]$r.ReadLine() }
    return $r
}
function Cut([string]$S, [int]$Max) { $S = $S.Trim(); if ($S.Length -gt $Max) { return $S.Substring(0, $Max) + '…' }; return $S }

$Bad = [regex]::new('\b(error|errors|fatal|panic|panicked|critical|exception|failed|failure|unhandled|segfault)\b|(?-i:\w(Error|Exception)\b)|ошибк|сбой|не удалось|исключени', 'IgnoreCase')
# «0 errors», «errors: 0», «no error», «error=null» — это не ошибки
$Good = [regex]::new('\b(0|no|without|нет|без)\s+(errors?|failures?|failed|ошибок)\b|\b(errors?|failed|failures?|ошибок)"?\s*[:=]\s*(0\b|null|none|false|"")', 'IgnoreCase')
$Stamp = [regex]::new('^\W*(\d{4}[-/.]\d\d[-/.]\d\d[T ]?)?\d{0,2}:?\d\d:\d\d([.,]\d+)?(Z|[+-]\d\d:?\d\d)?\W*')

try {
    switch ($env:BFCODE_TOOL) {
        'log_tail' {
            $n = [Math]::Max(1, [Math]::Min(1000, [int](Arg 'lines' 80)))
            $grep = [string](Arg 'grep' '')
            $q = New-Object System.Collections.Generic.Queue[string]
            $r = Open-Log
            try {
                while ($null -ne ($l = $r.ReadLine())) {
                    if ($grep -and $l.IndexOf($grep, [StringComparison]::OrdinalIgnoreCase) -lt 0) { continue }
                    $q.Enqueue($l)
                    if ($q.Count -gt $n) { [void]$q.Dequeue() }
                }
            } finally { $r.Dispose() }
            if (-not $q.Count) { if ($grep) { "Строк с «$grep» нет." } else { 'Журнал пуст.' }; break }
            $q | ForEach-Object { Cut $_ 400 }
        }
        'log_errors' {
            $count = [Math]::Max(1, [Math]::Min(100, [int](Arg 'count' 20)))
            $groups = @{}
            $i = 0; $hits = 0
            $r = Open-Log
            try {
                while ($null -ne ($l = $r.ReadLine())) {
                    $i++
                    if ($l.Length -gt 4000) { $l = $l.Substring(0, 4000) }
                    if (-not $Bad.IsMatch($l) -or $Good.IsMatch($l) -or $l -match '^Traceback \(most recent') { continue }
                    $hits++
                    # у повторов отличаются время, числа, адреса и имена в кавычках
                    $key = $Stamp.Replace($l, '')
                    $key = $key -replace '[0-9a-fA-F]{8}-[0-9a-fA-F-]{27}|0x[0-9a-fA-F]+|\d+', 'N' -replace '"[^"]{1,200}"|''[^'']{1,200}''', '*'
                    if ($key.Length -gt 200) { $key = $key.Substring(0, 200) }
                    $g = $groups[$key]
                    if ($g) { $g.n++; $g.last = $i } else { $groups[$key] = @{ n = 1; first = $i; last = $i; text = $l } }
                }
            } finally { $r.Dispose() }
            if ($Skipped) { '(журнал больше 64 МБ: прочитан только конец, номера строк считаются от начала прочитанного)' }
            "Строк: $i, похожих на ошибки: $hits, разных: $($groups.Count)"
            if (-not $groups.Count) { break }
            $first = $groups.Values | Sort-Object @{ e = { $_.first } } | Select-Object -First 1
            "Первая ошибка — строка $($first.first): $(Cut $first.text 300)"
            ''
            foreach ($g in ($groups.Values | Sort-Object @{ e = { $_.n }; Descending = $true }, @{ e = { $_.first } } | Select-Object -First $count)) {
                $where = if ($g.n -gt 1) { "строки $($g.first)–$($g.last)" } else { "строка $($g.first)" }
                "x$($g.n)  ${where}: $(Cut $g.text 260)"
            }
            if ($groups.Count -gt $count) { "… ещё $($groups.Count - $count)" }
        }
        default { throw "Неизвестный инструмент: $($env:BFCODE_TOOL)" }
    }
} catch {
    "Ошибка: $($_.Exception.Message)"
    exit 1
}

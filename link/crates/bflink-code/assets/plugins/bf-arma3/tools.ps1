# BFCode plugin bf-arma3: журналы RPT и проверка SQF без игры и без MCP (только чтение).

# ---------------------------------------------------------------- журналы

function Get-RptDir {
    $given = [string](Arg 'dir' '')
    $d = [Environment]::ExpandEnvironmentVariables($given)
    # о сетевой папке BFCode спрашивает, но узел, собранный из переменных, он в вопросе не покажет
    if ($d -ne $given -and $d -match '(^|::)\s*[\\/]{2}') { throw "Сетевую папку укажите полностью, без переменных: $given" }
    if (-not $d) { return (Join-Path $env:LOCALAPPDATA 'Arma 3') }
    if ([IO.Path]::IsPathRooted($d)) { return $d }
    return (Join-Path $Root $d)
}
function Get-Rpts {
    $d = Get-RptDir
    if (-not (Test-Path -LiteralPath $d -PathType Container)) { throw "Нет папки журналов: $d (передайте dir, если сервер пишет RPT в другое место)" }
    return @(Get-ChildItem -LiteralPath $d -File | Where-Object { $_.Extension -eq '.rpt' } | Sort-Object LastWriteTime -Descending)
}
# Свежий журнал или названный в file; file — только имя из этой папки, а не путь
function Get-Rpt {
    $files = Get-Rpts
    $name = [string](Arg 'file' '')
    if ($name) {
        $hit = $files | Where-Object { $_.Name -eq $name } | Select-Object -First 1
        if (-not $hit) { throw "Нет журнала $name в папке $(Get-RptDir): имена покажет rpt_list" }
        return $hit
    }
    if (-not $files) { throw "В папке $(Get-RptDir) нет журналов RPT" }
    return $files[0]
}
# Журнал бывает по 30 МБ, поэтому ищем одним выражением от начала строки по всему тексту.
# Текстуры, строки и пустые записи чужих конфигов идут десятками тысяч: они отсекаются сразу.
$ErrLine = [regex]('(?m)^(?:\s*\d+:\d\d:\d\d(?:\.\d+)? ?)?(?<t>\s*(?:Error |Ошибка в выражении|File .+, line \d|Warning Message: (?!No entry ''[./]|Size: |''/''|\[\]: |Cannot load|Picture|Unsupported|String )' +
    '|Script .+ not found|Addon |No entry ''(?![./])|Updating base class|Conflicting addon|Exit code|Suspending not allowed|Приостановка|Cannot open|Bad conversion).*)')

function Read-Log([string]$Path) {
    # игра держит журнал открытым на запись
    $fs = New-Object IO.FileStream $Path, 'Open', 'Read', 'ReadWrite'
    try { return (New-Object IO.StreamReader $fs, ([Text.Encoding]::UTF8)).ReadToEnd() } finally { $fs.Dispose() }
}
function Cut([string]$S, [int]$Max) { $S = $S.Trim(); if ($S.Length -gt $Max) { return $S.Substring(0, $Max) + '…' }; return $S }

function Show-RptErrors($File, [int]$Count) {
    $text = Read-Log $File.FullName
    $blocks = New-Object System.Collections.Specialized.OrderedDictionary
    $single = New-Object System.Collections.Specialized.OrderedDictionary
    $total = 0; $cur = $null
    foreach ($m in $ErrLine.Matches($text)) {
        $t = $m.Groups['t'].Value.TrimEnd()
        if ($t -match '(?:Error in expression|Ошибка в выражении) <(.*)') {
            $cur = @{ at = $m.Index; code = $Matches[1]; msg = ''; n = 1 }
            continue
        }
        # блок ошибки: выражение, место, текст, файл — подряд, в пределах пары килобайт
        if ($cur -and $m.Index - $cur.at -lt 4000) {
            if ($t -match 'Error position: <(.*)') { if ($Matches[1]) { $cur.code = $Matches[1] }; continue }
            if ($t -match '^\s*Error (.+)') { $cur.msg = $Matches[1]; continue }
            if ($t -match '^\s*File .+, line \d+') {
                $total++
                $key = "$($cur.msg)|$t"
                if ($blocks.Contains($key)) { $blocks[$key].n++ } else { $cur.file = $t.Trim(); $blocks[$key] = $cur }
                $cur = $null
                continue
            }
        }
        if ($t -match '^\s*File .+, line \d+\s*$') { continue }
        $total++
        $key = $t -replace '\d+', 'N'   # числа у повторов разные
        if ($single.Contains($key)) { $single[$key].n++ } else { $single[$key] = @{ at = $m.Index; text = $t; n = 1 } }
    }
    "$($File.Name): ошибок скриптов — $($blocks.Count) разных, прочих сообщений — $($single.Count) разных, всего записей $total"
    '(текстуры, строки и пустые записи чужих конфигов не считаются)'
    $shown = @($blocks.Values | Select-Object -First $Count)
    $other = @($single.Values | Sort-Object @{ e = { $_.n }; Descending = $true }, @{ e = { $_.at } } | Select-Object -First ([Math]::Min(15, $Count)))
    # номера строк нужны только показанным записям
    $line = 1; $pos = 0
    foreach ($r in (@($shown + $other) | Sort-Object @{ e = { $_.at } })) {
        $line += $text.Substring($pos, $r.at - $pos).Split("`n").Length - 1
        $pos = $r.at; $r.line = $line
    }
    if ($shown.Count) { ''; 'Ошибки скриптов по порядку появления (начинайте с первой):' }
    $i = 0
    foreach ($b in $shown) {
        $i++
        '{0}. {1}  (строка журнала {2}, повторов {3})' -f $i, (Cut $b.msg 200), $b.line, $b.n
        if ($b.code) { '   код:  ' + (Cut $b.code 160) }
        "   $($b.file)"
    }
    if ($blocks.Count -gt $Count) { "… ещё $($blocks.Count - $Count)" }
    if ($other.Count) { ''; 'Прочее, чаще всего:' }
    foreach ($s in $other) { '  x{0}  строка {1}: {2}' -f $s.n, $s.line, (Cut $s.text 220) }
}

# ---------------------------------------------------------------- проверка SQF

$TokenSqf = [regex]'(?m)/\*[\s\S]*?\*/|//[^\r\n]*|^[ \t]*#(?:\\\r?\n|[^\r\n])*|"(?:[^"]|"")*"|''(?:[^'']|'''')*''|0[xX][0-9a-fA-F]+|(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?|[A-Za-z_][A-Za-z0-9_]*|[=!<>]=+|>>|&&|\|\||\+\+|--|[+\-*/]=|\S'
$TokenCfg = [regex]'(?m)/\*[\s\S]*?\*/|//[^\r\n]*|^[ \t]*#(?:\\\r?\n|[^\r\n])*|"(?:[^"]|"")*"|[A-Za-z_0-9][A-Za-z0-9_.]*|\S'
$Magic = @('_this', '_x', '_y', '_foreachindex', '_exception', '_self', '_thiseventhandler', '_thisevent', '_thisscript', '_thisargs', '_fnc_scriptname', '_fnc_scriptnameparent')
$Magic += 0..9 | ForEach-Object { "_input$_" }  # их даёт BIS_fnc_sortBy
# слова, которыми выражение только начинается: слева от них значения не бывает
$Openers = @('private', 'if', 'for', 'while', 'waituntil', 'switch', 'sleep', 'uisleep', 'hint', 'hintsilent', 'systemchat', 'diag_log', 'playsound', 'playmusic', 'publicvariable', 'publicvariableserver', 'deletevehicle', 'deletemarker', 'deletegroup', 'titletext', 'continue', 'break')
# код в этих командах выполняется отдельно и не видит локальных переменных снаружи
$Isolated = @('addeventhandler', 'addmissioneventhandler', 'addmpeventhandler', 'ctrladdeventhandler', 'displayaddeventhandler', 'addaction', 'spawn')
$Close = @{ '{' = '}'; '[' = ']'; '(' = ')' }
# Команды игры: 2 — бывает только с двумя аргументами, 1 — остальные
$Commands = @{}
$listed = Join-Path $PSScriptRoot 'commands.txt'
if (Test-Path -LiteralPath $listed) {
    $kind = 0
    foreach ($row in [IO.File]::ReadAllLines($listed)) {
        if ($row -eq '[both]') { $kind = 2 } elseif ($row -eq '[rest]') { $kind = 1 }
        elseif ($kind -and $row[0] -ne '#') { foreach ($name in $row.Split(' ')) { if ($name) { $Commands[$name] = $kind } } }
    }
}

# Слова файла без комментариев и строк препроцессора: текст, строка, пара скобки
function Get-Tokens([string]$Text, [regex]$Rx) {
    $out = New-Object System.Collections.Generic.List[object]
    $line = 1; $pos = 0
    foreach ($m in $Rx.Matches($Text)) {
        $v = $m.Value
        for ($nl = $Text.IndexOf("`n", $pos); $nl -ge 0 -and $nl -lt $m.Index; $nl = $Text.IndexOf("`n", $pos)) { $line++; $pos = $nl + 1 }
        if ($v.StartsWith('/*') -or $v.StartsWith('//') -or ($v.TrimStart().StartsWith('#') -and $v.Trim() -ne '#')) { continue }
        $kind = if ($v[0] -eq '"' -or ($v[0] -eq "'" -and $v.Length -gt 1)) { 's' } elseif ($v[0] -eq '_') { 'l' } elseif ([char]::IsLetter($v[0])) { 'w' } elseif ($v[0] -match '[0-9.]' -and $v -ne '.') { 'n' } else { 'o' }
        $out.Add([pscustomobject]@{ v = $v; low = $v.ToLowerInvariant(); k = $kind; line = $line; pair = -1 })
    }
    return , $out.ToArray()
}

# Скобки и кавычки. $false — структура сломана, остальные проверки дали бы ложные ошибки
function Test-Structure($T, [scriptblock]$Say) {
    $stack = New-Object System.Collections.Stack
    $lone = @($T | Where-Object { $_.v -eq '"' -or $_.v -eq "'" })
    if ($lone.Count) {
        $wide = $T | Where-Object { $_.k -eq 's' -and $_.v.Contains("`n") } | Select-Object -First 1
        $at = if ($wide) { $wide.line } else { $lone[0].line }
        & $Say $at 'кавычка' 'кавычка не закрыта (внутри строки её удваивают: "")'
        return $false
    }
    for ($i = 0; $i -lt $T.Length; $i++) {
        $v = $T[$i].v
        if ($T[$i].k -ne 'o') { continue }
        if ($Close.ContainsKey($v)) { $stack.Push($i); continue }
        if ($v -ne '}' -and $v -ne ']' -and $v -ne ')') { continue }
        if ($stack.Count -eq 0) { & $Say $T[$i].line 'скобка' "лишняя «$v»"; return $false }
        $o = $stack.Pop()
        if ($Close[$T[$o].v] -ne $v) {
            & $Say $T[$i].line 'скобка' "«$v» закрывает «$($T[$o].v)» со строки $($T[$o].line)"
            return $false
        }
        $T[$o].pair = $i; $T[$i].pair = $o
    }
    if ($stack.Count) {
        $o = $stack.Pop()
        & $Say $T[$o].line 'скобка' "«$($T[$o].v)» не закрыта"
        return $false
    }
    return $true
}

# Локальные переменные, заданные в отрезке: присваивание, private, params, for "_i" (имя в строке)
function Get-Declared($T, [int]$From, [int]$To) {
    $set = @{}
    for ($i = $From; $i -le $To; $i++) {
        if ($T[$i].k -eq 'l' -and $i -lt $To -and $T[$i + 1].v -eq '=') { $set[$T[$i].low] = 1 }
        elseif ($T[$i].k -eq 's' -and $T[$i].v -match '^["''](_\w+)["'']$') { $set[$Matches[1].ToLowerInvariant()] = 1 }
    }
    return $set
}

function Test-Sqf($T, [scriptblock]$Say) {
    $n = $T.Length
    $noThen = -1  # скобка условия, после которой нет then: о «;» здесь говорить не нужно
    for ($i = 0; $i -lt $n; $i++) {
        $c = $T[$i]
        $next = if ($i + 1 -lt $n) { $T[$i + 1] } else { $null }
        if (-not $next) { break }

        # if (…) continue; и if (…) {…}: условие без then
        if ($c.low -eq 'if' -and $next.v -eq '(' -and $next.pair -gt 0) {
            $after = if ($next.pair + 1 -lt $n) { $T[$next.pair + 1] } else { $null }
            if (-not $after -or 's', 'n', 'l' -contains $after.k -or ';', '{', '[', '(', '}' -contains $after.v -or $Openers -contains $after.low) {
                $noThen = $next.pair
                & $Say $c.line 'then' 'после условия if (…) нужно then {…}; или exitWith {…};'
            }
        }

        if ($c.k -eq 'w' -and $Commands.Count -and $next.v -ne '=') {
            # команда с двумя аргументами, а слева ничего нет: createUnit […] без группы, «; else»
            if ($Commands[$c.low] -eq 2 -and ($i -eq 0 -or ';', '{', '(', '[', ',', '=' -contains $T[$i - 1].v)) {
                $why = if ($c.low -eq 'else' -or $c.low -eq 'then' -or $c.low -eq 'do') { "перед $($c.v) лишняя «;» или нет блока" } else { "у $($c.v) нет значения слева: <значение> $($c.v) <аргумент>" }
                & $Say $c.line 'команда' $why
            }
            # слово, которого нет среди команд, а за ним сразу значение. Макрос выглядит так же, diag_* бывают только в отладочной сборке
            elseif (-not $Commands.ContainsKey($c.low) -and $next.line -eq $c.line -and ('s', 'n', 'l' -contains $next.k -or '[', '{' -contains $next.v) -and
                $c.v -cnotmatch '^[A-Z][A-Z0-9_]*$' -and $c.low -notlike 'diag_*' -and $macros -notcontains $c.v) {
                & $Say $c.line 'команда' "команды $($c.v) в игре нет: опечатка, функция без call или забытая «;»"
            }
        }

        # два значения подряд без команды между ними: почти всегда забыта «;»
        $value = $c.k -eq 's' -or $c.k -eq 'n' -or ($c.k -eq 'l') -or $c.v -eq '}' -or $c.v -eq ']' -or $c.v -eq ')'
        if ($c.v -eq ')' -and $c.pair -gt 0 -and $T[$c.pair - 1].k -eq 'w' -and $T[$c.pair - 1].v -cmatch '^[A-Z][A-Z0-9_]+$') { $value = $false }  # макрос
        if ($c.k -eq 'l' -and $i -gt 0 -and $T[$i - 1].low -eq 'private') { $value = $next.v -ne '=' }
        if ($value -and $i -ne $noThen) {
            $begins = 's', 'n', 'l' -contains $next.k -or '[', '{', '(' -contains $next.v -or $Openers -contains $next.low -or
                ($next.k -eq 'w' -and $i + 2 -lt $n -and $T[$i + 2].v -eq '=') -or
                ($next.low -eq 'params' -and $next.line -gt $c.line)  # «_x params […]» в одной строке — верная запись
            if ($begins) {
                if ($c.k -eq 'l' -and $next.v -eq '[' -and $c.line -eq $next.line) {
                    & $Say $c.line 'индекс' "$($c.v)[…] — так элемент не берут: $($c.v) select 0 или $($c.v) # 0"
                } else {
                    & $Say $c.line 'точка с запятой' "нет «;» между «$(Short $c.v)» и «$(Short $next.v)» (строка $($next.line))"
                }
            }
        }

        # = вместо == в условии
        if (($c.low -eq 'if' -and $next.v -eq '(') -or (($c.low -eq 'while' -or $c.low -eq 'waituntil') -and $next.v -eq '{')) {
            $end = $next.pair; $assign = 0; $statements = $false
            for ($j = $i + 2; $j -lt $end; $j++) {
                if ($T[$j].pair -gt $j) { $j = $T[$j].pair; continue }
                if ($T[$j].v -eq '=') { $assign = $T[$j].line }
                if ($T[$j].v -eq ';') { $statements = $true }
            }
            if ($assign -and -not $statements) { & $Say $assign 'сравнение' "в условии $($c.low) стоит «=»: для сравнения нужно «==»" }
        }
        # == вместо = : отдельная строка, результат которой никому не нужен
        if (($i -eq 0 -or $T[$i - 1].v -eq ';') -and ($c.k -eq 'l' -or $c.k -eq 'w') -and $next.v -eq '==') {
            for ($j = $i + 2; $j -lt $n; $j++) {
                if ($T[$j].pair -gt $j) { $j = $T[$j].pair; continue }
                if ($T[$j].v -eq ';') { & $Say $c.line 'присваивание' "«$($c.v) == …;» ничего не делает: для присваивания нужно «=»"; break }
                if ($T[$j].v -eq '}') { break }
            }
        }
        if ($c.v -eq ',' -and ($next.v -eq ']' -or $next.v -eq ',')) { & $Say $c.line 'запятая' 'лишняя запятая в массиве' }

        # привычки из других языков
        if ($c.low -eq 'else' -and $next.low -eq 'if') { & $Say $c.line 'else if' 'в SQF нет else if: else { if (…) then {…}; }' }
        if ($c.low -eq 'for' -and $next.v -eq '(') { & $Say $c.line 'for' 'цикл пишут так: for "_i" from 0 to 9 do {…};' }
        if ($c.low -eq 'return') { & $Say $c.line 'return' 'в SQF нет return: значение — последнее выражение блока' }
        if ($c.v -eq '++' -or ($c.v -eq '--' -and $next.v -eq ';') -or ($c.k -eq 'o' -and $c.v -match '^([+\-*/]=|={3,}|!={2,})$')) { & $Say $c.line 'оператор' "в SQF нет оператора $($c.v)" }

        # код с отдельной областью видимости
        if ($Isolated -contains $c.low) {
            $spots = @()
            if ($next.v -eq '{') { $spots += $i + 1 }
            elseif ($next.v -eq '[' -and $c.low -ne 'spawn') {
                for ($j = $i + 2; $j -lt $next.pair; $j++) {
                    if ($T[$j].v -eq '{') { $spots += $j }
                    if ($T[$j].pair -gt $j) { $j = $T[$j].pair }
                }
            }
            foreach ($s in $spots) {
                $inside = Get-Declared $T $s $T[$s].pair
                for ($j = $s; $j -lt $T[$s].pair; $j++) {
                    if ($T[$j].k -ne 'l' -or $inside.ContainsKey($T[$j].low) -or $Magic -contains $T[$j].low) { continue }
                    $inside[$T[$j].low] = 1
                    $hidden[$T[$j].low] = 1
                    & $Say $T[$j].line 'область' "$($T[$j].v) внутри $($c.v) не видна: передайте её аргументом (params) или через setVariable"
                }
            }
        }
    }
    $all = Get-Declared $T 0 ($n - 1)
    foreach ($t in $T) {
        if ($t.k -eq 'l' -and -not $all.ContainsKey($t.low) -and -not $hidden.ContainsKey($t.low) -and $Magic -notcontains $t.low) {
            $all[$t.low] = 1
            & $Say $t.line 'переменная' "$($t.v) в файле нигде не задана: опечатка, забытый params или переменная из вызывающего кода"
        }
    }
}

function Test-Config($T, [scriptblock]$Say) {
    for ($i = 0; $i + 1 -lt $T.Length; $i++) {
        $c = $T[$i]; $next = $T[$i + 1]
        if ($c.v -eq '}' -and @(';', ',', '}') -notcontains $next.v) {
            & $Say $c.line 'точка с запятой' 'после «}» нужна «;»'
        }
        if ($c.v -eq '=') {
            for ($j = $i + 1; $j -lt $T.Length -and $T[$j].v -ne ';'; $j++) {
                if ($T[$j].pair -gt $j) { $j = $T[$j].pair; continue }
                if ($T[$j].v -eq '}') { & $Say $c.line 'точка с запятой' 'значение перед «}» без «;»'; break }
                $n2 = if ($j + 1 -lt $T.Length) { $T[$j + 1].v } else { '' }
                if ($j -gt $i + 1 -and $T[$j].line -gt $T[$j - 1].line -and ($T[$j].low -eq 'class' -or ($T[$j].k -eq 'w' -and ($n2 -eq '=' -or $n2 -eq '[')))) {
                    & $Say $T[$j - 1].line 'точка с запятой' "нет «;» перед «$($T[$j].v)»"
                    break
                }
            }
        }
    }
}

# Прямые подклассы отрезка: имя, строка, скобки тела
function Get-Classes($T, [int]$From, [int]$To) {
    for ($i = $From; $i -lt $To; $i++) {
        if ($T[$i].low -eq 'class' -and $i + 2 -lt $To) {
            $name = $T[$i + 1]
            for ($j = $i + 2; $j -lt $To -and $T[$j].v -ne '{' -and $T[$j].v -ne ';'; $j++) {}
            if ($j -lt $To -and $T[$j].v -eq '{') { [pscustomobject]@{ name = $name.v; line = $name.line; open = $j; close = $T[$j].pair }; $i = $T[$j].pair } else { $i = $j }
        }
        elseif ($T[$i].pair -gt $i) { $i = $T[$i].pair }
    }
}

# Значение строкового свойства самого класса, без вложенных
function Get-Prop($T, $Class, [string]$Name) {
    for ($i = $Class.open + 1; $i + 2 -lt $Class.close; $i++) {
        if ($T[$i].pair -gt $i) { $i = $T[$i].pair; continue }
        if ($T[$i].low -eq $Name -and $T[$i + 1].v -eq '=' -and $T[$i + 2].k -eq 's') { return $T[$i + 2].v.Trim('"', "'") }
    }
}

# Функции миссии из CfgFunctions файла description.ext: имя, ожидаемый файл, строка
function Get-MissionFunctions($T) {
    foreach ($root in @(Get-Classes $T 0 $T.Length | Where-Object { $_.name -eq 'CfgFunctions' })) {
        foreach ($tag in @(Get-Classes $T ($root.open + 1) $root.close)) {
            foreach ($cat in @(Get-Classes $T ($tag.open + 1) $tag.close)) {
                $dir = Get-Prop $T $cat 'file'
                if (-not $dir) { $dir = "functions\$($cat.name)" }
                foreach ($fn in @(Get-Classes $T ($cat.open + 1) $cat.close)) {
                    $file = Get-Prop $T $fn 'file'
                    if (-not $file) { $file = "$($dir.TrimEnd('\', '/'))\fn_$($fn.name).sqf" }
                    # путь в аддон, а не в папку миссии; ext меняет расширение
                    if ($file -match '^([\\/]|a3[\\/])' -or (Get-Prop $T $fn 'ext')) { continue }
                    [pscustomobject]@{ name = "$($tag.name)_fnc_$($fn.name)"; file = $file.Replace('/', '\'); line = $fn.line; short = $fn.name }
                }
            }
        }
    }
}

# description.ext — все ли файлы функций на месте; файл .sqf — не он ли назван не так, как ждёт CfgFunctions
function Test-Functions($File, $T, [scriptblock]$Say) {
    if ($File.Name -eq 'description.ext') {
        foreach ($fn in @(Get-MissionFunctions $T)) {
            if (-not (Test-Path -LiteralPath (Join-Path $File.DirectoryName $fn.file))) { & $Say $fn.line 'функции' "нет файла $($fn.file) — без него $($fn.name) равна nil" }
        }
        return
    }
    if ($File.Extension -ne '.sqf' -or $File.Name -like 'fn_*') { return }
    for ($d = $File.Directory; $d -and $d.FullName.Length -ge $Root.TrimEnd('\').Length; $d = $d.Parent) {
        $ext = Join-Path $d.FullName 'description.ext'
        if (-not (Test-Path -LiteralPath $ext)) { continue }
        $cfg = Get-Tokens ([IO.File]::ReadAllText($ext)) $TokenCfg
        if (-not $cfg.Length -or -not (Test-Structure $cfg { })) { return }
        foreach ($fn in @(Get-MissionFunctions $cfg)) {
            if ($fn.short -eq $File.BaseName -and -not (Test-Path -LiteralPath (Join-Path $d.FullName $fn.file))) {
                & $Say 1 'функции' "$($fn.name) ищет файл $($fn.file): переименуйте этот файл (имя начинается с fn_)"
            }
        }
        return
    }
}

function Short([string]$S) { $S = $S -replace '\s+', ' '; if ($S.Length -gt 30) { return $S.Substring(0, 30) + '…' }; return $S }

function Invoke-SqfCheck {
    $target = InRoot ([string](Arg 'path' '.'))
    if (-not (Test-Path -LiteralPath $target)) { throw "Нет пути: $(Arg 'path' '.')" }
    $files = if (Test-Path -LiteralPath $target -PathType Leaf) { @(Get-Item -LiteralPath $target) }
    else { @(Get-ProjectFiles $target | Where-Object { @('.sqf', '.hpp', '.ext', '.cpp') -contains $_.Extension.ToLower() } | Sort-Object FullName) }
    if (-not $files.Count) { 'Файлов SQF и конфигов Arma здесь нет.'; return }
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $found = New-Object System.Collections.Generic.List[string]
    $done = 0
    foreach ($f in $files) {
        if ($clock.Elapsed.TotalSeconds -gt 45) { $found.Add("(проверено файлов $done из $($files.Count): кончилось время, укажите папку поменьше)"); break }
        $done++
        if ($f.Length -gt 2MB) { $found.Add("$(RelPath $f.FullName): больше 2 МБ, пропущен"); continue }
        $text = [IO.File]::ReadAllText($f.FullName)
        $rel = RelPath $f.FullName
        $seen = @{}
        $say = {
            param($Line, $Code, $Msg)
            # одна пропущенная «;» видна сразу нескольким проверкам
            $key = if ($Code -eq 'точка с запятой') { "$Line" } else { "$Line|$Msg" }
            if (-not $seen.ContainsKey($key)) { $seen[$key] = 1; $found.Add("${rel}:${Line}: [$Code] $Msg") }
        }
        $isSqf = $f.Extension -eq '.sqf'
        $hidden = @{}
        # имена макросов файла; с #include их не узнать, поэтому чужие слова тогда не проверяются
        $macros = @([regex]::Matches($text, '(?m)^[ \t]*#define[ \t]+(\w+)') | ForEach-Object { $_.Groups[1].Value })
        if ($text -match '(?m)^[ \t]*#include') { $macros += @([regex]::Matches($text, '[A-Za-z]\w*') | ForEach-Object { $_.Value }) }
        $tokens = Get-Tokens $text $(if ($isSqf) { $TokenSqf } else { $TokenCfg })
        if (-not $tokens.Length -or -not (Test-Structure $tokens $say)) { continue }
        if ($isSqf) { Test-Sqf $tokens $say } else { Test-Config $tokens $say }
        Test-Functions $f $tokens $say
    }
    "Проверено файлов: $done, замечаний: $($found.Count)"
    $found | Select-Object -First 80
    if ($found.Count -gt 80) { "… ещё $($found.Count - 80)" }
    'Это проверка текста: типы аргументов и классы сверяют lookup_command и find_classes, поведение — игра.'
}

try {
    switch ($env:BFCODE_TOOL) {
        'rpt_list' {
            $files = Get-Rpts
            "Журналы RPT в $(Get-RptDir): $($files.Count)"
            foreach ($f in ($files | Select-Object -First 20)) {
                '  {0:yyyy-MM-dd HH:mm}  {1,10}  {2}' -f $f.LastWriteTime, (Size $f.Length), $f.Name
            }
        }
        'rpt_tail' {
            $lines = [Math]::Max(1, [Math]::Min(500, [int](Arg 'lines' 80)))
            $f = Get-Rpt
            "$($f.Name) (изменён $('{0:yyyy-MM-dd HH:mm}' -f $f.LastWriteTime)), последние $lines строк:"
            Get-Content -LiteralPath $f.FullName -Tail $lines -Encoding UTF8
        }
        'rpt_errors' { Show-RptErrors (Get-Rpt) ([Math]::Max(1, [int](Arg 'count' 20))) }
        'sqf_check' { Invoke-SqfCheck }
        default { throw "Неизвестный инструмент: $($env:BFCODE_TOOL)" }
    }
} catch {
    "Ошибка: $($_.Exception.Message)"
    exit 1
}

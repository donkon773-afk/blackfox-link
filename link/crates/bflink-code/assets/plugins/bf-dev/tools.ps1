# BFCode plugin bf-dev: проверки для разработчика (JSON, хеши, PATH, программы, порты).
try {
    switch ($env:BFCODE_TOOL) {
        'json_validate' {
            $path = [string](Arg 'path' '')
            if (-not $path) { throw 'Нужен path' }
            $full = InRoot $path
            $raw = [IO.File]::ReadAllText($full)
            try {
                $v = $raw | ConvertFrom-Json -ErrorAction Stop
                $kind = if ($v -is [array]) { "массив из $(@($v).Count) элементов" } else { "объект, ключей: $(@($v.PSObject.Properties).Count)" }
                "JSON корректен: $kind ($(RelPath $full), $(Size $raw.Length))"
            } catch {
                "JSON с ошибкой ($(RelPath $full)): $($_.Exception.Message)"
                exit 1
            }
        }
        'file_hash' {
            $path = [string](Arg 'path' '')
            if (-not $path) { throw 'Нужен path' }
            $algo = ([string](Arg 'algo' 'SHA256')).ToUpper()
            if (@('SHA1', 'SHA256', 'SHA384', 'SHA512', 'MD5') -notcontains $algo) { throw "Алгоритм: SHA1, SHA256, SHA384, SHA512 или MD5" }
            $full = InRoot $path
            $h = Get-FileHash -LiteralPath $full -Algorithm $algo -ErrorAction Stop
            "$algo $($h.Hash.ToLower())  $(RelPath $full) ($(Size (Get-Item -LiteralPath $full).Length))"
        }
        'which' {
            $name = [string](Arg 'name' '')
            if (-not $name) { throw 'Нужен name — имя программы или команды' }
            $cmds = Get-Command $name -All -ErrorAction SilentlyContinue
            if (-not $cmds) { "Не найдено: $name"; break }
            foreach ($c in $cmds) {
                $ver = if ($c.Version -and "$($c.Version)" -ne '0.0.0.0') { " v$($c.Version)" } else { '' }
                "$($c.CommandType): $($c.Source)$ver"
            }
        }
        'path_check' {
            $seen = @{}
            $i = 0
            foreach ($p in ($env:PATH -split ';')) {
                if (-not $p.Trim()) { continue }
                $i++
                $key = $p.TrimEnd('\').ToLower()
                $state = if (-not (Test-Path -LiteralPath $p)) { 'НЕТ ПАПКИ' } elseif ($seen.ContainsKey($key)) { 'повтор' } else { 'ok' }
                $seen[$key] = $true
                '{0,3}. {1,-10} {2}' -f $i, $state, $p
            }
        }
        'port_check' {
            $port = [int](Arg 'port' 0)
            if ($port -le 0 -or $port -gt 65535) { throw 'Нужен port 1–65535' }
            $hostName = [string](Arg 'host' '127.0.0.1')
            $c = New-Object System.Net.Sockets.TcpClient
            $sw = [Diagnostics.Stopwatch]::StartNew()
            try {
                $ok = $c.ConnectAsync($hostName, $port).Wait(1500)
                if ($ok -and $c.Connected) { "${hostName}:$port открыт ($($sw.ElapsedMilliseconds) мс)" } else { "${hostName}:$port закрыт или не отвечает (1,5 с)" }
            } catch {
                "${hostName}:$port закрыт: $($_.Exception.InnerException.Message)"
            } finally { $c.Close() }
        }
        default { throw "Неизвестный инструмент: $($env:BFCODE_TOOL)" }
    }
} catch {
    "Ошибка: $($_.Exception.Message)"
    exit 1
}

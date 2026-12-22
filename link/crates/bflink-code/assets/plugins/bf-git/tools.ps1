# BFCode plugin bf-git: история, авторство строк и ветки (только чтение).
# Имя функции не должно совпадать с программой: функции PowerShell важнее программ, и
# `& git` внутри функции Git вызвал бы её саму (бесконечная рекурсия). Поэтому — полный путь.
$GitExe = (Get-Command git -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1).Source
# safe.bareRepository: файлы HEAD, config и objects без папки .git могла записать и модель
function Invoke-Git {
    $out = & $GitExe -c core.fsmonitor=false -c safe.bareRepository=explicit -C $Root @args 2>&1 | ForEach-Object { if ($_ -is [System.Management.Automation.ErrorRecord]) { $_.Exception.Message } else { $_ } }
    if ($LASTEXITCODE -ne 0) { throw (($out | Out-String).Trim()) }
    return $out
}
Set-Alias Git Invoke-Git
try {
    if (-not $GitExe) { throw 'git не найден в PATH' }
    switch ($env:BFCODE_TOOL) {
        'git_log' {
            $count = [int](Arg 'count' 20)
            $path = [string](Arg 'path' '')
            $fmt = '--pretty=format:%h %ad %an  %s'
            if ($path) {
                $full = InRoot $path
                Git log -n $count --date=short $fmt -- $full
            } else {
                Git log -n $count --date=short $fmt
            }
        }
        'git_blame' {
            $path = [string](Arg 'path' '')
            if (-not $path) { throw 'Нужен path' }
            $full = InRoot $path
            $start = [int](Arg 'start' 1)
            $end = [int](Arg 'end' ($start + 59))
            Git blame --date=short -L "$start,$end" -- $full
        }
        'git_show' {
            $rev = [string](Arg 'rev' 'HEAD')
            if ($rev -notmatch '^[\w./~^@{}-]+$') { throw "Неверная ревизия: $rev" }
            Git show --no-ext-diff --no-textconv --stat --date=short '--pretty=format:%H%n%an  %ad%n%n%s%n%n%b' $rev
            ''
            $diff = Git show --no-ext-diff --no-textconv --format= --unified=2 $rev
            $diff | Select-Object -First 400
            if (@($diff).Count -gt 400) { "… diff обрезан: показано 400 строк из $(@($diff).Count)" }
        }
        'git_branches' {
            Git branch -a -vv --sort=-committerdate
        }
        'git_file_history' {
            $path = [string](Arg 'path' '')
            if (-not $path) { throw 'Нужен path' }
            $full = InRoot $path
            $count = [int](Arg 'count' 15)
            Git log -n $count --follow --date=short '--pretty=format:%h %ad %an  %s' --stat -- $full
        }
        default { throw "Неизвестный инструмент: $($env:BFCODE_TOOL)" }
    }
} catch {
    "Ошибка: $($_.Exception.Message)"
    exit 1
}

# BFCode plugin bf-lint: линтеры, которые уже установлены.
# Инструмент не помечен «только чтение»: clippy выполняет build.rs проекта, eslint — его настройки.

function Has([string]$Name) { return [bool](Get-Command $Name -CommandType Application -ErrorAction SilentlyContinue) }

# Замечания одного линтера: повторы (clippy пишет их для каждой цели) убираются, длинный список режется
function Show-Findings([string]$Title, [string[]]$Lines, [int]$Max) {
    $u = @($Lines | Where-Object { $_ } | Select-Object -Unique)
    "== ${Title}: замечаний $($u.Count)"
    $u | Select-Object -First $Max
    if ($u.Count -gt $Max) { "… ещё $($u.Count - $Max)" }
}

function Invoke-Clippy([int]$Max) {
    $argv = @('clippy', '--offline', '--quiet', '--message-format=short', '--all-targets')
    $pkg = [string](Arg 'package' '')
    if ($pkg) {
        if ($pkg -notmatch '^[A-Za-z0-9_][A-Za-z0-9_-]*$') { throw "Странное имя крейта: $pkg" }
        $argv += @('-p', $pkg)
    }
    $out = @(& cargo $argv 2>&1 | ForEach-Object { "$_" })
    $code = $LASTEXITCODE
    $hits = @($out | Where-Object { $_ -match '^\S.*:\d+:\d+: (warning|error)' })
    Show-Findings 'clippy' $hits $Max
    if ($code -ne 0 -and -not ($hits -match ': error')) {
        "clippy не закончил работу (код $code):"
        $out | Where-Object { $_ -match '\S' } | Select-Object -Last 12
    }
}

function Invoke-Ruff([int]$Max) {
    # --no-fix: в настройках проекта могло стоять fix = true
    $out = @(& ruff check --no-fix --no-cache --output-format concise . 2>&1 | ForEach-Object { "$_" })
    $code = $LASTEXITCODE
    Show-Findings 'ruff' @($out | Where-Object { $_ -match '^\S.*:\d+:\d+: ' }) $Max
    if ($code -gt 1) { "ruff не закончил работу (код $code):"; $out | Select-Object -Last 8 }
}

function Invoke-Eslint([string]$Exe, [string]$Dir, [int]$Max) {
    $err = [IO.Path]::GetTempFileName()
    try {
        $raw = (& $Exe '.' --format json 2>$err | Out-String).Trim()
        $list = @()
        try {
            $list = @(($raw | ConvertFrom-Json) | ForEach-Object {
                    $f = $_.filePath
                    foreach ($m in $_.messages) {
                        '{0}:{1}:{2}: {3} {4}' -f (RelPath $f), $m.line, $m.column, $m.ruleId, ($m.message -replace '\s+', ' ')
                    }
                })
        } catch {
            'eslint не дал списка замечаний:'
            Get-Content -LiteralPath $err -Encoding UTF8 | Select-Object -First 8
            return
        }
        Show-Findings 'eslint' $list $Max
    } finally { Remove-Item -LiteralPath $err -ErrorAction SilentlyContinue }
}

try {
    if ($env:BFCODE_TOOL -ne 'lint') { throw "Неизвестный инструмент: $($env:BFCODE_TOOL)" }
    $dir = InRoot ([string](Arg 'path' '.'))
    if (-not (Test-Path -LiteralPath $dir -PathType Container)) { throw "Нет папки: $(Arg 'path' '.')" }
    $want = ([string](Arg 'tool' '')).ToLower()
    if ($want -and @('clippy', 'ruff', 'eslint') -notcontains $want) { throw "Линтер $want не поддерживается: есть clippy, ruff и eslint" }
    $max = [Math]::Max(1, [Math]::Min(200, [int](Arg 'count' 40)))
    Set-Location -LiteralPath $dir
    $any = $false

    if ((-not $want -or $want -eq 'clippy') -and (Test-Path -LiteralPath 'Cargo.toml')) {
        $any = $true
        if (Has 'cargo-clippy') { Invoke-Clippy $max } else { 'clippy не установлен (rustup component add clippy)' }
    }
    if (-not $want -or $want -eq 'ruff') {
        $py = (Test-Path -LiteralPath 'pyproject.toml') -or (Test-Path -LiteralPath 'ruff.toml') -or
            [bool](Get-ProjectFiles $dir 5000 | Where-Object { $_.Extension -eq '.py' } | Select-Object -First 1)
        if ($py) { $any = $true; if (Has 'ruff') { Invoke-Ruff $max } else { 'ruff не установлен (pip install ruff)' } }
    }
    if ((-not $want -or $want -eq 'eslint') -and (Test-Path -LiteralPath 'package.json')) {
        $any = $true
        # только установленный: npx стал бы скачивать пакет
        $local = Join-Path $dir 'node_modules\.bin\eslint.cmd'
        if (Test-Path -LiteralPath $local) { Invoke-Eslint $local $dir $max }
        elseif (Has 'eslint') { Invoke-Eslint 'eslint' $dir $max }
        else { 'eslint не установлен в проекте' }
    }
    if (-not $any) { 'Подходящего линтера нет: в папке не видно Cargo.toml, файлов Python или package.json.' }
} catch {
    "Ошибка: $($_.Exception.Message)"
    exit 1
}

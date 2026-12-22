# BFCode plugin bf-strata: состояние локального сервера моделей Strata (только GET на этом компьютере, без ключа).

# Занятый ответом модели ПК отвечает и через несколько секунд
function Get-Json([int]$Port, [string]$Path, [int]$Wait = 10000) {
    $q = [Net.HttpWebRequest]::Create("http://127.0.0.1:$Port$Path")
    $q.Proxy = $null; $q.AllowAutoRedirect = $false; $q.Timeout = $Wait; $q.ReadWriteTimeout = $Wait
    try { $resp = $q.GetResponse() }
    catch [Net.WebException] {
        $r = $_.Exception.Response
        if ($r) { $code = [int]$r.StatusCode; $r.Close(); return @{ code = $code } }
        return @{ code = 0 }
    }
    try {
        $text = (New-Object IO.StreamReader $resp.GetResponseStream(), ([Text.Encoding]::UTF8)).ReadToEnd()
        try { return @{ code = 200; data = ($text | ConvertFrom-Json) } } catch { return @{ code = 200 } }
    } finally { $resp.Close() }
}
function Num($V, [string]$Unit) { if ($null -eq $V) { return $null }; return ('{0:0.#} {1}' -f [double]$V, $Unit) }

try {
    if ($env:BFCODE_TOOL -ne 'strata_status') { throw "Неизвестный инструмент: $($env:BFCODE_TOOL)" }
    $given = [int](Arg 'port' 0)
    # Стучимся только туда, где кто-то слушает: отказ закрытого порта в Windows занимает секунды
    $open = @([Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners() | ForEach-Object { $_.Port })
    $ports = @(if ($given) { $given } else { @(8080) + (18500..18520) + @(8095) })
    $hit = $null
    foreach ($p in ($ports | Where-Object { $open -contains $_ })) {
        # при переборе за портом может быть чужая программа, которая молчит
        $h = Get-Json $p '/health' $(if ($given) { 10000 } else { 3000 })
        if ($h.data -and $h.data.service -eq 'strata') { $hit = @{ port = $p; health = $h.data }; break }
    }
    if (-not $hit) {
        if ($given) { "На порту $given Strata не отвечает." } else { 'Strata не запущена (или слушает нестандартный порт: передайте port).' }
        return
    }
    $h = $hit.health; $p = $hit.port
    "Strata работает: http://127.0.0.1:$p"
    if ($h.loaded -eq $false) { 'Модель не загружена.' } else { "Модель: $($h.model)$(if ($h.max_context) { ", контекст до $($h.max_context) токенов" })$(if ($h.images) { ', понимает картинки' })" }
    $s = Get-Json $p '/v1/status'
    $m = Get-Json $p '/metrics'
    if ($s.data) {
        if ($s.data.context.native) { "Родной контекст модели: $($s.data.context.native) токенов" }
        if ($s.data.activity) { "Сейчас: $(if ($s.data.activity -is [string]) { $s.data.activity } else { $s.data.activity | ConvertTo-Json -Compress -Depth 3 })" }
        $t = $s.data.last_timings
        if ($t) {
            $line = @((Num $t.prompt_per_second 'ток/с чтение'), (Num $t.predicted_per_second 'ток/с ответ')) | Where-Object { $_ }
            if ($line) { "Последний запрос: $($line -join ', ')" }
        }
    }
    if ($m.data.live) {
        $line = @((Num $m.data.live.tok_s_mean 'ток/с в среднем'), $(if ($m.data.live.queued) { "в очереди: $($m.data.live.queued)" })) | Where-Object { $_ }
        if ($line) { "Скорость: $($line -join ', ')" }
    }
    $list = Get-Json $p '/v1/models'
    if ($list.data.data) { "В /v1/models: $((@($list.data.data) | Select-Object -First 8 | ForEach-Object { $_.id }) -join ', ')" }
    if (@($s.code, $m.code, $list.code) -contains 401) { 'Часть сведений закрыта ключом: он нужен для запросов к модели.' }
} catch {
    "Ошибка: $($_.Exception.Message)"
    exit 1
}

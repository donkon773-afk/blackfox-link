# BFCode plugin bf-harness: отвечает ли локальный Multi-Harness. Только открытый /api/health, без токена.
try {
    if ($env:BFCODE_TOOL -ne 'harness_health') { throw "Неизвестный инструмент: $($env:BFCODE_TOOL)" }
    $port = [int](Arg 'port' 5833)
    if ($port -lt 1 -or $port -gt 65535) { throw "Нет такого порта: $port" }
    $open = @([Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners() | ForEach-Object { $_.Port })
    if ($open -notcontains $port) { "Multi-Harness не запущен: порт $port никто не слушает."; return }
    $q = [Net.HttpWebRequest]::Create("http://127.0.0.1:$port/api/health")
    $q.Proxy = $null; $q.AllowAutoRedirect = $false; $q.Timeout = 10000; $q.ReadWriteTimeout = 10000
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $data = $null
    try {
        $resp = $q.GetResponse()
        try { $data = (New-Object IO.StreamReader $resp.GetResponseStream(), ([Text.Encoding]::UTF8)).ReadToEnd() | ConvertFrom-Json } finally { $resp.Close() }
    } catch { "Порт $port занят, но на /api/health ответа нет: $($_.Exception.Message)"; return }
    if ("$($data.name)" -notlike '*Harness*') { "На порту $port работает другая программа."; return }
    "$($data.name) $($data.version) отвечает на порту $port за $($clock.ElapsedMilliseconds) мс."
    'Агенты, комнаты и задачи видны через сервер MCP хаба: для них нужен его токен.'
} catch {
    "Ошибка: $($_.Exception.Message)"
    exit 1
}

# BFCode plugin bf-api: проба адреса на этом компьютере. Только GET и HEAD, без переходов и прокси.

# Строение JSON: имена полей и типы. Значения не показываются: в ответе могут быть чужие данные
function Get-Shape($V, [int]$Depth) {
    if ($null -eq $V) { return 'null' }
    if ($V -is [string]) { return 'строка' }
    if ($V -is [bool]) { return 'да/нет' }
    if ($V -is [ValueType]) { return 'число' }
    if ($V -is [System.Collections.IList]) {
        if ($V.Count -eq 0) { return '[]' }
        if ($Depth -le 0) { return "[…] ($($V.Count))" }
        return "[$(Get-Shape $V[0] ($Depth - 1))] ($($V.Count))"
    }
    if ($Depth -le 0) { return '{…}' }
    $keys = @($V.Keys)
    $parts = @($keys | Select-Object -First 25 | ForEach-Object { "${_}: $(Get-Shape $V[$_] ($Depth - 1))" })
    if ($keys.Count -gt 25) { $parts += "… ещё $($keys.Count - 25)" }
    return '{ ' + ($parts -join ', ') + ' }'
}

try {
    if ($env:BFCODE_TOOL -ne 'api_try') { throw "Неизвестный инструмент: $($env:BFCODE_TOOL)" }
    $uri = $null
    if (-not [Uri]::TryCreate([string](Arg 'url' ''), 'Absolute', [ref]$uri) -or @('http', 'https') -notcontains $uri.Scheme) {
        throw 'Нужен полный адрес: http://127.0.0.1:порт/путь'
    }
    # Host разбирает сам .NET: http://127.0.0.1@чужой.сайт даст чужой хост
    if (@('127.0.0.1', 'localhost', '[::1]') -notcontains $uri.Host -or $uri.UserInfo) { throw 'Разрешены только адреса на этом компьютере (127.0.0.1, localhost, [::1])' }
    # имя localhost могли подменить в файле hosts, а числовой адрес — нет
    if ($uri.Host -eq 'localhost') { $b = New-Object UriBuilder $uri; $b.Host = '127.0.0.1'; $uri = $b.Uri }
    $method = ([string](Arg 'method' 'GET')).ToUpper()
    if (@('GET', 'HEAD') -notcontains $method) { throw "Метод $method здесь не разрешён: для него есть действие http, оно спрашивает согласия" }
    $wait = [Math]::Max(1, [Math]::Min(60, [int](Arg 'timeout' 10)))

    $q = [Net.HttpWebRequest]::Create($uri)
    $q.Method = $method; $q.AllowAutoRedirect = $false; $q.Proxy = $null; $q.UserAgent = 'bfcode'
    $q.Timeout = $wait * 1000; $q.ReadWriteTimeout = $wait * 1000
    $clock = [Diagnostics.Stopwatch]::StartNew()
    try { $resp = $q.GetResponse() }
    catch [Net.WebException] {
        $resp = $_.Exception.Response
        if (-not $resp) {
            if ($_.Exception.Status -eq 'Timeout') { throw "Нет ответа за $wait с" }
            throw "Соединиться не удалось: порт $($uri.Port) не отвечает (если программа слушает только IPv6, адрес — http://[::1]:$($uri.Port))"
        }
    }
    try {
        $first = $clock.ElapsedMilliseconds
        $mem = New-Object IO.MemoryStream
        $s = $resp.GetResponseStream(); $buf = New-Object byte[] 65536
        $cut = $false
        # поток событий может не закончиться никогда: читаем до предела по времени и размеру
        try {
            while (($n = $s.Read($buf, 0, $buf.Length)) -gt 0) {
                $mem.Write($buf, 0, $n)
                if ($mem.Length -gt 2MB -or $clock.Elapsed.TotalSeconds -gt $wait) { $cut = $true; break }
            }
        } catch { $cut = $true }
        $code = [int]$resp.StatusCode
        "$method $($uri.AbsolutePath) -> $code $($resp.StatusDescription)"
        "Время: заголовки $first мс, всего $($clock.ElapsedMilliseconds) мс; размер: $(Size $mem.Length)$(if ($cut) { ' (прочитано не всё)' })"
        "Тип: $($resp.ContentType)"
        if ($resp.Headers['Location']) { "Переадресация на: $($resp.Headers['Location']) (не выполнена)" }
        if ($code -eq 401 -or $code -eq 403) { 'Нужен ключ или вход: этот инструмент их не передаёт.' }
        if ($mem.Length) {
            $text = [Text.Encoding]::UTF8.GetString($mem.ToArray()).TrimStart([char]0xFEFF)
            $json = $null
            if (-not $cut -and $text -match '^\s*[\[{]') {
                Add-Type -AssemblyName System.Web.Extensions
                $ser = New-Object System.Web.Script.Serialization.JavaScriptSerializer
                $ser.MaxJsonLength = 8MB
                try { $json = $ser.DeserializeObject($text) } catch {}
            }
            if ($null -ne $json) { 'JSON: ' + (Get-Shape $json 4) }
            else { 'Начало ответа (не JSON): ' + (($text.Substring(0, [Math]::Min(300, $text.Length)) -replace '\s+', ' ').Trim()) }
        }
    } finally { $clock.Stop(); $q.Abort(); $resp.Close() }
} catch {
    "Ошибка: $($_.Exception.Message)"
    exit 1
}

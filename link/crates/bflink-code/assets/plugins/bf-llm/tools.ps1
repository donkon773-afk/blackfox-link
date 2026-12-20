# BFCode plugin bf-llm: файлы моделей GGUF и их метаданные (только чтение, любые папки).
function Get-ModelDirs {
    $cands = @(
        (Join-Path $env:USERPROFILE '.lmstudio\models'),
        (Join-Path $env:USERPROFILE '.cache\lm-studio\models'),
        (Join-Path $env:LOCALAPPDATA 'llama.cpp'),
        (Join-Path $env:USERPROFILE 'models')
    )
    return $cands | Where-Object { $_ -and (Test-Path -LiteralPath $_) }
}
function Read-GgufMeta([string]$Path) {
    $fs = [IO.File]::Open($Path, 'Open', 'Read', 'ReadWrite')
    $r = New-Object IO.BinaryReader($fs)
    try {
        $magic = [Text.Encoding]::ASCII.GetString($r.ReadBytes(4))
        if ($magic -ne 'GGUF') { throw 'Не файл GGUF' }
        $ver = $r.ReadUInt32()
        $tensors = $r.ReadUInt64()
        $kvs = $r.ReadUInt64()
        $meta = [ordered]@{ 'gguf.version' = $ver; 'tensor_count' = $tensors }
        $readStr = { $len = $r.ReadUInt64(); [Text.Encoding]::UTF8.GetString($r.ReadBytes([int]$len)) }
        $readVal = $null
        $readVal = {
            param([uint32]$t)
            switch ($t) {
                0 { $r.ReadByte() } 1 { $r.ReadSByte() } 2 { $r.ReadUInt16() } 3 { $r.ReadInt16() }
                4 { $r.ReadUInt32() } 5 { $r.ReadInt32() } 6 { $r.ReadSingle() } 7 { $r.ReadBoolean() }
                8 { & $readStr } 10 { $r.ReadUInt64() } 11 { $r.ReadInt64() } 12 { $r.ReadDouble() }
                9 {
                    $it = $r.ReadUInt32(); $n = $r.ReadUInt64()
                    if ($it -eq 8) { for ($i = 0; $i -lt $n; $i++) { $l = $r.ReadUInt64(); [void]$fs.Seek([int64]$l, 'Current') } }
                    else {
                        $sz = @{ 0 = 1; 1 = 1; 2 = 2; 3 = 2; 4 = 4; 5 = 4; 6 = 4; 7 = 1; 10 = 8; 11 = 8; 12 = 8 }[[int]$it]
                        if (-not $sz) { throw "Вложенный массив типа $it не поддерживается" }
                        [void]$fs.Seek([int64]($sz * $n), 'Current')
                    }
                    "[массив из $n]"
                }
                default { throw "Неизвестный тип значения $t" }
            }
        }
        for ($k = 0; $k -lt $kvs; $k++) {
            $key = & $readStr
            $type = $r.ReadUInt32()
            $meta[$key] = & $readVal $type
        }
        return $meta
    } finally { $r.Close(); $fs.Close() }
}
try {
    switch ($env:BFCODE_TOOL) {
        'gguf_list' {
            $path = [string](Arg 'path' '')
            $dirs = if ($path) { @($path) } else { @(Get-ModelDirs) }
            if (-not $dirs) { 'Папка с моделями не задана и стандартные папки (LM Studio, ~/models) не найдены: передайте path.'; break }
            $total = 0
            foreach ($d in $dirs) {
                if (-not (Test-Path -LiteralPath $d)) { "Нет папки: $d"; continue }
                $files = Get-ChildItem -LiteralPath $d -Recurse -File -Filter *.gguf -ErrorAction SilentlyContinue | Sort-Object Length -Descending
                "$d — моделей GGUF: $(@($files).Count)"
                foreach ($f in $files) {
                    $total += $f.Length
                    '  {0,10}  {1}' -f (Size $f.Length), $f.FullName.Substring($d.TrimEnd('\').Length).TrimStart('\')
                }
            }
            "Всего: $(Size $total)"
        }
        'gguf_meta' {
            $path = [string](Arg 'path' '')
            if (-not $path) { throw 'Нужен path к файлу .gguf' }
            if (-not (Test-Path -LiteralPath $path)) { $path = InRoot $path }
            $m = Read-GgufMeta $path
            $arch = $m['general.architecture']
            "$path ($(Size (Get-Item -LiteralPath $path).Length))"
            $important = @('general.name', 'general.architecture', 'general.size_label', 'general.file_type', 'general.quantization_version',
                "$arch.context_length", "$arch.block_count", "$arch.embedding_length", "$arch.feed_forward_length",
                "$arch.attention.head_count", "$arch.attention.head_count_kv", "$arch.attention.key_length", "$arch.expert_count",
                "$arch.expert_used_count", "$arch.rope.freq_base", 'tokenizer.ggml.model', 'tokenizer.chat_template')
            foreach ($k in $important) {
                if ($m.Contains($k)) {
                    $v = "$($m[$k])"
                    if ($v.Length -gt 300) { $v = $v.Substring(0, 300) + '…' }
                    '{0} = {1}' -f $k, $v
                }
            }
            ''
            "Всего ключей метаданных: $($m.Count). Прочие:"
            foreach ($k in $m.Keys) {
                if ($important -contains $k) { continue }
                $v = "$($m[$k])"; if ($v.Length -gt 120) { $v = $v.Substring(0, 120) + '…' }
                "  $k = $v"
            }
        }
        default { throw "Неизвестный инструмент: $($env:BFCODE_TOOL)" }
    }
} catch {
    "Ошибка: $($_.Exception.Message)"
    exit 1
}

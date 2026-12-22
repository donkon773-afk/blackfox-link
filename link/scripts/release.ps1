# Сборка выпуска BlackFox Link для Windows x64: dist\BlackFoxLink-<версия>-win-x64.zip и .sha256.
# Запуск из корня репозитория: powershell -ExecutionPolicy Bypass -File scripts\release.ps1
# Ничего никуда не публикует.

$ErrorActionPreference = 'Stop'
# link\ внутри монорепозитория BlackFox: сборка общая, target — в корне репозитория
$root = Split-Path -Parent $PSScriptRoot
$target = Join-Path (Split-Path -Parent $root) 'target'
Set-Location $root

$version = (Select-String -Path crates\bflink-app\Cargo.toml -Pattern '^version = "(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$name = "BlackFoxLink-$version-win-x64"
$dist = Join-Path $root 'dist'
$stage = Join-Path $dist $name

# cargo пишет ход сборки в stderr; при 'Stop' PowerShell 5.1 из консоли принял бы это за ошибку
$ErrorActionPreference = 'Continue'
cargo build --release -p bflink-app -p bflink-engine -p bf-agent -p bflink-code -p bf-apps 2>&1 | ForEach-Object { "$_" }
$built = $LASTEXITCODE
$ErrorActionPreference = 'Stop'
if ($built -ne 0) { throw 'cargo build завершился с ошибкой' }

if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force (Join-Path $stage 'docs') | Out-Null

foreach ($exe in 'bflink.exe', 'bfmoe.exe', 'bf-agent.exe', 'bfcode.exe', 'bf-apps.exe') {
    Copy-Item (Join-Path $target "release\$exe") $stage
}
Copy-Item docs\CLUSTER.md, docs\HUB_CONNECTOR.md (Join-Path $stage 'docs')

# проверка: свой движок запускается и сообщает о себе
$caps = & (Join-Path $stage 'bfmoe.exe') capabilities | ConvertFrom-Json
if (-not $caps) { throw 'bfmoe capabilities не ответил' }

$readme = @"
BlackFox Link $version — Windows x64

bflink.exe  — программа: машины, модели, запуск движков, чат.
bfmoe.exe   — свой движок BlackFox (должен лежать рядом с bflink.exe).
bf-agent.exe — узел машины (ноутбука и др.), общий с OnePC. Должен лежать рядом с bflink.exe:
              кнопка «Собрать пакет» на вкладке «Машины» кладёт его в пакет для машины.
              На машине: pair_agent.bat (сопряжение), затем start_agent.bat или автозапуск.
bfcode.exe  — BFCode в терминале: помощник по коду на локальной модели
              (bfcode "задача" --root ПАПКА). В окне bflink.exe — вкладка «BFCode».
bf-apps.exe — программы BlackFox на этом ПК: что работает и запуск (bf-apps list).
              В окне bflink.exe — вкладка «Приложения».

Быстрый старт
1. Запустите bflink.exe.
2. Вкладка «Модели»: укажите папку с моделями GGUF или скачайте модель с Hugging Face.
   После скачивания программа сама подберёт параметры запуска.
3. Вкладка «Запуск»: выберите движок (llama.cpp или bfmoe) и модель, примените готовый
   набор или нажмите «Подобрать автоматически», затем «Запустить».
   У каждого параметра есть кнопка «?» с объяснением.
4. Вкладка «Чат» — разговор с запущенной моделью.

Движок llama.cpp ставится отдельно (вкладка «Движки» подскажет, где его взять).
bfmoe открывает архитектуры: $($caps.model.architectures -join ', ').

Кластер (одна модель на нескольких компьютерах) — docs\CLUSTER.md.
Подключение к BlackFox Hub — docs\HUB_CONNECTOR.md.

Требования: Windows 10/11 x64, процессор с AVX2. Видеокарта NVIDIA необязательна
(драйвер 525+; для ускорения промпта — GTX 10xx и новее).
"@
Set-Content -Path (Join-Path $stage 'README.txt') -Value $readme -Encoding UTF8

$zip = Join-Path $dist "$name.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
# Compress-Archive в PowerShell 5.1 пишет пути с '\': unzip и другие распаковщики делают из
# них имена файлов. Пишем сами: папка $name/ в корне архива, разделитель '/'.
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
$archive = [System.IO.Compression.ZipFile]::Open($zip, 'Create')
try {
    Get-ChildItem -Recurse -File $stage | ForEach-Object {
        $entry = $name + '/' + $_.FullName.Substring($stage.Length + 1).Replace('\', '/')
        [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $_.FullName, $entry, 'Optimal') | Out-Null
    }
} finally {
    $archive.Dispose()
}
$hash = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
$size = (Get-Item $zip).Length
Set-Content -Path "$zip.sha256" -Value "$hash  $name.zip" -Encoding ASCII
Write-Output "Готово: $zip"
Write-Output "Размер: $size байт"
Write-Output "SHA-256: $hash"

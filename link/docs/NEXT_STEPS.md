# BlackFox Link (Rust): что сделано и что доработать

Состояние на 12.12.2026, ветка `rust/agent-ui`. Документ для следующего исполнителя (облачная
сессия или разработчик): что работает, что проверено, что осталось и с чего начинать.

## Как собрать и проверить

```powershell
cargo build --release --workspace
cargo test --release --workspace          # 113 тестов
cargo clippy --workspace --all-targets    # должно быть чисто
powershell -ExecutionPolicy Bypass -File scripts\release.ps1   # dist\BlackFoxLink-<версия>-win-x64.zip
```

- Сверка bfmoe с llama.cpp (нужны модель и llama.cpp b13159 в `C:\llama.cpp\b13159`):
  `BFLINK_REAL_MODEL=<Qwen3-0.6B-Q8_0.gguf> BFLINK_DEVICE=cuda cargo test --release -p bflink-engine --test llama_oracle -- --ignored --test-threads=1`.
  Сейчас: 160/160 токенов, 3/3 диалога дословно.
- Снимки всех вкладок без участия человека: `bflink --screenshot <папка>`. С `--run "<вопрос>"`
  программа запускает выбранную модель, задаёт вопрос в чате и останавливает её.
  Без окна и с учебными данными: `BFLINK_HOME=<пустая папка> bflink --hidden --demo --screenshot <папка>`;
  `--only overview,settings` снимает только нужное, `BFLINK_MOTION=off` выключает движение.
- Время кадра интерфейса по вкладкам: `BFLINK_FRAME_STATS=1`; сколько кадров рисуется в покое и под
  нагрузкой — `bflink --measure <папка>` (тоже с отдельным `BFLINK_HOME`).
- Время фаз слоя bfmoe: `BFMOE_PROFILE=1`.
- Для тестов не использовать настоящий `%APPDATA%\BlackFoxLink\terminal.json`: задавать `BFLINK_HOME`
  с копией.

## Что готово

| Часть | Состояние |
|---|---|
| Программа `bflink` (egui) | вкладки: Обзор, Машины, Модели (+ Hugging Face), Движки, Запуск, Чат, Сеть, Журнал, Справка |
| Настройки движков | реестр `crates/bflink-engines/src/params.rs`: около 60 параметров, у каждого «?» со справкой |
| Наборы и автоподбор | встроенные наборы, свои наборы, автоподбор после скачивания модели (`tune.rs`) |
| Движки | llama.cpp, bfmoe, ik_llama.cpp, RustingStrata, QuestWend, ExLlamaV3 (TabbyAPI); Ollama, LM Studio и OpenAI-совместимые серверы — только по адресу |
| Свой движок bfmoe | GGUF: llama, qwen2, qwen3, qwen3moe, gpt-oss; CPU и CUDA (свой PTX); OpenAI API, совместимый с хабом |
| Кластер bfmoe | слои по машинам (`bfmoe worker`, `--remote`), HMAC-ключ, восстановление KV; см. `docs/CLUSTER.md` |
| Связь с хабом | контракт `/health`, `/bfmoe/v1/capabilities`, `/bfmoe/v1/status`; см. `docs/HUB_CONNECTOR.md` |
| Выпуск | `scripts/release.ps1`: zip с папкой, README, SHA-256 (+ `bf-agent.exe`) |
| Агент машины | узел `bf-agent` экосистемы (`../crates/bf-agent`, модуль `machine`): канал bf-core и сопряжение вместо HTTP и токена (этап 3b) |

Проверено вживую на RTX 3060 12 ГБ:

- Запуск из программы на Qwen3-0.6B: llama.cpp, bfmoe, ik_llama.cpp (254 ток/с), RustingStrata
  (301 ток/с), QuestWend (129 ток/с). Каждый ответил в чате.
- Кластер bfmoe между двумя процессами на одном ПК даёт тот же текст, что и один процесс.
- Python-хаб (ветка `feat/bfmoe-connector` репозитория хаба) определяет bfmoe и запускает его.

## Агент на Rust (сделано 15.12.2026 на ноутбуке; заменён узлом `bf-agent` на этапе 3b)

> История: HTTP-агент `bflink-agent` и Python-терминал удалены. Действия агента перенесены в
> `crates/bf-agent` (модуль `machine`), Link говорит с ним по каналу bf-core; пакет для машины —
> `bf-agent.exe` и батники (`pair_agent.bat`, `start_agent.bat`, автозапуск). Ниже — как было.

- `crates/bflink-agent`: все маршруты `agent.py` (`/ping /status /rpc/* /devices /log /power
  /firewall /shell/run /config /models /speed/*`), `--init`, `--speed-only`, `--port`, а вместо
  Python-однострочника в батниках — `--shell on|off [--confirm]`. Файлы `agent.json`,
  `rpc-server.pid.json`, `logs/rpc-server.log` те же: токен переходит без изменений, rpc-server,
  запущенный Python-агентом, подхватывается.
- Проверка: 25 модульных тестов + 8 тестов протокола через `bflink-net::AgentClient`; живое
  сравнение с Python-агентом на ноутбуке — те же коды и поля во всех 13 запросах (в `/status`
  лишнее только `agent.impl = "rust"`); с ПК терминальный токен принят, `/status` за 2,9 с,
  замер ноутбук → ПК 884 Мбит/с.
- Найдено попутно: Python-агент после ответа без чтения тела (например, 403 на `/shell/run`) не
  дочитывает тело и следующий запрос того же соединения разбирает как мусор (HTML 400).
  Rust-агент тело дочитывает.
- Установлен на ноутбуке в `C:\BlackFoxLink` (`bflink-agent.exe`, батники переписаны, старые —
  `*_python.bat`, копия настроек — `data\agent.json.bak-python`).
- Осталось: пакет для новой машины (`bflink-setup::package`) всё ещё кладёт Python-агента —
  переключить на `bflink-agent.exe` (exe нужно встроить или класть рядом с `bflink.exe`).
  Батники держать в ASCII: cmd неверно читает строки UTF-8 с кириллицей и пропускает команды.

## Что доработать

Порядок — по важности.

### 1. ExLlamaV3 (TabbyAPI): живая проверка

Команда собрана по `node_agent.py` хаба (`_exl3_plan`) и покрыта тестом
(`runtimes.rs`, `tabby_listens_only_here_and_needs_a_folder`). Вживую не запускалась: на машине
нет модели EXL3.

- Скачать маленькую модель EXL3 (например, Qwen3-0.6B или 1.7B в exl3) и запустить через
  `bflink --run`.
- Проверить, что TabbyAPI принимает `--model-dir`, `--model-name`, `--max-seq-len`,
  `--disable-auth`, `--allowed-origins` (TabbyAPI в `%LOCALAPPDATA%\BlackFox\runtimes\tabbyapi`).
- ~~Сканер папок EXL3~~ — сделано (ветка `rust/cloud-finish`): `bflink-engines::exl3` находит
  папки с `config.json` (`quantization_config.quant_method = exl3`) и `*.safetensors`; когда
  выбран ExLlamaV3, «Модели» показывает их списком, «Выбрать» пишет путь в `exl3_dir`.
  Осталась живая проверка с настоящей моделью.

### 2. Готовность сервера для движков, которые грузятся долго

`views/server.rs` → `health()` считает сервер готовым, как только порт отвечает на `/health`.
RustingStrata открывает порт до загрузки модели (первый запуск ещё компилирует ядра CUDA,
у нас это заняло 3 минуты). Режим `--run` из-за этого шлёт вопрос слишком рано.

~~Сделать проверку готовности по движку~~ — сделано (ветка `rust/cloud-finish`):
`bflink-engines::ready` — свой сервер считается готовым после пробного запроса
`/v1/chat/completions` с `max_tokens: 1` (один раз на запуск, по PID); до этого «загружается».
`--run` ждёт до 6 минут. Проверить вживую на первом запуске RustingStrata.

### 3. Кластер bfmoe на двух настоящих машинах

Проверено 15.12.2026 на ПК + ноутбуке по Wi-Fi (подробно — `docs/CLUSTER.md`): ответы
Qwen3-0.6B и gpt-oss-20B совпали с одной машиной, восстановление после перезапуска воркера
работает. Раскладка видеопамяти исправлена (эмбеддинги и чужой выходной слой больше не
занимают бюджет карты): gpt-oss-20B — 29 ток/с (ноутбук 19..24) против 44 у одного ПК.
Осталось:
- Воркер отображает в память весь файл модели — на машине с 16 ГБ это вытесняет остальное.
- Подбор границ: сейчас их задают руками, а лучшая раскладка зависит от карты воркера.
- В программе: кнопка «запустить воркер» на вкладке «Машины» через агента машины
  (`bflink-setup`), сейчас воркер запускают руками.

### 4. Скорость bfmoe

Цели (по исследованию Astra): gpt-oss-20B — генерация 58 ток/с, промпт 320 ток/с;
Qwen3-0.6B — 250 / 4500.

Сейчас gpt-oss-20B на RTX 3060: генерация 32–36 ток/с, промпт 239–241. Профиль
(`BFMOE_PROFILE=1`, промпт 512 токенов):

| Фаза | Время |
|---|---|
| эксперты на карте | ~900 мс |
| внимание | ~520–860 мс, растёт с длиной |
| эксперты гостевого слоя | ~400 мс |

Что делать, по выгоде:
1. **Внимание для длинного промпта.** `attention` в `gpu/other.ptx` — одна пара (голова,
   токен) на блок, скалярные произведения из глобальной памяти. Нужно тайловое внимание
   (flash-attention: K/V в shared memory, онлайн-softmax).
2. **Тайловый GEMM для MXFP4** (как `gpu/gemm.rs` для Q8_0: int8-активации и dp4a). Эксперты
   gpt-oss — MXFP4.
3. **CUDA Graphs** для декода: меньше накладных расходов на запуск ядер.
4. ~~Синхронизации в `layer()`~~ — уже так: `mark()` синхронизирует карту только под
   `BFMOE_PROFILE`.

После каждого шага прогонять сверку (oracle) и тесты `gpu`/`cluster`.

### 5. Связь с хабом

- **Python-хаб.** Ветка `feat/bfmoe-connector` (репозиторий BlackFoxGroup AI, worktree
  `.claude/worktrees/bfmoe-connector`) закоммичена локально, не слита. После слияния
  `node_agent.py` нужно подписать обычной процедурой.
- **Python-хаб: что ещё не сделано.**
  - `kind` при запуске движка (`hub_parts/23_devenv.py:517` всегда ставит `llamacpp`).
  - Наборы с bfmoe.
  - Управление кластером из хаба.
- **Rust-хаб** (ветка `rust/hub-migration`, переносится отдельной облачной сессией): требования
  в `docs/HUB_CONNECTOR.md`, раздел про Rust-хаб. Его код из этой ветки не трогать.

### 6. LM Studio и Ollama как управляемые движки

Сейчас программа только видит их по адресу и показывает модели. Хаб умеет больше:
- загрузить модель в LM Studio через `lms load` (CLI `%USERPROFILE%\.lmstudio\bin\lms.exe`) с
  контекстом и выгрузкой на GPU;
- в Ollama — `ollama run` / API `/api/generate` с `keep_alive` и `num_ctx`.

Добавить их в список движков на вкладке «Запуск» с этими параметрами.

### 7. Мелочи

- ~~Бюджет видеопамяти QuestWend и запас RustingStrata в автоподборе~~ — сделано
  (`tune.rs`, `memory_limits`).
- ~~Таймаут в `engine::tests::distinguishes_loading_and_absent`~~ — сделано: в тестах опрос
  ждёт 10 с.
- ~~Физические ядра по догадке «потоки / 2»~~ — сделано: `bflink_sys::physical_cores`
  (GetLogicalProcessorInformationEx); догадка осталась запасным вариантом.
- Три теста (`llama::command_matches_the_python_layout`, `runtimes::strata_command_matches_hub`,
  `runtimes::tabby_listens_only_here_and_needs_a_folder`) проверяют пути Windows и падают вне
  Windows. Программа только для Windows, поэтому это не ошибка.
- Проверить отзывчивость интерфейса вживую мышкой. Замер в режиме снимков: «Запуск» 0,6 мс на
  кадр, худший 2,6 мс.

## Ограничения, которые нужно соблюдать

- Ничего не пушить и не сливать без слова владельца.
- Не трогать чужие процессы: llama-server LM Studio (порт 1234) и Ollama (11434). Останавливать
  только то, что запущено самим.
- Ноутбук (192.168.0.84) — только с разрешения владельца.
- Боевой checkout хаба `G:\Desktop\BlackFoxGroup AI` и его ветку `feat/sky-typesafe-triage` не
  трогать.
- Модели gpt-6.2-astra не запускать и модели Codex без спроса не подменять.

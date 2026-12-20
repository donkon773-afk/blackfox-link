# Коннектор BlackFox Link (bfmoe) ↔ BlackFox Hub

Статус на 12.12.2026. Контракт v1 реализован в Link (ветка `rust/agent-ui`), подключение к Python-хабу —
в ветке хаба `feat/bfmoe-connector` (не запушена). Rust-хаб переносит облачная сессия: ниже требования к ней.
Полный проект — `docs/BFMOE_PLAN_ROUND2_ASTRA.md`, раздел D (gpt-6.3-astra, проверен Claude).

## Как это устроено

```
BlackFox Hub (Python или Rust)
   └─ node_agent.py (подписанный, общий для обеих версий хаба)
        └─ runtime_plan / runtime_start / runtime_stop  →  bfmoe serve … на 127.0.0.1
             └─ OpenAI API + /bfmoe/v1/*  ←  хаб опрашивает через адаптер bfmoe
```

Хаб выбирает узел и модель, агент запускает и останавливает процесс, bfmoe сам размещает слои и эксперты
по CPU и GPU. Кластер bfmoe (диапазоны слоёв на нескольких машинах) — следующий этап: координатор
bfmoe будет виден хабу как один движок, план кластера хранит агент.

## Контракт v1 (реализовано в Link)

Все адреса — только `127.0.0.1`; наружу их открывает агент по подписанному каналу хаба.

| Метод | Адрес | Ответ |
|---|---|---|
| GET | `/health` | 503 `{"status":"loading","engine":"bfmoe","api_version":1}` во время загрузки; 200 `{"status":"ok","engine":"bfmoe","api_version":1,"model":"<alias>"}` |
| GET | `/v1/models` | `{"data":[{"id":"<alias>","object":"model","owned_by":"bfmoe","bfmoe":{"api_version":1,"architecture":"gpt-oss","context_length":4096}}]}` — без поля `meta`, чтобы хаб не принял за llama.cpp |
| POST | `/v1/chat/completions` | OpenAI, поток SSE или целиком; `usage` и `timings` в формате llama-server: `prompt_n`, `prompt_ms`, `prompt_per_second`, `predicted_n`, `predicted_ms`, `predicted_per_second`, `cache_n`; `reasoning_content` отдельно |
| GET | `/bfmoe/v1/capabilities` | устройства (CPU с AVX2/FMA, CUDA), архитектуры, форматы весов, возможности, пределы; отвечает и во время загрузки |
| GET | `/bfmoe/v1/status` | фактическое размещение: `architecture`, `layers`, `device`, `gpu`, `context`, `threads`, `moe_layers`, `expert_layers_on_cpu`, `weight_bytes` |

Командная строка: `bfmoe serve <model.gguf> --host 127.0.0.1 --port P --ctx N --threads T --alias NAME
--device auto|cpu|cuda [--gpu-experts N]`; `bfmoe capabilities` печатает тот же JSON, что `/bfmoe/v1/capabilities`.

Признак движка — `/health` с `engine == "bfmoe"`. Его нужно проверять раньше эвристик llama.cpp
(`/props` с `build_info`, поле `meta` в `/v1/models`).

## Python-хаб: ветка `feat/bfmoe-connector`

- `node_agent.py`: движок `bfmoe` в `ENGINES` (архитектуры как у `bfmoe capabilities`), поля профиля
  `bfmoe_device` (`auto|cpu|cuda`) и `bfmoe_gpu_experts` (−1 — сам), своя ветка в `_engine_command`.
  Чужие параметры (flash_attn, cpu_experts…) профиль bfmoe отвергает.
  Бинарник ищется как у остальных движков: `BLACKFOX_ENGINE_BFMOE`, затем `%LOCALAPPDATA%\BlackFox\runtimes\bfmoe*\bfmoe.exe`.
  Закреплённых сборок для установки кнопкой пока нет (нет канала выпуска и sha256).
- `inference_adapters.py`: `BfmoeAdapter` (наследник OpenAI-совместимого) и его определение по `/health`
  до проверки llama.cpp; `inspect_model` берёт контекст и размещение из `/bfmoe/v1/status`.
- Тесты: `tests/test_model_engines.py` (команда, умолчания, отказ на чужие параметры),
  `tests/test_inference_adapters.py` (определение и размещение).
- `node_agent.py` подписывается при выпуске: после слияния ветки нужна обычная процедура подписи.

Ещё не сделано (следующий шаг): `kind` при активации runtime (`hub_parts/23_devenv.py:517` ставит
`llamacpp` всем движкам), пресеты моделей с движком bfmoe, отображение размещения в интерфейсе.

## Кластер bfmoe и Hub

Кластер уже работает в Link (см. `docs/CLUSTER.md`). Для хаба координатор кластера – обычный
движок bfmoe: тот же `/health`, `/v1/*`, а в `GET /bfmoe/v1/status` поле `placement.stages`
перечисляет участки слоёв, например
`[{"start":0,"end":12,"where":"local"},{"start":12,"end":24,"where":"192.168.1.20:7070 cuda (RTX 3060)"}]`.

Что нужно хабу для управления кластером (следующий этап, в ветке хаба ещё не сделано):

1. **Воркер.** Агент запускает `bfmoe worker <модель> --listen <адрес>:<порт> --key-file <файл>`
   на узле-воркере. Это отдельное действие опасного класса: открывает порт в сеть, поэтому
   только по подписанной команде хаба.
2. **Координатор.** Агент запускает `bfmoe serve … --remote адрес=начало..конец …` с адресами
   воркеров из плана кластера, который хаб хранит у себя. Произвольные адреса из профиля не
   принимать: только узлы, зарегистрированные в хабе.
3. **Ключ.** Хаб создаёт ключ кластера (`bfmoe key` или свой генератор, ≥32 байт) и передаёт
   агентам по подписанному каналу. Агент пишет его в файл с правами только для себя
   и передаёт `--key-file`. В командной строке и логах ключа быть не должно.
4. **Модель.** На всех узлах один и тот же GGUF; несовпадение видно сразу: воркер отказывает
   с сообщением «отпечаток не совпал».

## Требования к облачной сессии Rust-хаба

Код Rust-хаба здесь не менялся. Агент остаётся на Python (`MIGRATION_PLAN.md`), поэтому запуск bfmoe
Rust-хаб получает через тот же `node_agent.py` — достаточно научить хаб распознавать движок.

1. `bf-hub/src/inference.rs`: вариант `Kind::Bfmoe`; в автоопределении сначала `/props` (у llama.cpp
   есть `build_info`, у bfmoe этого пути нет — 404), затем `GET /health` → `engine == "bfmoe"`, затем
   `/api/v0/models`. Так сделано и в Python-хабе: определение идёт в фоне во время первого чата, и
   llama.cpp не должен ждать лишнего обращения. Пути чата и моделей — OpenAI; контекст и размещение —
   из `/bfmoe/v1/status`.
2. `bf-hub/src/llm.rs`: `timings` bfmoe совпадают по именам с llama-server, отдельная обработка не нужна.
3. `bf-hub/src/admin_models.rs`: `owned_by == "bfmoe"` → движок bfmoe, не llama.cpp.
4. `bf-hub/src/models_console.rs`: при активации runtime записывать фактический движок, а не `llamacpp`
   для всех; передавать профиль с `engine: "bfmoe"`, `bfmoe_device`, `bfmoe_gpu_experts` агенту как есть.
5. `bf-proto`: при желании — типы `BfmoeCapabilities`/`BfmoeStatus` с serde; входные параметры
   с `deny_unknown_fields`, ответы — с допуском новых полей той же версии.
6. Общие JSON-фикстуры контракта (ответы `/health`, `/v1/models`, `/bfmoe/v1/status`, `timings`)
   использовать в тестах обеих версий хаба.

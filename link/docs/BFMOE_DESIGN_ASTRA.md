# bfmoe — проект единого ядра исполнения

**BlackFox Link · Технический проект для реализации в Rust**  
Крейт `crates/bflink-engine` · 12 декабря 2026 г.

## 1. Главный архитектурный вывод

Я бы строил bfmoe как **компилятор графа нейросети с собственным планировщиком размещения и несколькими исполнителями**.

Главная особенность проекта — CPU, CUDA, оперативная память, SSD и удалённые машины становятся частью одной системы планирования. Архитектура модели при этом ничего не знает о том, где физически выполняются её операции.

```text
                      GGUF
                        │
             ┌──────────▼──────────┐
             │ Model / TensorStore │
             │ Метаданные и веса   │
             └──────────┬──────────┘
                        │
             ┌──────────▼──────────┐
             │ Architecture        │
             │ Описание блоков     │
             └──────────┬──────────┘
                        │
             ┌──────────▼──────────┐
             │ Logical Graph       │
             │ Операции и состояния│
             └──────────┬──────────┘
                        │
  ┌─────────────────────▼──────────────────────┐
  │                Plan Compiler              │
  │                                           │
  │ Проверка форм, объединение операций,      │
  │ размещение весов, выбор ядер, память,     │
  │ сетевые границы и зависимости             │
  └─────────────────────┬──────────────────────┘
                        │
             ┌──────────▼──────────┐
             │ Execution Plan      │
             │ Decode / Prefill    │
             └──────────┬──────────┘
                        │
  ┌─────────────────────▼──────────────────────┐
  │                   Runtime                 │
  │ Очереди, события, сессии, KV, микропачки  │
  └──────┬────────────┬────────────┬───────────┘
         │            │            │
   ┌─────▼─────┐ ┌────▼─────┐ ┌────▼───────────┐
   │ CPU AVX2  │ │ CUDA PTX │ │ Remote Worker  │
   │ Ryzen     │ │ RTX 3060 │ │ LAN / Wi-Fi    │
   └─────┬─────┘ └────┬─────┘ └────┬───────────┘
         │            │            │
   ┌─────▼────────────▼─────┐ ┌────▼───────────┐
   │ VRAM ↔ RAM ↔ NVMe      │ │ Своя память    │
   │ Weight Residency       │ │ и исполнители  │
   └────────────────────────┘ └────────────────┘
```

Я рекомендую сохранить собственные вычислительные ядра, GGUF-загрузчик, пул потоков, проверку через llama.cpp и существующий CUDA Driver API. Переписывать всё с нуля нет оснований.

### Что я считаю приоритетным

| Приоритет | Изменение | Ожидаемый результат |
|---|---|---|
| P0 | Проверить новый MXFP4 и исправить численные ошибки | Достоверная база для дальнейшей оптимизации |
| P0 | Ввести единое представление модели и плана | Устранить два независимых forward |
| P0 | Включить устройства, сетевые границы и удалённые состояния в план | Кластер становится частью ядра |
| P1 | GPU router, top-k и пакетное исполнение экспертов | Устранить сотни мелких запусков |
| P1 | Асинхронные очереди CPU/CUDA и частичное размещение экспертов | Реальное перекрытие вычислений |
| P1 | Плиточные ядра и CUDA Graphs | Сократить отставание от llama.cpp |
| P1 | Исполнение непрерывных диапазонов слоёв на удалённом узле | Первый практически полезный кластер |
| P2 | Раздельные сессии, страничный KV-кэш, continuous batching | Масштабирование запросов и промптов |
| P2 | Управляемый кэш VRAM → RAM → NVMe | Запуск моделей крупнее доступной памяти |
| P3 | MLA, рекуррентные блоки, Metal, мультимодальность | Расширение архитектурного охвата |

**Важный вывод по текущим 9,1 ток/с.** Сам результат пока не доказывает неэффективность гибридного инференса. В имеющемся коде одновременно присутствуют неоптимальное исполнение MXFP4, последовательный запуск экспертов, возврат маршрутизации на CPU и отсутствие перекрытия вычислений.

### Статус исследования

Я прочитал код предоставленной копии, включая незакоммиченные изменения, `RUST_REWRITE_PLAN.md`, `MISTRAL_REPORT.md`, тесты, соседние крейты и внешние исходники через веб-поиск.

Файлы не изменял. Сборки, тесты, программы, серверы и модели не запускал. MCP и коннекторы не использовал.

Далее используются три категории утверждений.

- **Проверено** — непосредственно видно в исходниках или официальной документации.
- **Расчёт** — следует из размеров тензоров, количества операций и пропускной способности.
- **Гипотеза** — инженерная оценка, которую предстоит подтвердить профилированием.

---

# 2. Что действительно делают другие движки

## 2.1. llama.cpp и ggml

### Представление архитектуры

В актуальном коде llama.cpp имена архитектур и тензоров вынесены в общий слой описания. Конкретные модели определяют загрузку параметров, тензоров и построение вычислительного графа.

Проверенные исходники:

- [llama-arch.cpp — архитектуры и имена](https://github.com/ggml-org/llama.cpp/blob/master/src/llama-arch.cpp)
- [qwen3.cpp — построение плотной Qwen3](https://github.com/ggml-org/llama.cpp/blob/master/src/models/qwen3.cpp)
- [qwen3moe.cpp — построение MoE](https://github.com/ggml-org/llama.cpp/blob/master/src/models/qwen3moe.cpp)
- [openai-moe.cpp — gpt-oss](https://github.com/ggml-org/llama.cpp/blob/master/src/models/openai-moe.cpp)
- [llama-graph.cpp — общие операции построения графа](https://github.com/ggml-org/llama.cpp/blob/master/src/llama-graph.cpp)

`gpt-oss` внутри llama.cpp имеет идентификатор `LLM_ARCH_OPENAI_MOE`.

Например, Qwen3 при построении графа вызывает общие функции нормализации, QKV-проекций, RoPE, внимания и FFN. Qwen3MoE использует тот же набор строительных блоков, заменяя плотный FFN на `build_moe_ffn`.

**Что переносим.** Общий набор операций, программные построители архитектур и таблицы метаданных. Для bfmoe я дополнительно предлагаю промежуточное типизированное описание блоков, позволяющее повторно использовать один построитель для нескольких семейств.

### Backend scheduler

В [ggml-backend.cpp](https://github.com/ggml-org/llama.cpp/blob/master/ggml/src/ggml-backend.cpp) существует отдельный планировщик, который:

1. Учитывает размещение уже существующих буферов.
2. Проверяет поддержку операций конкретными backend.
3. Распространяет назначения по графу.
4. Делит граф на подграфы.
5. Подготавливает межустройственные копирования.
6. Исполняет подграфы с использованием событий и асинхронных вызовов.

Ключевые функции — `ggml_backend_sched_split_graph`, `ggml_backend_graph_compute_async` и связанные механизмы событий.

Это правильная основа для bfmoe. Но наш планировщик должен дополнительно учитывать сетевую задержку и стоимость перехода между машинами. Два устройства с одинаковой свободной памятью могут иметь совершенно разную полезность для конкретного запроса.

### `--n-cpu-moe`, `-ot` и новый MoE-кэш

Проверил непосредственно [common/arg.cpp версии b13159](https://github.com/ggml-org/llama.cpp/blob/b13159/common/arg.cpp#L2633-L2675).

| Параметр | Реальное назначение |
|---|---|
| `--cpu-moe` | Оставляет веса экспертов на CPU |
| `--n-cpu-moe N` | Оставляет экспертов первых N слоёв на CPU |
| `-ot` | Меняет тип буфера по шаблону имени тензора |
| `--moe-cache-mib` | Выделяет GPU-кэш для экспертов, размещённых на CPU |
| `--moe-cache-cpu-share` | Определяет долю промахов заполненного кэша, которые вычисляются на CPU |

Последние два параметра особенно важны для bfmoe. Они подтверждают целесообразность сочетания вычислений на CPU и динамического кэширования экспертов в VRAM.

Предлагаю использовать эту схему как внешний эталон для E0 и E4.

### Пакетные операции MoE

В llama.cpp есть специализированные индексированные матричные операции `ggml_mul_mat_id` и `ggml_mul_mat_id_ext`. CUDA выбирает разные реализации в зависимости от формата, формы матрицы и размера пачки.

См. [ggml-cuda.cu, реализация mul_mat_id](https://github.com/ggml-org/llama.cpp/blob/master/ggml/src/ggml-cuda/ggml-cuda.cu#L2111-L2225).

Важное наблюдение — даже llama.cpp имеет резервные пути исполнения, требующие синхронизации. Следовательно, само наличие операции MoE ещё не гарантирует быстрый путь для каждого формата.

### Repack

В [ggml-cpu/repack.cpp](https://github.com/ggml-org/llama.cpp/blob/master/ggml/src/ggml-cpu/repack.cpp) буфер переупаковки выбирает подходящую реализацию под тензор и при загрузке преобразует физическое расположение весов.

Переносим принцип разделения:

```text
Формат файла       Q8_0 / MXFP4 / Q4_K
                         ↓
Логический тензор  [rows, cols]
                         ↓
Формат исполнения  AVX2 panel / CUDA tile / Metal layout
```

Один и тот же GGUF может иметь несколько физических представлений, оптимизированных под разные устройства.

### RPC

Проверил [ggml-rpc.cpp версии b13159](https://github.com/ggml-org/llama.cpp/blob/b13159/ggml/src/ggml-rpc/ggml-rpc.cpp) и [актуальную реализацию RPC](https://github.com/ggml-org/llama.cpp/blob/master/ggml/src/ggml-rpc/ggml-rpc.cpp).

RPC оперирует удалёнными буферами, передачей тензоров и сериализованными графами. В коде существуют команды `SET_TENSOR`, `SET_TENSOR_HASH`, `GRAPH_COMPUTE`.

Это более низкоуровневая абстракция, чем я предлагаю для BlackFox Link.

Для bfmoe разумнее передавать уже определённую операцию уровня диапазона слоёв или группы экспертов. Тогда удалённый работник самостоятельно выбирает подходящий способ исполнения, хранит KV и переупаковывает веса.

---

## 2.2. KTransformers

Это наиболее близкий проект к задаче сочетания CPU и GPU в bfmoe.

Проверенные материалы:

- [Описание механизма внедрения операторов](https://github.com/kvcache-ai/ktransformers/blob/main/doc/en/deepseek-v2-injection.md)
- [Фабрика экспертов KT-Kernel](https://github.com/kvcache-ai/ktransformers/blob/main/kt-kernel/python/experts.py)
- [Базовая реализация CPU MoE](https://github.com/kvcache-ai/ktransformers/blob/main/kt-kernel/python/experts_base.py)

В KTransformers присутствуют:

- замена отдельных операторов модели специализированными реализациями;
- различающиеся стратегии prefill и decode;
- маска экспертов, размещённых на GPU;
- отдельная отправка задания CPU и ожидание результата;
- взаимодействие с CUDA stream;
- подготовленные буферы передачи;
- вычислительный пул CPU.

В актуальном `experts_base.py` особенно полезно изучить `submit_forward`, `sync_forward` и реализацию подготовки CPU-буферов.

### Что взять в bfmoe

```text
Router
   │
   ├── GPU experts ──────────────┐
   │                             │
   └── CPU experts ──────────────┤
                                 ▼
                           Weighted merge
```

CPU получает свою часть задания после маршрутизации. GPU в это же время выполняет свою часть.

Такое перекрытие возможно, если выбранные эксперты одного слоя распределены между исполнителями. При текущем размещении целого слоя экспертов только на CPU соответствующая возможность почти отсутствует.

**Не нужно переносить привязку к серверным процессорам с AMX.** Для Ryzen 5 5600X важны AVX2, FMA, эффективная раскладка весов и использование шести физических ядер.

---

## 2.3. vLLM

Проверенные исходники:

- [Реестр моделей](https://github.com/vllm-project/vllm/blob/main/vllm/model_executor/models/registry.py)
- [Планировщик запросов](https://github.com/vllm-project/vllm/blob/main/vllm/v1/core/sched/scheduler.py)
- [Менеджер KV-кэша](https://github.com/vllm-project/vllm/blob/main/vllm/v1/core/kv_cache_manager.py)
- [Fused MoE](https://github.com/vllm-project/vllm/blob/main/vllm/model_executor/layers/fused_moe/fused_moe.py)

У vLLM необходимо заимствовать три механизма.

### 1. Планирование по бюджету токенов

Планировщик определяет, сколько новых токенов можно исполнить в текущей итерации, учитывая активные запросы и доступную память.

Это позволяет совмещать короткие шаги генерации с частями длинных промптов.

### 2. Управление KV блоками

KV выделяется частями. Сессии могут использовать разное количество блоков, освобождать их и повторно использовать подходящие префиксы.

Для bfmoe это одновременно решает проблемы VRAM, нескольких диалогов и распределённого размещения.

### 3. Группировка назначений экспертов

В `fused_moe.py` предусмотрены разные пути исполнения, включая выравнивание задач по блокам, сортировку назначений и специализированные ядра.

Для маленького decode-пакета полная сортировка может оказаться дороже непосредственного исполнения. В bfmoe нужны два пути:

- прямой индексированный decode;
- группировка для prefill и больших пачек.

Целиком переносить инфраструктуру vLLM, Ray и NCCL для домашнего Windows-кластера я не рекомендую.

---

## 2.4. ExLlamaV2 и ExLlamaV3

Проверенные исходники:

- [ExLlamaV2 — MoE MLP](https://github.com/turboderp-org/exllamav2/blob/master/exllamav2/moe_mlp.py)
- [ExLlamaV3 — BlockSparseMLP](https://github.com/turboderp-org/exllamav3/blob/master/exllamav3/modules/block_sparse_mlp.py)
- [ExLlamaV3 — параметры оптимизации MoE](https://github.com/turboderp-org/exllamav3/blob/master/doc/env_vars.md)

У ExLlamaV2 хорошо видна идея заранее рассчитанного рабочего пространства и специализированного быстрого пути для небольших пачек.

Актуальный ExLlamaV3 ещё интереснее. В нём присутствуют:

- специализированные режимы для decode;
- объединённое исполнение групп экспертов;
- разные размеры плиток;
- отдельные временные буферы;
- детерминированная аккумуляция через слоты и последующее объединение;
- механизмы потоковой загрузки экспертов;
- резервные варианты для неподдерживаемых конфигураций.

Важная оговорка — в проверенном коде ExLlamaV3 некоторые быстрые квантизованные пути ограничены при наличии индивидуальных bias экспертов. Для gpt-oss bfmoe должен поддержать их сразу.

**Вывод:** для разработки собственных PTX-ядер ExLlamaV3 стоит изучать наравне с CUDA-частью llama.cpp.

---

## 2.5. Petals

Для кластерной части полезен [исходный код распределённой сессии Petals](https://github.com/bigscience-workshop/petals/blob/main/src/petals/client/inference_session.py).

В нём видны диапазоны блоков, удалённые сессии, продвижение позиции, повторные попытки и восстановление маршрута после ошибки.

Именно эту модель распределённых состояний стоит использовать как ориентир для BlackFox Link. Публичная сеть независимых участников и децентрализованный поиск узлов bfmoe сейчас не требуются.

---

## 2.6. Итоговая таблица заимствований

| Решение | Источник | Когда | Причина |
|---|---|---|---|
| Архитектурные построители графа | llama.cpp | Сейчас | Устраняют дублирование forward |
| Планировщик backend | ggml | Сейчас | Единая система устройств |
| Repack при загрузке | ggml | Сейчас | Специализация под CPU и CUDA |
| Индексированная математика MoE | ggml, vLLM | Сейчас | Меньше запусков ядер |
| Раздельные prefill/decode | KTransformers, ExLlama | Сейчас | Разные требования к вычислениям |
| Маски размещения экспертов | KTransformers | Сейчас | Настоящий гибрид |
| Асинхронные CPU-задания | KTransformers | Сейчас | Перекрытие CPU/GPU |
| Предвыделенный scratch | ExLlama | Сейчас | Устранение выделений в горячем пути |
| GPU-кэш CPU-экспертов | llama.cpp | После статического гибрида | Поддержка крупных моделей |
| Плиточное групповое MoE | ExLlamaV3, vLLM | Сейчас | Особенно важно для промпта |
| Блочный KV | vLLM | Интерфейс сейчас, реализация следующим этапом | Память и несколько сессий |
| Continuous batching | vLLM | После общего Runtime | Пропускная способность |
| Распределённые диапазоны блоков | Petals | Сейчас | Основа кластера |
| CUDA Graphs | NVIDIA | После стабилизации плана | Снижение накладных расходов |
| Полноценный tensor parallel по Wi-Fi | Серверные движки | Не брать для домашнего режима | Слишком частые обмены |
| Зависимость от Python/PyTorch | KTransformers, vLLM | Не брать | Противоречит самостоятельному Rust-runtime |
| Собственный универсальный язык моделей | Предложение проекта | Пока не брать | Типизированных Rust-описаний достаточно |

---

# 3. Архитектура единого ядра bfmoe

## 3.1. Три независимых уровня

Предлагаю строго разделить три представления.

### ModelSpec

Содержит математическую структуру модели, её веса, размеры и параметры.

Не содержит CUDA-указателей, потоков CPU, удалённых адресов или KV конкретного диалога.

### LogicalGraph

Содержит операции и зависимости между ними.

Например:

```text
RmsNorm → QKV → QKNorm → RoPE → Attention → Output → Residual
```

Он одинаков для CPU и CUDA.

### ExecutionPlan

Содержит уже выбранные операции, размещение, физические буферы и зависимости исполнения.

Например:

```text
Cuda0.FusedQkv
Cuda0.RopeAndKvWrite
Cuda0.Attention
Cuda0.RouterTopK

Fork
    Cuda0.Experts
    Cpu0.Experts
Join

Cuda0.MergeResidual
```

Именно на этапе компиляции плана появляется специализация под устройство.

**В горячем цикле генерации не должно быть поиска названий архитектур, анализа GGUF, выбора устройства и повторной компиляции графа.**

---

## 3.2. Предлагаемая структура файлов

```text
crates/
├── bflink-engine/
│   └── src/
│       ├── lib.rs
│       ├── model.rs
│       ├── error.rs
│       │
│       ├── arch/
│       │   ├── mod.rs
│       │   ├── spec.rs
│       │   ├── registry.rs
│       │   ├── llama.rs
│       │   ├── qwen.rs
│       │   └── gpt_oss.rs
│       │
│       ├── graph/
│       │   ├── mod.rs
│       │   ├── ir.rs
│       │   ├── builder.rs
│       │   ├── validate.rs
│       │   └── optimize.rs
│       │
│       ├── plan/
│       │   ├── mod.rs
│       │   ├── compiler.rs
│       │   ├── placement.rs
│       │   ├── cost.rs
│       │   ├── schedule.rs
│       │   └── memory.rs
│       │
│       ├── runtime/
│       │   ├── mod.rs
│       │   ├── executor.rs
│       │   ├── session.rs
│       │   ├── batch.rs
│       │   ├── event.rs
│       │   └── stats.rs
│       │
│       ├── backend/
│       │   ├── mod.rs
│       │   ├── cpu.rs
│       │   ├── cuda.rs
│       │   └── remote.rs
│       │
│       ├── memory/
│       │   ├── weights.rs
│       │   ├── layout.rs
│       │   ├── residency.rs
│       │   ├── state.rs
│       │   ├── kv.rs
│       │   ├── arena.rs
│       │   └── storage.rs
│       │
│       ├── moe/
│       │   ├── route.rs
│       │   ├── dispatch.rs
│       │   └── combine.rs
│       │
│       ├── gpu/
│       │   ├── driver.rs
│       │   ├── kernels.rs
│       │   ├── stream.rs
│       │   ├── graphs.rs
│       │   └── ptx/
│       │       ├── quant.rs
│       │       ├── gemv.rs
│       │       ├── gemm.rs
│       │       ├── moe.rs
│       │       └── attention.rs
│       │
│       ├── kernel.rs
│       ├── tensor.rs
│       ├── pool.rs
│       ├── mapped.rs
│       ├── serve.rs
│       └── ...
│
├── bflink-wire/
│   └── src/
│       ├── protocol.rs
│       ├── transport.rs
│       ├── codec.rs
│       └── security.rs
│
└── bflink-worker/
    └── src/
        ├── main.rs
        ├── service.rs
        └── sessions.rs
```

Это целевая структура. Создавать сразу все файлы не требуется. Начать можно с `arch`, `graph`, `plan`, `backend` и `runtime`.

`bflink-wire` должен содержать независимый протокол. `bflink-worker` использует тот же `bflink-engine`, что и локальный процесс.

---

# 4. Описание архитектур данными

## 4.1. Базовые типы Rust

Ниже эскизы интерфейсов для реализации. Они показывают границы ответственности и не являются проверенным компилируемым патчем.

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TensorId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LayerId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StateId(pub u32);

pub struct ModelSpec {
    pub family: String,
    pub embedding: TensorId,
    pub hidden_size: usize,
    pub vocab_size: usize,

    pub layers: Vec<LayerSpec>,
    pub final_norm: NormSpec,
    pub output: TensorId,

    pub context: ContextSpec,
}
```

Описание отдельного слоя:

```rust
pub struct LayerSpec {
    pub id: LayerId,
    pub blocks: Vec<BlockSpec>,
}

pub enum BlockSpec {
    Attention(AttentionSpec),
    DenseFfn(DenseFfnSpec),
    Moe(MoeSpec),

    Recurrent(RecurrentSpec),
    Mla(MlaSpec),

    Residual(ResidualSpec),
    Norm(NormSpec),
}
```

У внимания должны быть собственные параметры на уровне слоя.

```rust
pub struct AttentionSpec {
    pub q: LinearSpec,
    pub k: LinearSpec,
    pub v: LinearSpec,
    pub output: LinearSpec,

    pub q_heads: usize,
    pub kv_heads: usize,

    pub key_dim: usize,
    pub value_dim: usize,

    pub q_norm: Option<NormSpec>,
    pub k_norm: Option<NormSpec>,

    pub position: PositionEncoding,
    pub mask: AttentionMask,

    pub scale: f32,
    pub softcap: Option<f32>,
    pub sinks: Option<TensorId>,

    pub state: StateId,
}

pub enum AttentionMask {
    Causal,
    Sliding { window: usize },
    Bidirectional,
    CrossAttention,
}

pub enum PositionEncoding {
    None,
    Rope(RopeSpec),
    Alibi(AlibiSpec),
    MultiRope(MultiRopeSpec),
}
```

Почему параметры нужны на уровне слоя — современные архитектуры могут иметь разные размеры голов, локальные и глобальные окна, разные коэффициенты позиционного кодирования, разные типы состояния.

Единственного глобального `Config` для этого постепенно становится недостаточно.

### Описание MoE

```rust
pub struct MoeSpec {
    pub router: LinearSpec,

    pub expert_count: usize,
    pub top_k: usize,

    pub routing: RoutingSpec,
    pub experts: ExpertBank,

    pub shared: Vec<DenseFfnSpec>,
    pub activation: Activation,
}

pub struct ExpertBank {
    pub gate: TensorId,
    pub up: TensorId,
    pub down: TensorId,

    pub gate_bias: Option<TensorId>,
    pub up_bias: Option<TensorId>,
    pub down_bias: Option<TensorId>,

    pub input_dim: usize,
    pub intermediate_dim: usize,
    pub experts: usize,
}

pub enum Activation {
    Silu,
    Gelu,
    ReluSquared,

    SwiGlu,

    SwiGluOai {
        alpha: f32,
        limit: f32,
    },
}
```

Рекомендую оставить тензоры экспертов логически трёхмерными.

```text
gate  [expert, intermediate, hidden]
up    [expert, intermediate, hidden]
down  [expert, hidden, intermediate]
```

Сейчас они преобразуются в `Vec<Ffn>`. Это удобно для CPU-цикла, но мешает созданию групповых операций GPU и управлению кэшем.

Для совместимости CPU временно может получать представление конкретного эксперта через `expert_view(e)`.

### Router

Нельзя зашивать в движок один вариант softmax.

```rust
pub enum RouterFunction {
    Softmax,
    Sigmoid,
}

pub struct RoutingSpec {
    pub function: RouterFunction,
    pub normalize_selected: bool,
    pub scaling: f32,

    pub selection_bias: Option<TensorId>,
    pub groups: Option<GroupRouting>,
}
```

Это позволит позднее поддержать семейства с групповым выбором экспертов, shared experts и иной нормализацией.

---

## 4.2. Реестр архитектур

```rust
pub trait Architecture: Send + Sync {
    fn name(&self) -> &'static str;

    fn matches(&self, info: &GgufInfo) -> bool;

    fn describe(
        &self,
        info: &GgufInfo,
        tensors: &TensorCatalog,
    ) -> Result<ModelSpec, EngineError>;

    fn validate(
        &self,
        model: &ModelSpec,
    ) -> Result<(), EngineError>;
}
```

Регистрация:

```rust
registry.register(LlamaFamily);
registry.register(Qwen2Family);
registry.register(Qwen3Family);
registry.register(Qwen3MoeFamily);
registry.register(GptOssFamily);
```

Mixtral уже представлен в GGUF через архитектуру `llama` с экспертами. Это подтверждается `tests/common/mod.rs:58–59`. Отдельное имя `mixtral` в списке GGUF-архитектур необязательно.

### Два уровня описания

1. **Декларативная таблица** для имён тензоров, метаданных и стандартных параметров.
2. **Небольшой Rust-построитель** для структуры нестандартного блока или модели.

Разрабатывать собственный интерпретируемый язык архитектур на первом этапе я бы не стал. Rust уже обеспечивает проверку типов, условия построения и возможность композиции.

---

# 5. Промежуточное представление графа

## 5.1. Операции

```rust
pub struct Graph {
    pub values: Vec<ValueDesc>,
    pub nodes: Vec<Node>,
    pub states: Vec<StateSpec>,
}

pub struct Node {
    pub op: Op,
    pub inputs: Vec<ValueId>,
    pub outputs: Vec<ValueId>,
    pub layer: Option<LayerId>,
}

pub enum Op {
    Embedding(TensorId),

    Norm(NormSpec),
    Linear(LinearSpec),

    Rope(RopeSpec),
    KvWrite(StateId),
    Attention(AttentionOp),

    Add,
    Mul,
    Activation(Activation),

    Route(RoutingSpec),
    ExpertGroup(ExpertOp),
    ExpertCombine(CombineSpec),

    SelectRows,

    RecurrentStep(RecurrentOp),
    MlaAttention(MlaOp),
}
```

Граф должен описывать математические зависимости и изменение состояний.

Для состояний нужен явный порядок чтения и записи. Иначе оптимизатор может ошибочно переставить операцию записи KV относительно внимания.

### Что объединяет компилятор

| Логические операции | Физическая операция |
|---|---|
| Linear Q + K + V | `QkvProjection` |
| Bias + QK norm + RoPE | `QkPrepare` |
| RoPE + запись KV | `RopeKvStore` |
| Attention + softmax + mask | `FusedAttention` |
| Gate + Up | `GateUpProjection` |
| Bias + SwiGLU | `FusedActivation` |
| Router + bias + top-k | `RouterTopK` |
| Все выбранные эксперты | `GroupedExperts` |
| Expert combine + residual | `CombineResidual` |
| Residual + RMSNorm | `ResidualNorm` |

Объединение разрешается, только если backend поддерживает точную семантику соответствующих операций.

Например, `SwiGluOai` нельзя заменить обычной SiLU только потому, что для неё существует более быстрое ядро.

---

# 6. Как выглядят планы трёх основных архитектур

## 6.1. Qwen3

```text
Embedding

Для каждого слоя:

    x ─────────────────────────────────────┐
    │                                      │
    RMSNorm                                │
    │                                      │
    QKV Projection                         │
    │                                      │
    Q/K Head RMSNorm                       │
    │                                      │
    RoPE                                   │
    │                                      │
    KV Write                               │
    │                                      │
    Causal GQA Attention                   │
    │                                      │
    Output Projection                      │
    │                                      │
    Add ◄──────────────────────────────────┘
    │
    ├──────────────────────────────────────┐
    RMSNorm                                │
    │                                      │
    Gate + Up Projection                   │
    │                                      │
    SwiGLU                                 │
    │                                      │
    Down Projection                        │
    │                                      │
    Add ◄──────────────────────────────────┘

Select output rows
Final RMSNorm
LM Head
```

Здесь можно объединить несколько соседних операций, особенно при генерации одного токена.

Дополнительная оптимизация из [реализации Qwen3 в llama.cpp](https://github.com/ggml-org/llama.cpp/blob/master/src/models/qwen3.cpp#L108-L125) — на последнем слое после внимания выбрать только нужные выходные строки перед FFN, если остальные строки больше нигде не используются.

---

## 6.2. Qwen3MoE

Внимание сохраняется. Меняется FFN-часть.

```text
RMSNorm
    │
Router Projection
    │
Top-K + Normalize
    │
Expert Dispatch
    │
    ├── Grouped Gate/Up
    ├── SwiGLU
    └── Grouped Down
    │
Weighted Combine
    │
Residual
```

Для Qwen3-30B-A3B официальная конфигурация содержит 48 слоёв, 128 экспертов, восемь активных экспертов, hidden size 2048 и expert intermediate size 768.

Источник — [официальный config.json Qwen3-30B-A3B](https://huggingface.co/Qwen/Qwen3-30B-A3B/blob/main/config.json).

При большом промпте выгодно группировать токены по экспертам. При decode восьми выбранным экспертам можно назначить общий GPU-grid.

---

## 6.3. gpt-oss-20b

Официальная [конфигурация gpt-oss-20b](https://huggingface.co/openai/gpt-oss-20b/blob/main/config.json) задаёт следующие параметры.

| Параметр | Значение |
|---|---:|
| Слоёв | 24 |
| Hidden size | 2880 |
| Attention heads | 64 |
| KV heads | 8 |
| Head dimension | 64 |
| Экспертов на слой | 32 |
| Активных экспертов | 4 |
| Размер FFN эксперта | 2880 |
| Sliding window | 128 |
| Словарь исходной модели | 201 088 |

Фактические размеры конкретного GGUF нужно брать из его метаданных и тензоров.

```text
Embedding

Для слоя i:

    RMSNorm
    QKV + Bias
    YaRN RoPE
    KV Write

    Attention
        mask = sliding(128), если слой локальный
        mask = causal, если слой глобальный
        sinks = attn_sinks

    Output Projection + Bias
    Residual
    Post Attention RMSNorm

    Router + Bias
    Top-4
    Expert Dispatch

    Grouped Gate + Up + Bias
    SwiGLU-OAI
    Grouped Down + Bias

    Weighted Combine
    Residual

Final RMSNorm
LM Head
```

Для `SwiGLU-OAI` сохранить текущую семантику:

\[
g=\min(g,7)
\]

\[
u=\operatorname{clamp}(u,-7,7)
\]

\[
y=g\cdot \sigma(1.702g)\cdot(u+1)
\]

Внимание со стоками требует дополнительного элемента в знаменателе softmax, у которого отсутствует соответствующий value-вектор.

Для этой архитектуры нельзя считать bias и sinks необязательными деталями оптимизации.

---

# 7. Backend, устройства и исполнение

## 7.1. Устройство

С первого дня идентификатор должен включать и машину, и локальное устройство.

```rust
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct DeviceId {
    pub node: NodeId,
    pub local: u16,
}

pub enum ComputeKind {
    Cpu,
    Cuda,
    Metal,
    Vulkan,
}

pub enum MemoryKind {
    Vram,
    HostRam,
    Unified,
    Nvme,
}

pub struct DeviceProfile {
    pub id: DeviceId,
    pub kind: ComputeKind,

    pub compute_caps: ComputeCaps,
    pub memory: Vec<MemoryDomain>,

    pub supported_ops: OpCapabilities,
    pub supported_types: Vec<WeightType>,

    pub performance: PerformanceTable,
}
```

Удалённая CUDA остаётся CUDA с другим `node`. Это позволяет планировщику сравнивать её с локальной CUDA и CPU через общую модель стоимости.

### Физическая память

```rust
pub struct MemoryDomain {
    pub id: MemoryId,
    pub kind: MemoryKind,

    pub capacity: u64,
    pub available: u64,
    pub reserved: u64,

    pub read_gbps: f32,
    pub write_gbps: f32,

    pub shared_with: Vec<DeviceId>,
}
```

Поле общей памяти принципиально важно для Apple Silicon. Нельзя независимо суммировать доступную RAM и память Metal, если они используют общий физический пул.

NVMe входит в модель памяти, но сам по себе не является вычислительным backend.

---

## 7.2. Интерфейс исполнителя

```rust
pub trait Backend: Send + Sync {
    fn device(&self) -> &DeviceProfile;

    fn supports(
        &self,
        op: &PhysicalOp,
        shape: &Shape,
        layout: &WeightLayout,
    ) -> bool;

    fn prepare(
        &self,
        plan: &DevicePlan,
        weights: &WeightStore,
    ) -> Result<PreparedPlan, EngineError>;

    fn submit(
        &self,
        command: &Command,
        frame: &ExecutionFrame,
        dependencies: &[EventId],
    ) -> Result<EventId, EngineError>;

    fn poll(
        &self,
        event: EventId,
    ) -> Result<EventStatus, EngineError>;

    fn wait(
        &self,
        event: EventId,
    ) -> Result<(), EngineError>;
}
```

На уровне общего интерфейса применимы trait-объекты. Внутри подготовленного GPU-плана лучше хранить уже разрешённые дескрипторы ядер и параметры.

Не стоит платить за динамическую диспетчеризацию каждого скалярного действия или каждого блока кванта.

### Основные команды

```rust
pub enum Command {
    Compute {
        device: DeviceId,
        op: PhysicalOp,
    },

    Copy {
        source: BufferId,
        destination: BufferId,
        bytes: u64,
    },

    RunStage {
        worker: NodeId,
        stage: StageId,
    },

    DispatchExperts {
        layer: LayerId,
        policy: ExpertPolicyId,
    },

    Join {
        inputs: Vec<EventId>,
    },
}
```

Удалённый backend получает команду `RunStage`, которая исполняет целый локально подготовленный подграф.

Отправлять каждую RMSNorm или матричную операцию отдельным сетевым сообщением нельзя.

---

## 7.3. Исполняемый план

```rust
pub struct ExecutionPlan {
    pub model_id: ModelId,
    pub revision: u64,

    pub placement: Placement,
    pub decode: PreparedGraph,
    pub prefill: Vec<PreparedGraph>,

    pub buffers: BufferPlan,
    pub states: StatePlan,

    pub stages: Vec<StagePlan>,
    pub expert_policies: Vec<ExpertPolicy>,
}
```

Я бы компилировал отдельные варианты для размеров пачек:

```text
Decode     1, 2, 4, 8
Prefill    16, 32, 64, 128
```

Это стартовый набор для измерений. Реальные размеры выбираются по результатам профилирования.

План фиксирует топологию, буферы и допустимые способы исполнения. Динамические данные — позиции, токены, результаты top-k, решения кэша и номера активных сессий — передаются через `ExecutionFrame`.

Так сохраняется возможность CUDA Graphs без замораживания маршрутизации MoE.

---

# 8. Сессии, KV-кэш и пачки

## 8.1. Владение данными

Сейчас `Session` одновременно владеет CPU-кэшем, пулом потоков и объектом `Gpu`, а `Gpu` содержит веса, KV и scratch.

При создании нескольких GPU-сессий такая структура приведёт к повторной загрузке модели.

Предлагаю следующее разделение.

```rust
pub struct Engine {
    pub model: Arc<Model>,
    pub plan: Arc<ExecutionPlan>,
    pub runtime: Arc<Runtime>,
}

pub struct Session {
    pub id: SessionId,
    pub position: usize,
    pub state: SessionState,
    pub history: Vec<u32>,
}

pub struct Runtime {
    pub devices: DeviceRegistry,
    pub weights: WeightStore,
    pub states: StateManager,
    pub scheduler: Scheduler,
    pub cpu_pool: Pool,
}
```

| Объект | Владелец |
|---|---|
| GGUF и каталог тензоров | Model |
| Загруженные веса CUDA | Runtime / WeightStore |
| Переупакованные CPU-веса | WeightStore |
| Скомпилированный PTX | CUDA backend |
| KV конкретного диалога | Session через StateManager |
| Состояния рекуррентных блоков | Session через StateManager |
| Scratch | Исполняемая пачка / очередь |
| Пул потоков | Runtime |
| Статистика | Runtime и Session |

## 8.2. Универсальное состояние

```rust
pub enum StateSpec {
    FullKv {
        kv_heads: usize,
        key_dim: usize,
        value_dim: usize,
    },

    SlidingKv {
        window: usize,
        kv_heads: usize,
        key_dim: usize,
        value_dim: usize,
    },

    Recurrent {
        shape: Shape,
        dtype: DType,
    },

    LatentKv {
        rank: usize,
        rope_dim: usize,
    },
}
```

Так расширение на Mamba, Gated DeltaNet или MLA потребует новых операций и типов состояния, сохраняя общую инфраструктуру.

## 8.3. Память KV для gpt-oss

Текущий CUDA-кэш использует F32.

На одну позицию:

\[
2 \times 24 \times 8 \times 64 \times 4
=98\,304\ \text{байта}
\]

| Контекст | Текущий F32 | F16 | F16 с ограниченным KV локальных слоёв |
|---|---:|---:|---:|
| 2 048 | 192 MiB | 96 MiB | 51 MiB |
| 4 096 | 384 MiB | 192 MiB | 99 MiB |
| 8 192 | 768 MiB | 384 MiB | 195 MiB |
| 32 768 | 3 072 MiB | 1 536 MiB | 771 MiB |

Последний столбец предполагает 12 глобальных слоёв и 12 слоёв с окном 128.

**При контексте 8192 можно теоретически освободить около 573 MiB VRAM относительно текущей реализации.**

Этого достаточно примерно для ещё одного полного слоя MXFP4-экспертов gpt-oss-20b, если остальные ограничения памяти позволяют.

Переход на F16 требует отдельной численной проверки.

### Важная проблема кольцевого KV

При prefill нельзя просто записать всю пачку в кольцо длиной 128 и после этого запустить внимание. Поздние токены могут затереть значения, необходимые ранним токенам этой же пачки.

Решения:

- дополнительный временный участок на размер микропачки;
- обработка окна по плиткам с корректным порядком записи;
- постраничное отображение абсолютных позиций.

Для `truncate` также необходима политика восстановления. После вытеснения старых позиций глубокий откат требует контрольной точки либо повторного вычисления нужного префикса.

---

## 8.4. Пачки

```rust
pub struct Batch {
    pub tokens: Vec<u32>,
    pub positions: Vec<u32>,
    pub sequences: Vec<SessionId>,

    pub state_slots: Vec<StateSlot>,
    pub output_rows: Vec<u32>,

    pub mode: BatchMode,
}

pub enum BatchMode {
    Decode,
    Prefill,
    Mixed,
}
```

Необходимо различать:

- пачку токенов одного промпта;
- пачку токенов нескольких независимых диалогов;
- пачку назначений экспертов.

Если одновременно обрабатываются восемь диалогов gpt-oss, один шаг создаёт 32 назначения экспертов на слой.

Именно такая пачка позволяет значительно лучше использовать GPU и сетевые соединения.

---

# 9. Почему текущая реализация медленная

## 9.1. GPT-OSS-20B — объём вычислений

Для каждого эксперта выполняются три линейные проекции.

\[
3\times2880\times2880
=24\,883\,200\ MAC
\]

На слой с четырьмя экспертами:

\[
99\,532\,800\ MAC
\]

На всю модель:

\[
24\times99\,532\,800
=2.389\ GMAC
\]

Остальные основные операции:

| Операция | MAC на токен |
|---|---:|
| Все активные эксперты | 2,389 млрд |
| Q, K, V и O всех слоёв | 0,637 млрд |
| Router всех слоёв | 0,0022 млрд |
| LM Head | 0,579 млрд |
| **Итого без контекстного внимания** | **3,607 млрд** |

Один MAC обычно учитывается как две операции с плавающей точкой. Получается около 7,2 GFLOP на токен без учёта самой математики внимания, нормализаций и декодирования квантов.

При заполнении контекста 4096 дополнительные вычисления QK и объединения V составляют примерно 0,415 GMAC на токен с учётом локальных окон.

### Объём весов MXFP4

Один блок MXFP4 хранит 32 веса в 17 байтах.

Один эксперт:

\[
24\,883\,200\times\frac{17}{32}
=13\,219\,200\ \text{байт}
\]

| Объект | Размер |
|---|---:|
| Один эксперт | 13,22 МБ |
| Все 32 эксперта слоя | 423,01 МБ |
| Эксперты всех 24 слоёв | 10,15 ГБ |
| Активные эксперты на токен | 1,269 ГБ |
| Активные эксперты двух CPU-слоёв | 105,75 МБ |

Если предположить Q8_0 для основных проекций внимания и LM Head, они добавят ещё около 1,29 ГБ чтения весов за токен.

Приблизительное суммарное чтение составляет **2,56–2,60 ГБ на токен**, исключая дополнительный трафик KV и промежуточных результатов.

---

## 9.2. Физический предел RTX 3060

NVIDIA указывает для RTX 3060 12 ГБ пропускную способность памяти 360 ГБ/с. [Официальные характеристики NVIDIA](https://www.nvidia.com/en-us/geforce/news/game-on-you-asked-we-answered-qa/).

Идеальный предел для полностью размещённой gpt-oss-20b:

\[
\frac{360}{2.56}\approx141\ ток/с
\]

Это предел по чтению весов при идеальном использовании пропускной способности. Он не учитывает декодирование форматов, инструкции вычислений, KV, синхронизации и частичное размещение на CPU.

| Эффективное чтение весов | Предел по весам |
|---:|---:|
| 40 ГБ/с | 15,6 ток/с |
| 80 ГБ/с | 31,3 ток/с |
| 120 ГБ/с | 46,9 ток/с |
| 180 ГБ/с | 70,3 ток/с |
| 240 ГБ/с | 93,8 ток/с |
| 360 ГБ/с | 140,6 ток/с |

При текущих 9,1 ток/с один токен занимает около 109,9 мс.

Грубая эквивалентная пропускная способность по активным весам составляет лишь 23–24 ГБ/с для всей гибридной системы.

Это сигнал большого запаса оптимизации, но не измерение пропускной способности непосредственно GPU.

---

## 9.3. Цена текущего исполнения MoE на CUDA

Основные места:

- `gpu/mod.rs:492–545`
- `gpu/mod.rs:633–650`
- `gpu/driver.rs:218–240`

На каждом MoE-слое происходит следующее.

```text
GPU router
    ↓
Синхронное скачивание scores
    ↓
CPU softmax + полная сортировка
    ↓
Для каждого выбранного эксперта:
    загрузка индексов
    загрузка коэффициентов
    gather
    gate
    up
    swiglu_oai
    down
    scatter_add
    ↓
Residual add
```

Для четырёх экспертов одного токена получается шесть запусков вычислительных ядер на эксперта.

\[
4\times6=24
\]

На 22 GPU-слоях:

\[
22\times24=528
\]

Только экспертная часть даёт **528 запусков GPU-ядер на токен** без учёта остальных операций.

Дополнительно:

- 24 скачивания результатов router;
- до 176 небольших загрузок индексов и весов маршрутизации;
- два дополнительных скачивания активаций для CPU;
- два возврата результатов CPU;
- загрузка embedding и RoPE;
- скачивание логитов.

С учётом внимания, нормализаций и остальных действий получается порядка 850–900 запусков на токен для обычной конфигурации gpt-oss с bias, без учёта отдельных операций очистки памяти.

Если использовать приведённые в проекте 7–8 мкс накладных расходов на небольшой запуск:

\[
890\times7.5\ \mu s\approx6.7\ мс
\]

Сами запуски объясняют только часть наблюдаемой задержки 109,9 мс.

**Оставшееся время необходимо профилировать.** Наиболее вероятны медленная распаковка MXFP4, ожидание результатов копирования, организация экспертных операций и возможное давление на VRAM.

---

## 9.4. Почему промпт отстаёт ещё сильнее

Для Qwen3-0.6B [официальная конфигурация](https://huggingface.co/Qwen/Qwen3-0.6B/blob/main/config.json) содержит 28 слоёв, hidden size 1024 и intermediate size 3072.

Приблизительно:

- 440,4 млн MAC на токен для основных слоёв;
- 155,6 млн MAC для LM Head;
- 596 млн MAC для обычного decode.

При Q8_0 это около 633 МБ активных весов.

| Режим | Время |
|---|---:|
| bfmoe CUDA 190 ток/с | 5,26 мс/токен |
| llama.cpp CUDA 314 ток/с | 3,18 мс/токен |
| Разница | 2,08 мс |

В текущем GPU-коде для Qwen3 действительно получается около 14 ядер на слой.

\[
28\times14=392
\]

Это масштаб, при котором объединение операций и CUDA Graphs уже могут дать существенный выигрыш.

Для промпта 64 токена:

| Реализация | Время пачки |
|---|---:|
| bfmoe 780 ток/с | 82,1 мс |
| llama.cpp 7000 ток/с | 9,14 мс |

На таком размере пачки основные слои выполняют около 28,2 GMAC. Текущий end-to-end результат соответствует примерно 345 GMAC/с, эталон — примерно 3,1 TMAC/с.

В плане проекта указан отдельный результат профилирования матричных ядер около 220 GMAC/с. Эти цифры относятся к разным методикам подсчёта, их нужно согласовать при следующем измерении.

Основная проблема prefill — недостаточное повторное использование матрицы весов и входных данных.

---

# 10. Как ускорить CUDA

## 10.1. Разделить GEMV и GEMM

Нужны как минимум три класса ядер.

| Режим | Ядро | Главная цель |
|---|---|---|
| Один токен | GEMV | Пропускная способность памяти |
| 2–8 токенов | Small GEMM | Повторное использование весов |
| 16–128 токенов | Tiled GEMM | Высокая вычислительная загрузка |
| MoE decode | Indexed GEMV | Все выбранные эксперты одним grid |
| MoE prefill | Grouped GEMM | Много токенов на эксперта |

Текущий `Q8_WIDE = 4` — полезная промежуточная оптимизация. Она позволяет повторно использовать веса на четырёх токенах, но пока сохраняется работа отдельной варпы над одной строкой матрицы.

---

## 10.2. Плиточные ядра PTX

Для prefill предлагаю начать с вариантов:

```text
Tile M = 32 / 64 выходных строк
Tile N = 8 / 16 токенов
Tile K = 32 / 64 входных элементов
```

Например:

```text
Матрица W [M × K]
Вход X    [K × N]

        X tile
       ┌───────┐
       │       │
       │       │
       └───────┘

W tile ┌───────┐
       │ ACC   │
       │ M × N │
       └───────┘
```

Каждый блок CUDA совместно загружает фрагменты входа, переиспользует их для нескольких строк и накапливает несколько выходных значений в регистрах.

Для плитки `64 × 16 × 32`:

- 2048 весов;
- 512 входных элементов;
- 32 768 MAC;
- до 1024 результатов накопления.

При правильной раскладке входные данные повторно используются для множества строк.

Для Q8 начать с арифметики F32 и уже существующего физического формата. Потом сравнить варианты:

1. Q8 weights × F32 activations.
2. Q8 weights × квантованные activations через `dp4a`.
3. Декодирование блоков в F16 и Tensor Core MMA.
4. INT8 MMA с корректным применением блочных масштабов.

RTX 3060 имеет compute capability 8.6, GTX 1060 — 6.1. [Актуальный список NVIDIA](https://developer.nvidia.com/cuda/gpus) и [старшие поколения CUDA GPU](https://developer.nvidia.com/cuda/gpus/legacy).

Инструкция `dp4a` доступна начиная с `sm_61`. Некоторые необходимые формы MMA требуют более новой версии PTX. [Документация PTX ISA](https://docs.nvidia.com/cuda/archive/12.6.3/parallel-thread-execution/index.html).

Следовательно, нужно сохранить несколько вариантов генерируемого PTX.

```text
portable PTX     базовый путь
sm_61            DP4A
sm_75            специализированный Turing
sm_80+           Ampere MMA и асинхронная загрузка
```

Существующий `.target sm_50` оставить базовым резервным вариантом.

---

## 10.3. Что делать с новым MXFP4

Я прочитал реализацию `multiply_mxfp4` в `gpu/ptx.rs:532–648`.

В ней есть хорошие решения:

- разделение порядков и полубайтов весов;
- выровненная загрузка 16 байт;
- чтение блока из 32 весов одним потоком;
- варианты для одного и четырёх токенов;
- повторное использование общей процедуры редукции.

В просмотренной версии таблица `e2m1` объявлена один раз в `gpu/ptx.rs:659`. Дубль константы, о котором сообщалось, при чтении этой версии не обнаружил. Успешность компиляции не подтверждена.

### Проблема 1. Доступ к таблице через constant memory

В `gpu/ptx.rs:600–612` для каждого блока генерируются 32 извлечения полубайтов и 32 обращения `ld.const.f32`.

Если разные потоки варпы читают разные адреса constant memory, чтения сериализуются. Это описано в [CUDA Best Practices Guide, Constant Memory](https://docs.nvidia.com/cuda/cuda-c-best-practices-guide/index.html#constant-memory).

Для MXFP4 данные содержат разные полубайты, поэтому широковещательный доступ к одному адресу не гарантирован.

Нужно сравнить три реализации:

- текущую constant LUT;
- таблицу из целочисленных значений в регистрах с перестановками;
- арифметическое декодирование E2M1 с последующим FMA или DP4A.

### Проблема 2. Давление на регистры

В ядре объявлены 32 декодированных компоненты `%fq`, дополнительные входы, указатели и накопители.

Фактическое распределение регистров определит JIT-компилятор. Из кода нельзя установить количество spill.

Проверить варианты, в которых одновременно декодируются 4, 8, 16 и 32 значения.

### Проблема 3. Доступ к входному вектору

Соседние потоки работают с участками входа, отстоящими друг от друга на 32 числа F32. Для каждой отдельной векторной загрузки это создаёт шаг 128 байт между потоками.

Даже при попадании входа в кэш схема заслуживает сравнения с совместной загрузкой X в shared memory и кооперативной обработкой блока квантов.

### Проблема 4. Крайние значения масштаба

Это обнаруженная ошибка, она описана отдельно в разделе 15.

---

## 10.4. Пакетное исполнение всех экспертов слоя

Это одна из самых важных оптимизаций для gpt-oss.

### Decode

Вместо отдельного вызова `self.ffn()` на каждый эксперт:

```text
1. Router + TopK
2. Grouped GateUp
3. SwiGLU-OAI
4. Grouped Down
5. Combine + Residual
```

Если объединить активацию с соседним ядром, возможны четыре основных запуска.

Форма grid:

```text
grid.x = выходные строки / строки_на_блок
grid.y = назначения экспертов
grid.z = микропачка при необходимости
```

Идентификаторы экспертов хранятся в GPU-буфере, который заполняет маршрутизатор.

```rust
pub struct RoutingBuffer {
    pub expert_ids: BufferId,
    pub token_ids: BufferId,
    pub weights: BufferId,
    pub slots: BufferId,
}
```

Вычислительное ядро само выбирает соответствующий участок упакованного банка экспертов.

Промежуточный результат:

```text
partial[token][top_k_slot][hidden]
```

Затем отдельное ядро детерминированно объединяет результаты.

Для одного токена gpt-oss:

\[
4\times2880\times4=46\,080\ байт
\]

Для 64 токенов это около 2,95 МБ. Такая стоимость промежуточного буфера вполне разумна.

### Prefill

Для 64 токенов gpt-oss имеется 256 назначений экспертов.

Если маршрутизация примерно равномерная, ожидаемое число различных экспертов:

\[
32\left(1-\left(\frac{28}{32}\right)^{64}\right)
\approx31.99
\]

Почти все эксперты слоя будут задействованы.

Текущая схема в таком случае запускает примерно 32 отдельные последовательности экспертных операций на слой, иногда с дополнительными запусками для хвоста пачки.

Предлагаемый вариант:

```text
Router
  ↓
Histogram by expert
  ↓
Prefix sum
  ↓
Grouped assignment indices
  ↓
Grouped GateUp GEMM
  ↓
Activation
  ↓
Grouped Down GEMM
  ↓
Combine
```

Это сокращает число запусков и позволяет повторно использовать веса одного эксперта для всех назначенных ему токенов.

Для decode сортировка должна отключаться, если её стоимость превышает выигрыш.

---

## 10.5. Асинхронное исполнение

В `gpu/driver.rs` необходимо добавить динамическую загрузку функций:

```text
cuStreamCreate
cuStreamDestroy
cuMemcpyHtoDAsync
cuMemcpyDtoHAsync
cuEventCreate
cuEventRecord
cuEventQuery
cuStreamWaitEvent
cuMemHostAlloc
cuMemFreeHost
```

В реальной таблице CUDA Driver API использовать доступные версии экспортируемых символов.

Предлагаю три очереди на GPU.

```text
Compute stream   основные вычисления
Copy stream      активации CPU ↔ GPU
Prefetch stream  загрузка весов
```

Для асинхронных передач использовать ограниченный пул pinned host memory. Обычный `Vec<f32>` не даёт гарантий полноценного асинхронного поведения. Это подтверждает [документация синхронизации CUDA Driver API](https://docs.nvidia.com/cuda/cuda-driver-api/api-sync-behavior.html).

### Схема реально параллельного слоя

```text
Время ──────────────────────────────────────────►

GPU   Router ── GPU experts ──────────┐
                                      ├── Merge
Copy         D2H ─────────────── H2D ─┘
CPU                CPU experts ──┘
```

Время слоя приближённо:

\[
T_{layer}=T_{router}+
\max(T_{gpu},T_{d2h}+T_{cpu}+T_{h2d})+
T_{merge}
\]

В текущем коде многие участки складываются последовательно.

Ограничение — следующий transformer-слой одного токена зависит от завершения текущего. Полностью скрыть работу CPU целого экспертного слоя вычислениями следующего слоя того же токена нельзя.

---

## 10.6. CUDA Graphs

После стабилизации размещения буферов и маршрутизации на GPU следует использовать CUDA Graphs.

По [документации NVIDIA](https://docs.nvidia.com/cuda/cuda-programming-guide/04-special-topics/cuda-graphs.html) граф позволяет один раз подготовить повторяемую последовательность операций и затем запускать её с меньшими накладными расходами CPU.

Для bfmoe:

```text
GraphDecodeB1
GraphDecodeB2
GraphDecodeB4
GraphPrefillB32
GraphPrefillB64
```

Идентификаторы экспертов, позиции и активные строки должны передаваться через изменяемые буферы по постоянным адресам.

Гибридный план можно захватывать отдельными CUDA-подграфами между точками взаимодействия с CPU. Захватывать сразу всю распределённую сессию не требуется.

---

# 11. Оптимизация CPU

Процессорный результат gpt-oss уже достаточно близок к llama.cpp.

| Режим | bfmoe | llama.cpp | Требуемое ускорение |
|---|---:|---:|---:|
| Decode | 11–12 | 12,9 | 1,08–1,17× |
| Prefill | 25 | 36 | 1,44× |

### 11.1. Переиспользовать квантованные активации

В `tensor.rs:162–166` матрица самостоятельно создаёт `QVec`.

Для нескольких матриц с одним входом появляется повторная работа.

Примеры:

- Q, K и V получают один нормализованный вход;
- gate и up получают один вход;
- четыре выбранных эксперта получают один вход.

Предлагаю:

```rust
pub struct PreparedInput<'a> {
    pub f32_data: &'a [f32],
    pub q8_data: Option<&'a QuantizedBatch>,
}
```

Квантование производится один раз на группу совместимых операций.

### 11.2. Разбивать работу на сочетание экспертов и строк

Сейчас `run_experts()` параллелит список экспертов. Вложенный вызов `Pool::run` выполняется последовательно, если пул уже занят.

При четырёх активных экспертах на шестиядерном Ryzen одновременно могут работать только четыре основных экспертных задания.

Лучше формировать очередь:

```text
(expert 0, rows 0..256)
(expert 0, rows 256..512)
(expert 1, rows 0..256)
(expert 2, rows 0..256)
...
```

Сначала вычисляются плитки gate/up всех экспертов, затем активация и блоки down.

Это также улучшит ситуацию, когда CPU получает только одного удалённого из VRAM эксперта.

### 11.3. Переупаковка AVX2

Начать с:

```text
4 или 8 строк выходной матрицы
×
4 токена
×
32 или 64 входных элемента
```

Хранить смежные блоки нескольких строк рядом, чтобы один участок квантованной активации использовался несколькими аккумуляторами.

При этом иметь резервный путь работы непосредственно с GGUF, особенно для моделей крупнее RAM.

### 11.4. Убрать выделения из горячего цикла

- `x.clone()` заменить двумя подготовленными буферами.
- `weights: Vec<f32>` во внимании заменить рабочим пространством потока.
- `by_row` не выделять повторно.
- Для одного токена исключить ненужную перестановку.
- Углы RoPE кэшировать по сочетанию параметров и позиций.
- Списки маршрутизации заменить плоскими массивами фиксированной ёмкости.

---

# 12. Режим «Кластер» — проект с первого дня

Эту часть я считаю главным архитектурным отличием BlackFox Link.

## 12.1. Общая модель

```text
                     BlackFox Link Coordinator
                              │
          ┌───────────────────┼────────────────────┐
          │                   │                    │
    ┌─────▼──────┐      ┌─────▼──────┐      ┌──────▼──────┐
    │ Desktop    │      │ Laptop     │      │ MacBook     │
    │ RTX 3060   │      │ GTX 1650Ti │      │ Apple GPU   │
    │ Ryzen      │      │ CPU        │      │ Unified RAM │
    │ 32 GB RAM  │      │ 16 GB RAM  │      │ Metal       │
    │ NVMe       │      │ SSD        │      │ SSD         │
    └────────────┘      └────────────┘      └─────────────┘
          │
    ┌─────▼──────┐
    │ GTX 1060   │
    │ 6 GB VRAM  │
    └────────────┘
```

План проекта указывает для ноутбука GTX 1650 Ti 4 ГБ и около 15,8 ГБ RAM. Это следует использовать как исходную конфигурацию для моделирования. Фактические возможности должны обнаруживаться при подключении.

Для GTX 1060 необходимо поддержать оба случая — локальная вторая карта и отдельная удалённая машина.

---

## 12.2. Какая информация нужна от узла

```rust
pub struct NodeProfile {
    pub id: NodeId,
    pub name: String,
    pub platform: Platform,

    pub devices: Vec<DeviceProfile>,
    pub storage: Vec<StorageProfile>,

    pub models: Vec<ModelManifest>,
    pub health: NodeHealth,
}

pub struct LinkProfile {
    pub from: NodeId,
    pub to: NodeId,

    pub rtt_p50_us: u32,
    pub rtt_p95_us: u32,
    pub rtt_p99_us: u32,

    pub upload_mbps: f32,
    pub download_mbps: f32,

    pub jitter_us: u32,
    pub loss_rate: f32,
}
```

Кроме характеристик оборудования узел должен предоставлять таблицу реальных результатов.

```text
MXFP4 GEMV 2880×2880
Q8 GEMV 4096×2880
MXFP4 GEMM batch 16
MXFP4 GEMM batch 64
Attention head_dim 64, context 4096
RAM sequential read
VRAM sequential read
Pinned H2D / D2H
NVMe read 4/8/16 MB
```

Теоретические TFLOPS недостаточны для сравнения старой видеокарты, современного CPU и Apple Silicon.

---

## 12.3. Три режима распределения

### Режим A. Непрерывные диапазоны слоёв

**Рекомендую как первый рабочий сетевой режим.**

```text
ПК         Embedding + Layers 0–17
                     │
                     ▼
Ноутбук               Layers 18–23
                     │
                     ▼
ПК                  LM Head
```

На ноутбуке остаются:

- веса соответствующих слоёв;
- локальные KV-кэши;
- переупакованные буферы;
- локальные экспертные политики.

Через сеть передаётся hidden state.

Для одного удалённого диапазона требуется один логический запрос и один ответ на шаг.

### Режим B. Эксперты определённых слоёв

```text
ПК        Attention + Router
               │
               ├── локальные эксперты
               │
               └── удалённые эксперты
                        │
                        ▼
ПК               Weighted merge
```

Такой режим позволяет использовать память удалённой машины, сохраняя основной attention локально.

Его недостаток — потенциально отдельный сетевой обмен на каждом затронутом слое.

### Режим C. Гибрид диапазонов и экспертов

На каждой машине собственный диапазон слоёв. Внутри него локальный Runtime распределяет экспертов по своим CPU, GPU, RAM и SSD.

При необходимости отдельные экспертные банки могут реплицироваться на другой машине.

Для домашней сети это наиболее перспективная конечная архитектура.

---

# 13. Планировщик размещения

## 13.1. Целевая функция

Для интерактивной генерации:

\[
\min T_{\text{decode}}
\]

При ограничениях:

\[
W_d+KV_d+Scratch_d+Cache_d+Reserve_d
\leq Available_d
\]

Для обслуживания многих запросов:

\[
\min \max(T_{\text{stage}_1}, ..., T_{\text{stage}_n})
\]

с учётом сетевых ресурсов и доступного количества независимых микропачек.

Это разные задачи оптимизации.

### Время операции

В первом приближении:

\[
T_{op}=
L_{launch}+
\max\left(
\frac{Bytes}{BW_{effective}},
\frac{MAC}{Rate_{effective}}
\right)
\]

Для перехода между устройствами:

\[
T_{transfer}=L_{link}+\frac{Bytes}{BW_{link}}
\]

Для сетевой операции с запросом и ответом:

\[
T_{rpc}=RTT+
\frac{Bytes_{in}}{BW_{up}}+
\frac{Bytes_{out}}{BW_{down}}
\]

Затем расчётные коэффициенты заменяются измеренными значениями из `PerformanceTable`.

## 13.2. Алгоритм первоначального размещения

1. Проверить поддержку всех обязательных операций.
2. Зарезервировать память KV и рабочих буферов.
3. Рассмотреть локальное исполнение как базовый кандидат.
4. Рассмотреть варианты непрерывного разделения слоёв.
5. Внутри каждого диапазона рассмотреть CPU/GPU-размещение экспертов.
6. Посчитать стоимость границ и сетевых обменов.
7. Отбросить варианты, не помещающиеся в память.
8. Выбрать лучший по целевой функции.
9. Сохранить альтернативные планы на случай отказа узла.

Для двух устройств и 24 слоёв перебор границ прост. Можно проверить все допустимые разрезы.

Для нескольких машин использовать динамическое программирование по диапазонам слоёв, для выбора порядка небольшого количества узлов — ограниченный перебор или beam search.

```rust
fn plan_placement(
    graph: &Graph,
    topology: &Topology,
    workload: &WorkloadProfile,
    limits: &MemoryLimits,
) -> Result<Placement, PlanError>;
```

### Пример решения для текущего компьютера

Вместо фиксированной схемы:

```text
GPU    эксперты слоёв 0–21
CPU    эксперты слоёв 22–23
```

рассмотреть:

```text
GPU    наиболее полезные эксперты каждого слоя
CPU    менее частые эксперты
```

При тех же 704 экспертных слотах в VRAM из 768 возможных можно сделать несколько вариантов.

| Политика | Размещение |
|---|---|
| Whole layers | 22 полных слоя GPU |
| Uniform | По 29–30 экспертов каждого слоя GPU |
| Hot experts | 704 наиболее полезных эксперта по статистике |
| Latency-aware | Размещение с учётом частоты и цены ожидания CPU |
| Dynamic | Горячие эксперты плюс управляемый кэш |

Для равномерной маршрутизации при 704 слотах:

\[
96\times\frac{64}{768}=8
\]

Получается в среднем восемь CPU-назначений на токен. Это столько же, сколько при двух полностью процессорных экспертных слоях.

Различается распределение этих назначений по времени.

**Раскладка тонкими долями по каждому слою не гарантирует ускорения.** CPU может оказаться нужен на большем количестве слоёв, а стоимость синхронизации возрастёт.

Планировщик должен учитывать вероятность хотя бы одного CPU-эксперта в слое, а не только количество назначений.

---

## 13.3. Статистика маршрутизации

Предлагаю хранить:

```rust
pub struct ExpertStats {
    pub calls: u64,
    pub tokens: u64,

    pub frequency_ema: f32,
    pub recent_frequency: f32,

    pub cpu_time_us: f32,
    pub gpu_time_us: f32,

    pub cache_hits: u64,
    pub cache_misses: u64,

    pub last_used_step: u64,
}
```

При выборе эксперта для VRAM вычислять предполагаемую выгоду:

\[
Benefit_e=
P(e)\times
(T_{fallback}-T_{gpu})
-
T_{migration}/ExpectedReuse
\]

Сравнивать также выгоду на байт веса.

Для частично размещённого слоя полезно учитывать сочетания одновременно выбранных экспертов. Четыре часто совместно вызываемых эксперта могут быть выгоднее держать вместе.

Переразмещение должно происходить с гистерезисом, чтобы кэш не перестраивался при каждом кратковременном изменении темы разговора.

---

# 14. Сетевой протокол BlackFox Link

## 14.1. Два независимых канала

### Управляющий канал

Сохранить существующий агент:

```text
/ping
/status
/devices
/models
/speed/*
/rpc/*
```

Он продолжает обслуживать старый режим llama.cpp и общую диагностику.

### Вычислительный канал

Создать `bflink-wire` с постоянным бинарным соединением и TLS.

На первом этапе достаточно TCP с отключённым Nagle для небольших интерактивных сообщений, отдельными очередями данных и управлением перегрузкой на уровне приложения.

Не менять занятые порты 8080 и 50052. Для нового worker предусмотреть отдельный конфигурируемый порт.

## 14.2. Сообщения

```rust
pub enum Message {
    Hello(Hello),
    Capabilities(NodeProfile),

    PrepareModel(PrepareModel),
    PrepareStage(StageManifest),

    OpenSession(OpenSession),
    RunStage(RunStage),
    RunExperts(RunExperts),

    Result(StageResult),

    CommitStep(CommitStep),
    Truncate(Truncate),
    CloseSession(SessionId),

    Heartbeat(Heartbeat),
    Cancel(RequestId),
    Error(RemoteError),
}
```

### Заголовок кадра

Предлагаемый фиксированный логический заголовок размером 64 байта.

| Поле | Байт |
|---|---:|
| Magic | 4 |
| Версия | 2 |
| Тип | 2 |
| Flags | 4 |
| Payload length | 4 |
| Request ID | 8 |
| Session ID | 16 |
| Plan revision | 8 |
| Step ID | 8 |
| Stage ID | 4 |
| Reserved | 4 |
| **Всего** | **64** |

Многобайтовые значения передаются в little-endian.

Для вычислительного кадра дополнительно используется описание формы и типа данных, например 16 байт для одной последовательности.

Каждый принимаемый размер проверяется до выделения памяти.

---

## 14.3. Что передавать на токен

Для gpt-oss-20b ширина активации 2880.

### Один непрерывный удалённый диапазон

| Формат | В одну сторону | Туда и обратно |
|---|---:|---:|
| F32 | 11 520 Б | 23 040 Б |
| F16 | 5 760 Б | 11 520 Б |
| INT8 с F16 scale на блок 32 | 3 060 Б | 6 120 Б |
| INT8 с F32 scale на блок 32 | 3 240 Б | 6 480 Б |

Первую реализацию сделать с F32 для численной сверки, затем F16.

INT8 вводить только после измерения качества.

Для начального F16-протокола с двумя заголовками по 80 байт получается **11 680 байт на токен** без накладных расходов TCP/TLS.

### Промпт

| Размер пачки | F16 туда и обратно |
|---:|---:|
| 1 | 11,52 КБ |
| 16 | 184,32 КБ |
| 32 | 368,64 КБ |
| 64 | 737,28 КБ |
| 128 | 1,475 МБ |
| 512 | 5,898 МБ |

При разбиении промпта на микропачки добавляется заголовок каждого обмена.

### Удалённые эксперты

Если на одном узле находятся три из четырёх выбранных экспертов, вектор входа достаточно передать один раз.

Дополнительно передаются:

- идентификаторы выбранных экспертов;
- номера строк;
- коэффициенты маршрутизации;
- идентификатор слоя.

Удалённый узел может вернуть одну взвешенную сумму.

При необходимости точного воспроизведения прежнего порядка суммирования можно включить диагностический режим возврата отдельных результатов экспертов.

### Что не требуется передавать постоянно

- веса модели;
- полный KV-кэш;
- весь промпт на каждом шаге;
- полные данные router;
- полные логиты, если выбор токена осуществляется на конечном узле.

Для gpt-oss весь словарь в F32 занимает около 804 КБ на токен. Передавать его через Wi-Fi крайне невыгодно.

---

## 14.4. Расчёт скорости сети

### Допущения

Приняты следующие полезные скорости соединений.

| Соединение | Полезная скорость |
|---|---:|
| Ethernet 1 Гбит/с | 115 МБ/с |
| Ethernet 2,5 Гбит/с | 287,5 МБ/с |
| Wi-Fi, сценарий 200 Мбит/с | 25 МБ/с |

Это расчётные значения. Реальный Wi-Fi может быть существенно быстрее или медленнее.

Показатель 5,6 мс из `RUST_REWRITE_PLAN.md` измерял время установления TCP-соединения. В `bflink-net/src/link.rs:5–10` используется `TcpStream::connect_timeout`. Для расчётов постоянного соединения нужен отдельный ping-pong тест с кадрами реального размера.

### Один удалённый диапазон, один токен

| Сеть | RTT 1 мс | RTT 3 мс | RTT 6 мс |
|---|---:|---:|---:|
| 1 Гбит | 1,10 мс | 3,10 мс | 6,10 мс |
| 2,5 Гбит | 1,04 мс | 3,04 мс | 6,04 мс |
| Wi-Fi 200 Мбит | 1,47 мс | 3,47 мс | 6,47 мс |

При генерации одного токена доминирует задержка.

### Один удалённый диапазон, промпт 64 токена

| Сеть | RTT 1 мс | RTT 3 мс | RTT 6 мс |
|---|---:|---:|---:|
| 1 Гбит | 7,41 мс | 9,41 мс | 12,41 мс |
| 2,5 Гбит | 3,56 мс | 5,56 мс | 8,56 мс |
| Wi-Fi 200 Мбит | 30,50 мс | 32,50 мс | 35,50 мс |

При prefill пропускная способность становится значительно важнее.

### Если удалённые эксперты нужны на каждом из 24 слоёв

При одном обмене на слой и F16:

| Сеть | RTT 1 мс | RTT 3 мс | RTT 6 мс |
|---|---:|---:|---:|
| 1 Гбит | 26,4 мс | 74,4 мс | 146,4 мс |
| 2,5 Гбит | 25,0 мс | 73,0 мс | 145,0 мс |
| Wi-Fi 200 Мбит | 35,2 мс | 83,2 мс | 155,2 мс |

Это только сетевые затраты до возможного перекрытия с локальной работой.

### Ожидаемая скорость с вычислениями

Для иллюстрации возьмём гипотетическую систему, в которой сумма локальных и удалённых вычислений составляет 30 мс на токен.

| Вариант | RTT 1 мс | RTT 3 мс | RTT 6 мс |
|---|---:|---:|---:|
| Один диапазон, 1 Гбит | 32,2 ток/с | 30,2 | 27,7 |
| Один диапазон, 2,5 Гбит | 32,2 | 30,3 | 27,7 |
| Один диапазон, Wi-Fi | 31,8 | 29,9 | 27,4 |
| 24 обмена, 1 Гбит | 17,7 | 9,6 | 5,7 |
| 24 обмена, Wi-Fi | 15,3 | 8,8 | 5,4 |

Расчёт выполнен без перекрытия вычислений и передачи.

**Отсюда главный вывод для BlackFox Link — первичной единицей сетевого размещения должен быть непрерывный диапазон слоёв.**

Кластерный режим экспертов имеет смысл, если вызывается редко, объединяет несколько назначений, работает на достаточно хорошем соединении или позволяет запустить иначе недоступную модель.

---

## 14.5. Как не оставлять узлы без работы

Для одного авторегрессионного диалога строгая последовательность слоёв неизбежна.

```text
Токен 1    ПК ───── Ноутбук ───── ПК
Токен 2                              ПК ───── Ноутбук
```

Следующий токен ещё неизвестен до завершения предыдущего.

### Конвейер промпта

Промпт 512 токенов разбивается на восемь микропачек по 64 токена.

```text
Время       1     2     3     4     5

ПК          A     B     C     D     E
Ноутбук           A     B     C     D
Финал                   A     B     C
```

Критичен правильный порядок обновления KV каждого слоя.

### Конвейер нескольких диалогов

```text
Время       1     2     3     4     5

ПК          A1    B1    C1    A2    B2
Ноутбук           A1    B1    C1    A2
```

При достаточном числе независимых запросов суммарная пропускная способность определяется самым медленным этапом.

Например, если первый этап занимает 20 мс, второй — 10 мс, идеальный предел конвейера составляет около 50 ток/с суммарно до учёта сетевых и прочих расходов. Для одиночной последовательности исходная задержка остаётся минимум 30 мс.

Для bfmoe нужно явно показывать две метрики:

- задержку одного пользователя;
- суммарную пропускную способность кластера.

Позже можно добавить speculative decoding, позволяющий проверять несколько предложенных токенов за проход.

---

## 14.6. Обрыв связи и отключение узла

Предлагаю версионирование каждого шага.

```rust
pub struct StepKey {
    pub session: SessionId,
    pub plan_revision: u64,
    pub step: u64,
    pub stage: StageId,
}
```

Каждый вызов обрабатывается идемпотентно в рамках версии состояния.

### Если пропал узел экспертов

Экспертный вызов не изменяет KV самостоятельно.

1. Отменить ожидание по истечении рассчитанного таймаута.
2. Повторить вычисление на доступной реплике.
3. Если вес есть локально, выполнить его на CPU или GPU.
4. Игнорировать поздний дублирующий ответ.
5. Обновить профиль доступности и перестроить размещение.

### Если пропал узел целого диапазона слоёв

Здесь потеряны KV этих слоёв.

Варианты восстановления:

| Механизм | Стоимость |
|---|---|
| Повторный prefill истории | Минимум дополнительной памяти, выше задержка восстановления |
| Периодические контрольные точки KV | Дополнительная память и трафик |
| Реплика KV на резервной машине | Быстрое восстановление с постоянными расходами |
| Восстановление по состоянию последней подтверждённой позиции | Требует журналирования и совместимого описания состояния |

Для первой версии рекомендую хранить историю токенов на координаторе и восстанавливать сессию повторным prefill.

Если без отключённого устройства модель физически больше нигде не помещается, честный результат — пауза сессии до возвращения узла или явная ошибка. Автоматический fallback возможен только при наличии доступных весов и ресурсов.

### Подтверждение шага

Не следует добавлять обязательный отдельный RTT `CommitStep` на каждый токен.

Подтверждение предыдущего шага можно включать в следующий запрос. Удалённая сторона хранит последнюю подтверждённую позицию и ограниченное количество неподтверждённого состояния.

Для рекуррентных блоков требуется сохранение предыдущего состояния, поскольку простое уменьшение позиции не восстанавливает рекуррентный вектор.

---

## 14.7. Проверка узлов и шифрование

Существующий `X-BF-Token` используется поверх HTTP. Для передачи вычислительных данных нового движка этого недостаточно.

Предлагаю:

- TLS 1.3 через `rustls`;
- взаимную аутентификацию сертификатами;
- привязку идентификатора машины к её публичному ключу;
- подтверждение отпечатка при первоначальном добавлении;
- отдельные разрешения на управление и вычисления;
- отключение TLS 0-RTT для команд, изменяющих состояние;
- проверку версии протокола и идентификатора модели;
- ограничения размеров сообщений, количества сессий и выделяемой памяти;
- отзыв доверия к машине через интерфейс.

Свойства TLS 1.3 и ограничения защиты от повторов ранних данных описаны в [RFC 8446](https://www.rfc-editor.org/rfc/rfc8446.html#section-8).

До начала инференса:

```text
Handshake
    ↓
Проверка сертификата
    ↓
Проверка версии протокола
    ↓
Согласование манифеста модели
    ↓
Проверка поддерживаемых операций
    ↓
Контрольный численный пример
    ↓
PrepareStage
    ↓
Ready
```

Модель идентифицировать по SHA-256 исходного файла или проверяемому манифесту его частей.

Работник должен принимать только разрешённые операции и проверяемые описания диапазонов. Передача произвольного PTX, исполняемого кода или команд оболочки от координатора для такого протокола не нужна.

Шифрование защищает передачу. Сам вычисляющий узел получает активации в открытом для вычисления виде. Поэтому его владелец должен считаться доверенным участником кластера.

---

# 15. Что переиспользовать из существующих крейтов

| Файл | Существующая функциональность | Решение |
|---|---|---|
| `bflink-core/src/machine.rs:17–49` | Machine, адреса, токен, enabled | Сохранить, добавить идентификатор worker и доверие |
| `bflink-core/src/config.rs:113–237` | machines[], миграция, сохранение | Переиспользовать |
| `bflink-core/src/info.rs` | Snapshot, RAM, GPU | Расширить профилями устройств |
| `bflink-net/src/client.rs:48–104` | AgentStatus, Device, AgentClient | Оставить управляющим каналом |
| `bflink-net/src/client.rs:154–205` | Status, устройства, RPC | Переиспользовать для диагностики |
| `bflink-net/src/client.rs:210–237` | Замеры скорости | Дополнить постоянным ping-pong |
| `bflink-net/src/discover.rs` | Поиск агентов | Переиспользовать |
| `bflink-setup/src/wizard.rs:31–139` | Мастер машины | Добавить pairing и проверку worker |
| `bflink-setup/src/package.rs:47–105` | Пакет Windows | Позднее включить worker как отдельный компонент |
| `bflink-sys/src/lib.rs:70–139` | Сведения о GPU и RAM | Дополнить DXGI и CUDA-профилями |
| `bflink-engines/src/llama.rs:23–69` | Расчёт tensor split | Использовать для исходной оценки и E0 |
| `bflink-engines/src/llama.rs:114–158` | Формирование RPC-команды | Сохранить эталонный режим |
| `bflink-engines/src/bfmoe.rs:18–35` | Запуск собственного сервера | Добавить выбор cluster plan |
| `bflink-engines/src/server.rs` | Управление процессами | Использовать для локального координатора |
| `bflink-app/src/views/launch.rs:13–37` | Список участвующих машин | Расширить до всех GPU и CPU |

Важное ограничение существующего интерфейса — `launch.rs:23` выбирает `.first()` для списка GPU удалённой машины. Для своего кластера нужно получать все доступные устройства.

Также в `bflink-engines/src/llama.rs:23–48` разделение основывается в основном на доступной памяти. Для llama.cpp это разумная начальная эвристика. Для bfmoe её следует дополнить скоростью вычислений, размером KV и стоимостью сети.

### Разделение совместимости

```text
BlackFox Link GUI
    │
    ├── llama.cpp
    │       └── существующий ggml-rpc
    │
    └── bfmoe
            └── bflink-wire
                    └── bflink-worker
```

Не требуется ломать существующий Python-агент или обновлять ноутбук, чтобы начать реализацию кластера. Сначала два worker можно проверить локально в отдельных процессах.

---

# 16. VRAM + RAM + CPU + NVMe

## 16.1. Реальная иерархия пропускной способности

Для указанной конфигурации предлагаю пользоваться следующими стартовыми оценками.

| Уровень | Теоретическая или паспортная скорость | Рабочая гипотеза |
|---|---:|---:|
| RTX 3060 VRAM | 360 ГБ/с | 80–240 ГБ/с эффективного чтения весов |
| DDR4-3600, два канала | 57,6 ГБ/с | 25–45 ГБ/с |
| PCIe 4.0 ×16 | 31,5 ГБ/с в сторону | 20–27 ГБ/с при подходящих буферах |
| PCIe 3.0 ×16 | 15,75 ГБ/с | 10–13 ГБ/с |
| NVMe PCIe 4.0 ×4 | До 7–7,5 ГБ/с у быстрых моделей | 3–6 ГБ/с |
| NVMe PCIe 3.0 ×4 | До 3,5 ГБ/с у быстрых моделей | 1,5–3 ГБ/с |
| Ethernet 2,5 Гбит | 312,5 МБ/с | 260–290 МБ/с |
| Ethernet 1 Гбит | 125 МБ/с | 100–117 МБ/с |

Для ориентиров SSD можно посмотреть характеристики [Samsung 980 PRO PCIe 4.0](https://www.samsung.com/us/memory-storage/nvme-ssd/980-pro-pcie-4-0-nvme-ssd-1tb-sku-mz-v8p1t0b-am/) и [сравнение SSD Samsung](https://www.samsung.com/us/support/answer/ANS10002047/).

Конкретные модели накопителей, режимы PCIe, свободная VRAM и текущая частота DDR4 мной не проверялись. Рабочие значения в таблице являются допущениями.

Также важно учитывать, что дополнительный слот PCIe на конкретной материнской плате может иметь меньше линий, чем предполагает физический разъём.

---

## 16.2. Стоимость перемещения одного эксперта gpt-oss

Размер эксперта 13,22 МБ.

| Откуда читаем | Скорость | Минимальное время |
|---|---:|---:|
| VRAM | 180 ГБ/с | 0,073 мс |
| RAM | 35 ГБ/с | 0,378 мс |
| RAM → GPU | 24 ГБ/с | 0,551 мс |
| NVMe 4.0 | 4,5 ГБ/с | 2,94 мс |
| NVMe 3.0 | 2,2 ГБ/с | 6,01 мс |
| Ethernet 2,5 Гбит | 287,5 МБ/с | 46 мс |
| Ethernet 1 Гбит | 115 МБ/с | 115 мс |
| Wi-Fi 200 Мбит | 25 МБ/с | 529 мс |

Это время передачи без вычисления, ожидания очередей и переупаковки.

### Ключевой вывод

Сетевой узел должен вычислять эксперта у себя.

Передача входа и выхода эксперта требует около 11,5 КБ в F16. Передача самого эксперта требует около 13,2 МБ.

Разница превышает тысячу раз.

Загружать вес эксперта по сети допустимо при первоначальной подготовке модели или фоновой миграции, но такой путь нельзя помещать в обычный цикл генерации.

---

## 16.3. Управление резидентностью

```rust
pub struct WeightStore {
    pub catalog: TensorCatalog,
    pub replicas: ReplicaTable,

    pub host_cache: HostWeightCache,
    pub device_caches: Vec<DeviceWeightCache>,

    pub storage: StorageManager,
}

pub enum WeightLocation {
    File {
        file: FileId,
        offset: u64,
        length: u64,
    },

    Host {
        buffer: HostBufferId,
    },

    Device {
        device: DeviceId,
        buffer: BufferId,
    },
}
```

У тензора может быть несколько реплик.

```text
Expert 17, Layer 11

GGUF offset       постоянный источник
RAM AVX2 layout   готов к вычислению CPU
GPU MXFP4 tile    готов к вычислению CUDA
Laptop replica    готов к удалённому вычислению
```

Статус каждой реплики:

```rust
pub enum Residency {
    Absent,
    Loading,
    Ready,
    InUse,
    EvictPending,
}
```

Вытеснение должно учитывать незавершённые GPU-события. Нельзя освобождать или перезаписывать слот, пока асинхронное ядро продолжает его использовать.

---

## 16.4. Горячие эксперты

Предлагаю разделить VRAM на три области.

```text
┌──────────────────────────────┐
│ Постоянные веса              │
│ Attention, LM Head, Norm     │
├──────────────────────────────┤
│ KV + scratch                 │
├──────────────────────────────┤
│ Постоянно горячие эксперты   │
├──────────────────────────────┤
│ Динамический кэш экспертов   │
├──────────────────────────────┤
│ Резерв ОС и драйвера         │
└──────────────────────────────┘
```

Пример начальной политики для доступного экспертного бюджета:

- 75% постоянного горячего набора;
- 15% адаптивного кэша;
- 10% буферов загрузки и миграции.

Эти пропорции подлежат настройке. Для модели, которая почти полностью помещается в VRAM, фиксированное размещение может оказаться выгоднее любого динамического кэша.

### Что делать при промахе

```text
Есть готовая GPU-копия?
    ├── Да → GPU compute
    └── Нет
        │
        Есть готовая CPU-копия?
        ├── Да
        │   ├── CPU compute
        │   └── либо upload + GPU compute
        │
        └── Нет
            ├── Готовая удалённая реплика
            └── SSD read → CPU/GPU
```

Решение принимать по времени завершения, включая текущие очереди.

Например, если CPU способен вычислить эксперта за 0,8 мс, а его загрузка на GPU и исполнение займут 0,7 мс, небольшое преимущество GPU может исчезнуть при занятости очереди копирования.

За счёт повторного использования часто вызываемого эксперта загрузка может окупиться на нескольких следующих токенах.

---

# 17. Модели больше оперативной памяти

## 17.1. Что уже есть в bfmoe

В `mapped.rs` реализованы Windows file mapping и представления частей файла через общую ссылку.

Это правильная база.

В `mapped.rs:114–135` файлы до 4 GiB предварительно затрагиваются постранично. Большие модели избегают полной предварительной загрузки.

Однако наличие mmap ещё не обеспечивает управляемое исполнение моделей больше RAM.

При случайных обращениях к экспертам Windows может синхронно подгружать отсутствующие страницы и вытеснять ранее используемые данные. Это делает время токена нестабильным.

---

## 17.2. Что реально использовать на Windows

### Вариант A. File mapping + PrefetchVirtualMemory

Windows предоставляет [PrefetchVirtualMemory](https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-prefetchvirtualmemory).

Функция позволяет заранее указать диапазоны памяти, которые скоро понадобятся. ОС может объединять обращения в более крупные операции чтения.

Особенность — это подсказка системе. Предвыборка не гарантирует сохранения страниц в физической памяти.

**Рекомендация:** реализовать первой для существующего mmap.

Подходит для:

- первоначальной загрузки;
- предвыборки ближайших плотных слоёв;
- горячих экспертов;
- уменьшения задержек первого прохода.

### Вариант B. Асинхронный `ReadFile` + IOCP

Использовать:

- `FILE_FLAG_OVERLAPPED`;
- `ReadFile`;
- I/O Completion Ports;
- ограниченный пул подготовленных буферов;
- очереди чтения с приоритетом.

Документация Microsoft — [ReadFile](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-readfile) и [I/O Completion Ports](https://learn.microsoft.com/en-us/windows/win32/fileio/i-o-completion-ports).

Для явного управления моделями крупнее RAM это основной рекомендуемый путь.

```text
SSD
 │
 ├── Async read queue
 │
 ▼
Prepared host buffers A/B/C
 │
 ├── AVX2 ready
 └── Pinned upload queue
         │
         ▼
      GPU cache
```

Для режима `FILE_FLAG_NO_BUFFERING` требуется соблюдать требования к выравниванию адресов, размеров и смещений. [Документация File Buffering](https://learn.microsoft.com/en-us/windows/win32/fileio/file-buffering).

### Вариант C. DirectStorage

DirectStorage на Windows является реальным вариантом для высокопроизводительной загрузки данных.

Согласно [описанию типов назначения DirectStorage](https://learn.microsoft.com/en-us/windows/win32/dstorage/dstorage/ne-dstorage-dstorage_request_destination_type), данные могут направляться в системную память или ресурсы D3D12.

CUDA поддерживает импорт совместимых D3D12-ресурсов и объектов синхронизации через external memory и external semaphores. [CUDA Programming Guide, Direct3D 12 interoperability](https://docs.nvidia.com/cuda/archive/12.6.3/cuda-c-programming-guide/index.html#direct3d-12-interoperability).

Потенциальная схема:

```text
NVMe
   ↓
DirectStorage queue
   ↓
Shared D3D12 buffer
   ↓
CUDA external memory
   ↓
CUDA kernel
```

Но существующий bfmoe работает через собственную загрузку `nvcuda.dll`. Для DirectStorage понадобятся дополнительный D3D12-контекст, совместимые буферы и синхронизация.

**Мой выбор — сначала обычное асинхронное чтение, затем отдельный эксперимент DirectStorage.**

DirectStorage не гарантирует прямого пути NVMe → произвольный указатель `cuMemAlloc`. Также он не превращает MXFP4 в автоматически декодируемый графическим процессором формат DirectStorage.

Возможности конфигурации буферизации описаны в [DirectStorage 1.2](https://devblogs.microsoft.com/directx/directstorage-1-2-available-now/).

---

## 17.3. Специальный дисковый кэш bfmoe

GGUF хранит gate, up и down как отдельные тензоры. Три части одного эксперта могут находиться далеко друг от друга.

Для потокового чтения полезен производный локальный файл, например:

```text
model.gguf
model.bfpack
```

Формат `bfpack`:

```text
Header
    model_hash
    layout_version
    backend_family
    tensor_directory

Layer 0
    Expert 0
        Gate
        Up
        Down
        Bias

    Expert 1
        Gate
        Up
        Down
        Bias

Layer 1
    ...
```

Смещения выравниваются по требованиям выбранного способа чтения.

Преимущество — один эксперт можно загрузить крупным последовательным запросом и сразу использовать в нужном физическом формате.

Недостаток — дополнительное место на накопителе.

Исходный GGUF остаётся основным форматом. Производный кэш должен безопасно удаляться и перестраиваться при изменении версии layout или хэша модели.

---

# 18. Расчёты для MoE разного размера

## 18.1. Размеры экспертных банков

Для сравнения использованы:

- [gpt-oss-20b](https://huggingface.co/openai/gpt-oss-20b/blob/main/config.json);
- [Qwen3-30B-A3B](https://huggingface.co/Qwen/Qwen3-30B-A3B/blob/main/config.json);
- [gpt-oss-120b](https://huggingface.co/openai/gpt-oss-120b/blob/main/config.json).

Для Qwen3-30B-A3B условно взят Q4_0. Реальные смешанные GGUF могут отличаться.

| Параметр | GPT-OSS-20B | Qwen3-30B-A3B | GPT-OSS-120B |
|---|---:|---:|---:|
| Слоёв | 24 | 48 | 36 |
| Экспертов на слой | 32 | 128 | 128 |
| Активных на слой | 4 | 8 | 4 |
| Формат экспертов | MXFP4 | Q4_0 | MXFP4 |
| Один эксперт | 13,22 МБ | 2,65 МБ | 13,22 МБ |
| Полный банк | 10,15 ГБ | 16,31 ГБ | 60,91 ГБ |
| Активные эксперты на токен | 1,269 ГБ | 1,019 ГБ | 1,904 ГБ |

У gpt-oss-120b общий объём экспертных весов примерно в шесть раз больше, чем у gpt-oss-20b. Активных экспертных весов за токен требуется всего в полтора раза больше.

Это делает крупную MoE существенно более привлекательной для многоуровневого кэширования, чем плотную модель сопоставимого общего размера.

---

## 18.2. Предел при чтении всех активных экспертов с SSD

Без учёта плотных весов и вычислений:

| Модель | NVMe 4.0, 4,5 ГБ/с | NVMe 3.0, 2,2 ГБ/с |
|---|---:|---:|
| GPT-OSS-20B | 3,55 ток/с | 1,73 |
| Qwen3-30B-A3B | 4,42 | 2,16 |
| GPT-OSS-120B | 2,36 | 1,16 |

Если каждый активный эксперт приходится читать с SSD, скорость будет низкой даже при отсутствии других расходов.

Главная задача кэша — уменьшить количество байт, которые действительно приходится брать с диска.

---

## 18.3. Модельная оценка для текущего ПК

Для расчёта принимаю следующие **гипотетические условия после оптимизации**:

- 9 ГБ VRAM выделено экспертам;
- 22 ГБ RAM доступны дополнительным экспертам;
- плотные операции исполняются на GPU;
- эффективная скорость GPU — 120 ГБ/с;
- эффективная скорость CPU по весам — 25 ГБ/с;
- дополнительные расходы — 8 мс/токен;
- маршрутизация равномерная;
- резидентные GPU и CPU эксперты занимают разные части банка;
- SSD-промахи учитываются последовательно;
- короткий контекст.

Формула:

\[
T\approx T_{fixed}+
\frac{W_{gpu}}{BW_{gpu}}+
\frac{W_{cpu}}{BW_{cpu}}+
\frac{W_{ssd}}{BW_{ssd}}+
T_{other}
\]

Результат:

| Модель | Доля экспертных весов в VRAM | Доля в RAM | Доля на SSD | Расчётная скорость |
|---|---:|---:|---:|---:|
| GPT-OSS-20B | 88,6% | 11,4% | 0% | ≈29 ток/с |
| Qwen3-30B-A3B | 55,2% | 44,8% | 0% | ≈24 ток/с |
| GPT-OSS-120B, NVMe 4.0 | 14,8% | 36,1% | 49,1% | ≈3,9 ток/с |
| GPT-OSS-120B, NVMe 3.0 | 14,8% | 36,1% | 49,1% | ≈2,1 ток/с |

Это сценарный расчёт. Я не считаю его подтверждённым прогнозом производительности будущего bfmoe.

На реальный результат повлияют:

- эффективность декодирования MXFP4;
- концентрация маршрутизации;
- чтение и передача данных с SSD;
- системный кэш Windows;
- количество синхронизаций;
- возможность перекрытия вычислений;
- тепловой режим накопителя.

---

## 18.4. Насколько важна частота попадания в кэш для GPT-OSS-120B

Активные эксперты требуют около 1,904 ГБ на токен.

Предположим, что остальная часть инференса занимает 40 мс, а NVMe обеспечивает 4,5 ГБ/с.

| Доля активных весов, читаемых с SSD | Чтение на токен | Время SSD | Общий сценарий |
|---:|---:|---:|---:|
| 100% | 1904 МБ | 423 мс | 2,2 ток/с |
| 50% | 952 МБ | 212 мс | 4,0 |
| 25% | 476 МБ | 106 мс | 6,9 |
| 10% | 190 МБ | 42 мс | 12,2 |
| 5% | 95 МБ | 21 мс | 16,4 |
| 1% | 19 МБ | 4,2 мс | 22,6 |
| 0% | 0 | 0 мс | 25,0 |

При уменьшении реальных промахов SSD до 5–10% даже очень крупная MoE становится интересной для интерактивной работы.

Но получить такую частоту попадания при наличии только половины экспертного банка в быстрой памяти можно лишь при достаточно концентрированной маршрутизации.

Для GPT-OSS-120B это обязательно нужно проверить на реальных задачах.

---

## 18.5. Роль двух NVMe

Моё предложение для описанного ПК:

| Накопитель | Роль |
|---|---|
| PCIe 4.0, 1 ТБ | Активные экспертные банки, bfpack, крупные модели |
| PCIe 3.0 | Исходные GGUF, менее горячие части, фоновые загрузки |
| Остальные SSD | Архив и резерв моделей |

При независимых путях PCIe можно испытать распределение банков между двумя NVMe пропорционально измеренной скорости.

Например, 4,5 + 2,2 ГБ/с дают расчётный агрегированный предел 6,7 ГБ/с.

Фактическая скорость может оказаться ниже из-за общей шины чипсета, конкуренции с другими устройствами и неравномерных запросов.

Программное распределение экспертов по файлам предпочтительнее обязательного RAID. Оно позволяет учитывать скорость каждого накопителя и сохранять переносимость исходной модели.

---

# 19. Граница универсальности архитектуры

Полной универсальности нельзя добиться добавлением одной таблицы имён тензоров. Современные модели различаются типом вычислений, состоянием, масками и порядком зависимостей.

Предлагаемая архитектура позволяет разделить стоимость добавления моделей на несколько уровней.

| Семейство | Что потребуется | Сложность |
|---|---|---|
| Llama, Qwen2, Qwen3 | Существующие стандартные операции | Низкая |
| Mixtral, Qwen3MoE | ExpertBank, routing | Низкая после общего MoE |
| Mistral с окнами | Per-layer mask и RoPE | Низкая |
| Gemma2 | Дополнительные нормы, GELU, softcap, масштабирование | Средняя |
| Gemma3 | Разные окна и позиционные параметры слоёв | Средняя |
| Phi-подобные | Частичный RoPE, особенности проекций и норм | Низкая–средняя |
| DeepSeek MoE | Shared experts, групповая маршрутизация | Средняя |
| DeepSeek MLA | Латентные состояния и специализированное внимание | Высокая |
| Mamba / SSM | Рекуррентное состояние, scan, свёртка | Высокая |
| Гибриды attention + recurrent | Смешанные состояния, расписание, новые ядра | Высокая |
| Vision-language | Vision encoder, проектор, позиции модальностей | Высокая |
| Encoder-decoder | Двунаправленные и cross-attention блоки | Высокая |
| Diffusion-модели | Другой цикл исполнения | За текущей границей |

Для ориентиров сложности я сверил:

- [Gemma2 в llama.cpp](https://github.com/ggml-org/llama.cpp/blob/master/src/models/gemma2.cpp);
- [DeepSeek2 и MLA](https://github.com/ggml-org/llama.cpp/blob/master/src/models/deepseek2.cpp);
- [Qwen3.5 и линейное внимание](https://github.com/ggml-org/llama.cpp/blob/master/src/models/qwen35.cpp);
- [гибридную память llama.cpp](https://github.com/ggml-org/llama.cpp/blob/master/src/llama-memory-hybrid.cpp).

## 19.1. Как добавить новую архитектуру

После реализации общего ядра порядок должен выглядеть так:

1. Зарегистрировать семейство в `arch/registry.rs`.
2. Описать ключи метаданных и соответствие тензоров.
3. Построить `ModelSpec`.
4. Проверить формы и поддерживаемые операции.
5. При необходимости добавить новый тип `Op`.
6. Создать его эталонное CPU-исполнение.
7. Добавить специализированное CUDA-исполнение.
8. Добавить тестовые GGUF и сверку с эталоном.

Если новая модель собирается исключительно из существующих операций, файлы `runtime`, `cpu`, `cuda` и `remote` не должны меняться.

Это основной критерий качества архитектурного рефакторинга.

---

## 19.2. Рекуррентные блоки

Для рекуррентных и гибридных моделей потребуется отдельная операция:

```rust
pub enum RecurrentOp {
    SsmScan(SsmSpec),
    DeltaNet(DeltaNetSpec),
    Conv1d(ConvSpec),
}
```

Самая сложная часть — состояния и их восстановление.

У KV можно логически уменьшить текущую длину. У рекуррентной модели предыдущие данные могли быть необратимо преобразованы в новое состояние.

Поэтому нужны:

- checkpoints;
- восстановление;
- повтор вычислений с контрольной точки;
- раздельные состояния каждой последовательности.

Эти требования следует заложить в `StateManager` сейчас.

## 19.3. MLA

MLA необходимо представлять отдельной конфигурацией внимания с собственной формой состояния.

В зависимости от реализации можно хранить компактное латентное представление вместо обычного K/V и использовать матричные преобразования при запросе.

На первом этапе допустима эталонная CPU-реализация с менее эффективной материализацией. Затем оптимизированное исполнение сжатого состояния.

## 19.4. Мультимодальность

Предлагаю разрешить несколько связанных графов в одной модели.

```text
Image → Vision Encoder → Projector ──┐
                                     │
Text  → Token Embedding ─────────────┤
                                     ▼
                            Sequence Assembly
                                     │
                                     ▼
                              Language Model
```

Результат визуального энкодера превращается в последовательность входных представлений с собственными позиционными параметрами.

Общий планировщик сможет назначить визуальный энкодер и языковую модель разным устройствам.

---

# 20. Найденные ошибки и слабые места текущего кода

Пути ниже отсчитываются от `crates/bflink-engine/src`, если не указано иначе.

## 20.1. Ошибки корректности

### 1. Неверные крайние значения масштаба MXFP4

**Приоритет P0.**

- `kernel.rs:20–23`
- `gpu/ptx.rs:593–597`
- `tensor.rs:279–286`

Сейчас:

```rust
f32::from_bits(u32::from(e.saturating_sub(1)) << 23)
```

Для `e = 0` и `e = 1` результат равен нулю.

В [ggml-impl.h](https://github.com/ggml-org/llama.cpp/blob/master/ggml/src/ggml-impl.h#L487-L505) используется специальная обработка субнормальных значений. В [ggml-quants.c](https://github.com/ggml-org/llama.cpp/blob/master/ggml/src/ggml-quants.c#L534-L550) она применяется при деквантизации MXFP4.

Корректная логика для используемой таблицы удвоенных E2M1:

```rust
fn mx_scale(e: u8) -> f32 {
    let bits = if e < 2 {
        0x0020_0000u32 << e
    } else {
        (u32::from(e) - 1) << 23
    };

    f32::from_bits(bits)
}
```

Та же семантика требуется в PTX.

Практическое влияние на обычные веса может быть ничтожным, но ошибка формата реальна.

Текущая генерация случайных MXFP4-блоков в `gpu/mod.rs:741–745` использует только порядки 122–129. Она не обнаруживает эту ошибку.

Более того, CPU-деквантизация и CUDA используют одинаковую ошибочную формулу, поэтому сравнение между ними само по себе её не выявит.

---

### 2. Тест gpt-oss фактически не использует CUDA

**Приоритет P0.**

`tests/llama_oracle.rs:296–302`

```rust
let mut session = Session::new(&model, 1, 4);
```

При этом в `tests/llama_oracle.rs:194–201` уже имеется вспомогательная функция `session(...)`, которая учитывает `BFLINK_DEVICE=cuda`.

Следовательно, текущий `gpt_oss_matches_llama_cpp` всегда проверяет CPU.

Перевести его на общий механизм создания сессий и добавить явные варианты:

```text
CPU
GPU all experts
GPU partial experts
GPU zero experts
```

Кроме того, число совпавших токенов в `:307–322` выводится, но не входит в условие успешности теста. Для F32 стоит сделать его обязательным критерием.

---

### 3. Игнорирование некоторых bias в CUDA FFN

**Приоритет P1.**

- `lib.rs:357–374`
- `gpu/mod.rs:451–489`

CPU использует gate bias и up bias независимо от вида активации.

CUDA применяет их только внутри ветки `swiglu_oai`.

При обычной активации `GATE` эти смещения не учитываются. Для нынешних основных Qwen-моделей это может не проявляться, но новая архитектура MoE с обычной SwiGLU и bias даст расхождение.

Исправить через явные свойства физической операции и тестовый MoE с bias.

---

### 4. Неполная проверка параметров RoPE и YaRN

**Приоритет P1.**

`model.rs:247–295`

Проверяется превышение `rope_dim > head_dim`, но отсутствуют полноценные проверки:

- чётности rotary dimension;
- положительности допустимой размерности;
- конечности и положительности коэффициентов масштабирования;
- корректности `freq_base`;
- корректности параметров YaRN.

Также флаг `known` слишком широко пропускает метаданные масштабирования при распознанном gpt-oss/YaRN.

Следует валидировать конкретные ключи и отклонять неизвестную семантику.

---

### 5. Параметры архитектуры могут молча интерпретироваться неправильно

**Приоритет P1.**

`model.rs:233–239,258–275,309–379`

Сейчас предполагаются:

- единый `head_dim` для K и V;
- единая ширина FFN;
- единый порядок RoPE для семейства;
- глобальное число экспертов;
- фиксированное чередование окон;
- один тип маршрутизации.

При добавлении новых архитектур это может привести как к отказу загрузки, так и к неправильным вычислениям.

Перейти к типизированному `LayerSpec`.

---

### 6. Арифметика смещений и размеров GGUF

**Приоритет P1.**

- `model.rs:105–120`
- `model.rs:207–211`
- `tensor.rs:245–257`
- `crates/bflink-gguf/src/lib.rs:62–63,356–378`

Есть `data_start + offset`, `start + size`, произведения размерностей и суммирование объёма без последовательного использования checked arithmetic.

Также отсутствует общая проверка пересекающихся диапазонов тензоров и неоднозначных повторяющихся имён.

Добавить проверяемую таблицу диапазонов в `TensorCatalog` до передачи данных в backend.

---

### 7. Восстановление после ошибки частичного CPU-forward

**Приоритет P1.**

- `lib.rs:129–140`
- `lib.rs:220–222`
- `serve.rs:631–635`

CPU записывает KV по мере обработки слоёв, а `past` обновляет после завершения всего forward.

Если проход оборвался паникой после частичного обновления состояния, позиция может не отражать фактическую длину всех буферов.

Дополнительно `truncate(0)` сразу возвращается при `past == 0`, что не гарантирует очистку частично заполненных буферов после сбоя первого прохода.

Ввести отдельные `reset()` и транзакционную фиксацию позиции.

---

## 20.2. Ошибки и ограничения памяти

### 8. Подсчёт размера экспертов копирует содержимое весов

**Приоритет P0 для загрузки больших моделей.**

- `gpu/mod.rs:267–274`
- `tensor.rs:59–70`

В `expert_bytes()` используется:

```rust
m.stored().2.len()
```

При этом `stored()` в ветке `Data::Raw` создаёт:

```rust
bytes.to_vec().into()
```

Для простого подсчёта размера происходит копирование данных каждого тензора.

На GPT-OSS-20B это означает суммарное чтение и копирование порядка 10 ГБ экспертных весов ещё до непосредственной подготовки GPU.

Это особенно вредно для mmap и моделей, превосходящих RAM.

Необходим отдельный метод:

```rust
fn storage_bytes(&self) -> usize;
```

И представление заимствованных байтов:

```rust
fn raw_bytes(&self) -> Option<&[u8]>;
```

---

### 9. Избыточное копирование при загрузке на GPU

`gpu/mod.rs:177–205`, `tensor.rs:59–70`

Для MXFP4 и Q8 сначала создаётся копия, затем ещё один буфер для переупаковки.

Переупаковку нужно выполнять непосредственно из исходного среза в повторно используемый выходной буфер.

---

### 10. Неточная оценка VRAM

`gpu/mod.rs:288–312,341–379`

```rust
let fixed = model.weight_bytes() - per_layer.iter().sum::<usize>();
```

Подсчёт не соответствует фактическому набору буферов CUDA.

Например:

- отдельный `token_embd` при наличии собственного `output` остаётся на CPU;
- scratch явно не включён в расчёт;
- некоторые векторы преобразуются в F32;
- возможны дополнительные расходы драйвера;
- отсутствуют точные требования будущих форматов repack.

При загрузке gpt-oss отдельная матрица токенов может составлять сотни мегабайт.

Поэтому существует вероятность, что фактический предел 22 слоя частично обусловлен консервативным подсчётом памяти. Это гипотеза, которую можно проверить без изменения математики.

Нужно рассчитывать VRAM непосредственно по `BufferPlan`.

Дополнительно учитывать бюджет Windows через [IDXGIAdapter3::QueryVideoMemoryInfo](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_4/nf-dxgi1_4-idxgiadapter3-queryvideomemoryinfo).

---

### 11. KV-кэш целиком выделяется для оконных слоёв

`gpu/mod.rs:291,341–347`

`lib.rs:220–222`

Размер окна влияет на чтение, но не уменьшает выделение KV.

Решение — `SlidingKv` с корректной обработкой микропачек и отката.

---

### 12. Жёсткий предел GUI в 16 ГБ

`serve.rs:136–161`

`crates/bflink-engines/src/bfmoe.rs:40–63`

`check_model()` отклоняет модели больше `16_000_000_000` байт.

Даже при наличии параметра `--max-gb` обычный путь запуска через GUI ограничивает поддержку крупных моделей.

Нужно разделить:

- размер файла;
- допустимый объём реального размещения;
- бюджет RAM;
- бюджет VRAM;
- разрешение использовать дисковое размещение;
- суммарную память кластера.

---

### 13. Не-Windows реализация mmap читает весь файл

`mapped.rs:94–112`

Ветка `cfg(not(windows))` использует `read_to_end`.

Для будущего Mac потребуется настоящее отображение файла через системный mmap или подходящую Rust-библиотеку.

---

### 14. Управление временем жизни ресурсов CUDA

`gpu/driver.rs:59–69,125–146,172–200,261–280`

Primary context удерживается через `cuDevicePrimaryCtxRetain`. Я не обнаружил симметричного освобождения контекста и выгрузки CUDA-модуля.

Для текущего короткоживущего процесса это может оставаться незаметным. При повторной загрузке моделей, нескольких устройствах и создании сессий возникнет риск накопления ресурсов.

Создать владельцев контекста и модуля через RAII. Модуль должен жить как минимум до завершения всех использующих его ядер.

---

## 20.3. Проблемы производительности

| Файл | Проблема | Исправление |
|---|---|---|
| `lib.rs:166–180` | Два клонирования активаций на слой | Arena и повторное использование |
| `lib.rs:213` | Углы RoPE вычисляются заново на каждом CPU-слое | Общая таблица углов |
| `lib.rs:237–239` | Выделение Vec для каждой головы | Scratch на поток |
| `lib.rs:288–295` | Вложенные Vec маршрутизации | Плоский RoutingBuffer |
| `lib.rs:311–318` | Параллелизм только по экспертам | Плитки эксперт × строки |
| `lib.rs:338–345` | Полная сортировка для top-k | Специализированный top-k |
| `pool.rs:84–89` | Вложенное распараллеливание становится последовательным | Плоский план задач |
| `tensor.rs:162–166` | Повторное квантование общего входа | PreparedInput |
| `tensor.rs:175–191` | Второй буфер и транспонирование | Запись в целевой layout |
| `gpu/mod.rs:502–543` | Цикл отдельных запусков экспертов | Indexed/Grouped kernels |
| `gpu/mod.rs:634–637` | Router возвращается на CPU | GPU TopK |
| `gpu/mod.rs:644–647` | Полностью последовательное CPU/GPU-исполнение | Асинхронная ветка |
| `gpu/mod.rs:678–687` | CPU embedding и подготовка углов | GPU lookup или подготовленные буферы |
| `gpu/mod.rs:693–700` | Возвращаются все логиты | Опциональный GPU sampling |
| `gpu/driver.rs:315–325` | Два временных Vec на запуск ядра | Подготовленные launch descriptors |
| `gpu/driver.rs:328–338` | Используется default stream | Явные очереди |
| `gpu/other.ptx:175–176` | Фиксированная shared memory по максимальной длине | Плиточное внимание |
| `gpu/other.ptx:253–264,298–309` | Последовательные редукции одним потоком | Warp/block reductions |
| `gpu/other.ptx:228–238` | Один поток последовательно считает весь dot-product | Кооперативная редукция |
| `serve.rs:69,128–131,631–655` | Один общий Mutex сессии | Планировщик запросов |
| `serve.rs:556–558` | На каждой части промпта вычисляются логиты | OutputMode::None для промежуточных частей |

Последний пункт особенно полезен для длинных промптов. Сейчас при каждом вызове `feed()` вычисляется LM Head, хотя промежуточные логиты затем перезаписываются.

---

## 20.4. Статистика E2 не отражает реальный гибрид

`lib.rs:154–158,266–283`

При переходе в GPU-ветку `Session::feed` сразу возвращает результат. Статистика CPU-маршрутизации не обновляется.

Поэтому `Stats.expert_calls`, `device_calls`, `remote_rounds` и `remote_bytes` недостаточны для исследования фактического GPU-размещения.

Кроме того, текущий расчёт сетевого объёма умножает размер активации на количество удалённых назначений. Если несколько экспертов токена находятся на одной машине, это завышает минимально необходимый трафик.

Нужно собирать статистику по уникальным сочетаниям:

```text
(step, token, layer, destination_node)
```

И отдельно учитывать число вычисленных экспертов.

---

# 21. Что я не принимаю из MISTRAL_REPORT.md

Отчёт полезен как предварительная инвентаризация. В нём есть несколько существенных неточностей.

| Утверждение Mistral | Моя оценка |
|---|---|
| Архитектуры llama.cpp находятся в `common/llama-arch.cpp` | Путь неверен. Актуальный файл находится в `src/llama-arch.cpp`, построители — в `src/models/` |
| `--moe-cache-mib` — кэш горячих экспертов в RAM | Неверно. Это GPU-кэш для экспертов, размещённых на CPU |
| RPC работает как загрузчик весов из локального GGUF по offset | Слишком упрощённо. RPC поддерживает удалённые буферы, передачу данных и графов |
| Достаточно ArchSpec и поведенческих флагов | Недостаточно для рекуррентных блоков, MLA и нестандартной топологии |
| Новая архитектура должна добавляться через переключатель в `Session::feed` | Именно этого следует избегать |
| Gemma2 почти сводится к одной записи | Потребуются дополнительные нормы, GELU, масштабирование, softcap |
| SentencePiece откроет Llama 3.x | Неверное обобщение. Llama 3 использует tiktoken BPE, что видно в [официальном токенизаторе Meta](https://github.com/meta-llama/llama3/blob/main/llama/tokenizer.py) |
| INT8 со шкалой в четыре раза компактнее F16 | Неверно. Выигрыш примерно 1,78–1,88 раза в зависимости от шкалы |
| 5,6 мс — готовое значение RTT | Измерено установление TCP-соединения |
| Сетевой E3 следует начинать с удалённых экспертов | Я бы начал с диапазона слоёв |
| Round-robin годится как основное размещение | Только как тестовая политика |
| 200 MMAC описывают вычисления gpt-oss на токен | Существенное занижение. Только эксперты всей модели требуют 2,389 GMAC |
| Причина двукратного отставания CPU доказана выделениями Vec | Выделения действительно есть, но их доля не измерена |
| GPU ещё не поддерживает частичное размещение | В текущей копии уже реализован `Session::on_gpu_split` |
| `llama_oracle` достаточно запустить обычным cargo test | Основные внешние сверки отмечены `#[ignore]` и требуют явного включения |

С утверждениями о пользе реестра архитектур, независимых сессий, пакетирования и кэша горячих экспертов я согласен.

Непроверенные описания SGLang, exo и prima.cpp из отчёта в основание проекта не закладывал.

---

# 22. Порядок внедрения для Claude Code

Основное правило переноса — изменять один механизм за раз и каждый раз сохранять возможность сравнения со старым исполнением.

## Этап 0. Зафиксировать численный эталон

**Изменения**

- Исправить тест gpt-oss, чтобы он действительно выбирал CUDA.
- Проверить JIT нового `multiply_mxfp4`.
- Добавить независимые тестовые значения MXFP4.
- Исправить крайние E8M0.
- Зафиксировать число фактических запусков, копирований и распределение времени.

**Проверки**

- `kernels_compile_on_this_machine`;
- `every_format_multiplies_like_the_unpacked_matrix`;
- `tests/gpu.rs`;
- `tests/forward.rs`;
- `gpt_oss_matches_llama_cpp`.

Пока новый MXFP4 не подтверждён, оставить возможность переключиться на предыдущую проверенную реализацию, если она доступна в рабочей истории агента.

---

## Этап 1. Отделить метаданные и веса

Ввести:

```text
TensorCatalog
TensorId
ModelSpec
LayerSpec
Architecture registry
```

Пока преобразовывать новое описание в старые структуры `Model` и `Layer`.

Сохранить старый forward без изменений.

Одновременно устранить копирование при вычислении `storage_bytes()`.

**Критерий:** идентичные логиты на существующих CPU- и GPU-тестах при неизменной математике.

---

## Этап 2. Сделать общий граф

Ввести:

```text
Graph
Node
Op
StateSpec
GraphBuilder
```

Построить граф для:

1. Qwen3.
2. Qwen3MoE.
3. GPT-OSS.
4. Llama и Qwen2.
5. Mixtral.

Сначала реализовать текстовое представление графа для диагностики.

Проверять:

- число слоёв;
- формы тензоров;
- количество KV-состояний;
- окна;
- параметры роутера;
- разновидность активации;
- наличие обязательных bias.

---

## Этап 3. Единый CPU-executor

Перенести существующие математические операции из `lib.rs` в CPU backend.

Сохранить `kernel.rs`, `tensor.rs`, `pool.rs`, `kquant.rs`.

Предоставить два пути на переходный период:

```text
legacy_cpu
planned_cpu
```

Оба получают одну модель, одинаковые входы и сравниваемые состояния.

**Критерий:** идентичные результаты при сохранённом порядке вычислений. После изменения порядка редукций использовать заранее установленный численный допуск.

---

## Этап 4. Единый CUDA-executor

Подключить существующие GPU-ядра к тому же графу.

Сначала без агрессивных слияний.

```text
LogicalGraph
   ├── CPU lowering
   └── CUDA lowering
```

На этом этапе `gpu/mod.rs` перестаёт самостоятельно определять математический порядок transformer-слоя.

Сравнить:

```text
legacy_gpu
planned_gpu
planned_cpu
llama.cpp
```

---

## Этап 5. Устройства и кластерный план

Ввести с самого начала проектирования `DeviceId`, `NodeId`, `StagePlan`, `LinkProfile`. На этом этапе реализовать их рабочее исполнение.

- Один локальный CPU.
- Локальный CPU и CUDA.
- Логическая удалённая машина в одном процессе.
- Worker через loopback TCP.
- Непрерывный диапазон слоёв.
- Отдельное хранение KV удалённого диапазона.

Первый сетевой вариант использует F32 и фиксированную раскладку.

**Критерий:** результаты локального и распределённого исполнения совпадают в установленных пределах, включая повторный вызов шага и `truncate`.

---

## Этап 6. Устранить горячие накладные расходы

- Arena scratch.
- Повторное использование `QVec`.
- GPU top-k.
- Групповые экспертные операции.
- Отсутствие скачивания router для полностью GPU-слоя.
- Отсутствие лишних логитов промежуточного prefill.
- Явные CUDA streams и события.

Каждую оптимизацию включать отдельным переключателем до завершения сравнений.

---

## Этап 7. Реальный гибрид CPU/GPU

Добавить три политики:

```text
WholeLayerExperts
StaticExpertMask
HotExpertMask
```

Реализовать:

- отправку CPU-задания;
- GPU-вычисления выбранных локальных экспертов;
- асинхронные буферы активаций;
- объединение после завершения обеих веток.

Проверить варианты с 0, 4, 8, 12, 16, 20, 22 и максимально доступным числом GPU-слоёв.

Для поэкспертного размещения использовать одинаковый бюджет VRAM, чтобы сравнение было корректным.

---

## Этап 8. Плиточные ядра и CUDA Graphs

Порядок реализации:

1. Q8 GEMM для Qwen3-0.6B.
2. Q8 small GEMM.
3. MXFP4 indexed GEMV.
4. MXFP4 grouped GEMM.
5. Q4_K и остальные K-кванты.
6. Плиточное attention.
7. CUDA Graphs для decode.

Qwen3-0.6B особенно удобна как контрольная модель — быстро загружается, целиком помещается в VRAM и имеет уже известный результат llama.cpp.

---

## Этап 9. Память и обслуживание нескольких сессий

- Общие веса на устройство.
- Несколько `Session`.
- Страничный KV.
- Sliding KV.
- F16 KV.
- Chunked prefill.
- Continuous batching.
- Ограниченный префиксный кэш.
- Контрольные точки для распределённых сессий.

---

## Этап 10. Управляемый SSD

- `PrefetchVirtualMemory`.
- Явный ограниченный RAM-кэш.
- Асинхронный `ReadFile`.
- Профилирование чтения экспертов.
- `bfpack`.
- Динамический VRAM-кэш.
- Распределение данных по двум NVMe.
- Отдельный эксперимент DirectStorage.

Не начинать с DirectStorage до измерений обычного асинхронного чтения.

---

# 23. Проверки и критерии приёмки

## 23.1. Существующие тесты

| Тест | Что подтверждает |
|---|---|
| `tests/forward.rs` | Эквивалентность разбиения промпта, размещение экспертов, состояния |
| `tests/gpu.rs` | GPU против CPU, гибридные конфигурации, длинная пачка и откат |
| `gpu/mod.rs` unit tests | Матричные операции для всех форматов |
| `kernel.rs` unit tests | AVX2 против переносимого исполнения |
| `llama_oracle::f32_models_match_llama_cpp` | Архитектурная корректность |
| `llama_oracle::quantized_models_match_llama_cpp` | Квантизованные варианты |
| `llama_oracle::gpt_oss_matches_llama_cpp` | Особенности gpt-oss после исправления выбора backend |
| `llama_oracle::real_model_matches_llama_cpp` | Настоящая Qwen3 |
| `llama_oracle::k_quants_unpack_like_llama_cpp` | Форматы K-квантов |
| `llama_oracle::tokenizer_and_template_match_llama_cpp` | Токенизация и шаблоны |
| `llama_oracle::chat_server_answers_like_llama_cpp` | Сквозной серверный путь |

Существующие проверки нужно сохранить. Вызывать внешние ignored-тесты явно.

### Команды для следующего агента

Привожу их как часть плана проверки. В этой сессии команды не выполнялись.

```powershell
cargo test -p bflink-engine
```

```powershell
cargo test -p bflink-engine --test llama_oracle -- --ignored --nocapture
```

```powershell
$env:BFLINK_DEVICE = "cuda"

cargo test --release -p bflink-engine --test llama_oracle `
    -- --ignored --nocapture
```

Для настоящих моделей использовать текущие `BFLINK_REAL_MODEL` и `BFLINK_REFERENCE_MODEL`.

Нельзя считать пропущенный тест успешной проверкой конкретного устройства.

---

## 23.2. Новые обязательные тесты

### Численные

- MXFP4 с каждым крайним порядком.
- Матрицы шириной 32, 64, 768, 2880, 4096.
- Пачки 1, 2, 3, 4, 5, 7, 8, 15, 16, 31, 32, 63, 64, 65.
- Одинаковые значения router для проверки разрешения ничьей.
- Top-k равный 1, 2, 4, 8.
- Совместная CPU/CUDA-аккумуляция.
- Экспертные bias при разных активациях.
- Отсутствие NaN и Inf.

### Состояния

- Окна на границе 127, 128, 129.
- Промпт больше кольцевого окна.
- `truncate` после вытеснения.
- Разные диалоги в одной пачке.
- Отмена во время исполнения.
- Частично завершённый forward.
- Переиспользование KV-блоков без утечки данных между сессиями.

### Кластер

- Диапазоны 1, 2, 6, 12 и 24 слоя.
- Несколько worker на localhost.
- Искусственная задержка 1, 3, 6 и 15 мс.
- Различные ограничения пропускной способности.
- Обрыв до исполнения.
- Обрыв после исполнения до ответа.
- Повторный ответ.
- Неверная версия модели.
- Неверный сертификат.
- Неожиданное уменьшение доступной памяти.
- Восстановление истории.

### Кэш

- Вытеснение используемого эксперта.
- Два запроса одного отсутствующего эксперта.
- Промах VRAM при готовом CPU-весе.
- Промах RAM с асинхронным чтением.
- Ошибка чтения и отмена.
- Повторное открытие несовместимого `bfpack`.

---

## 23.3. Профилирование

Нужен собственный отчёт `bfmoe bench`, который выдаёт структурированные измерения.

```text
Model
Backend
Plan revision
Context
Batch size
Threads
Resident weights
KV memory
Scratch memory

Decode tokens/s
Prefill tokens/s
Time to first token

Kernel launches/token
CPU wait time
GPU compute time
H2D bytes/token
D2H bytes/token

Router time
Expert time
Attention time
LM Head time

VRAM cache hit rate
RAM cache hit rate
SSD bytes/token
SSD wait time

Network exchanges/token
Network bytes/token
Network RTT p50/p95
Remote compute time
```

GPU-время измерять CUDA events. Общее время — монотонным системным таймером.

Отдельно фиксировать:

- холодный запуск;
- прогрев;
- установившуюся скорость;
- p50 и p95 времени токена;
- расход памяти;
- фактический размер контекста;
- совпадение численных результатов.

При сравнении с `llama-bench` одинаково учитывать выбор токена и возврат логитов. Текущий CLI bfmoe выполняет `argmax`, а эталонные показатели в документации указаны без выбора токена.

---

# 24. Целевые показатели проекта

Ниже инженерные цели, а не обещание производительности.

| Модель и режим | Сейчас | Ближайшая цель | Следующая цель |
|---|---:|---:|---:|
| Qwen3-0.6B Q8 CPU decode | 50–54 | 55–60 | На уровне эталона |
| Qwen3-0.6B Q8 CPU prefill | 150–170 | 220 | 280–320 |
| Qwen3-0.6B Q8 CUDA decode | 190 | 240–270 | 300–330 |
| Qwen3-0.6B Q8 CUDA prefill | 780 | 2000–3000 | 5000–7000 |
| GPT-OSS-20B CPU decode | 11–12 | 12–13 | 13–15 |
| GPT-OSS-20B CPU prefill | 25 | 30 | 36–40 |
| GPT-OSS-20B hybrid decode | 9,1 | 15–20 | 25–40 |
| GPT-OSS-120B RAM + SSD | Не проверено | Запуск и контроль памяти | 2–6 при умеренной локальности |

Для гибридной GPT-OSS-20B предполагаю, что достижение 25–40 ток/с является разумной исследовательской целью после оптимизации MXFP4 и всей цепочки MoE. Для подтверждения потребуется сравнение с llama.cpp на том же размещении и контексте.

Существующий критерий E4 сохранить — если результат ниже 50% llama.cpp при эквивалентном размещении и нет выигрыша по памяти, режим остаётся исследовательским.

Дополнительно я бы ввёл самостоятельный критерий для кластера:

> Кластер считается практически полезным, если он позволяет запустить модель, которая иначе не помещается, существенно увеличить доступный контекст, повысить суммарную пропускную способность либо ускорить одиночную генерацию с учётом сетевых расходов.

---

# 25. Окончательное решение для BlackFox Link

Я предлагаю закрепить следующие архитектурные инварианты.

1. **Один математический forward.** Все исполнители получают один логический граф.
2. **Архитектура определяется при загрузке.** Условия по имени семейства модели не попадают в горячий цикл.
3. **Размещение является частью компиляции плана.** CPU, CUDA и сеть используют общую модель устройств.
4. **У каждой машины собственные вычисления и память.** Удалённый узел самостоятельно готовит свои веса.
5. **MoE является групповой операцией.** Индивидуальный цикл вызовов экспертов сохраняется только как эталонный путь.
6. **KV и рекуррентные состояния принадлежат сессиям.** Веса разделяются между всеми запросами.
7. **Формат хранения отделён от формата исполнения.** GGUF остаётся универсальным источником.
8. **Кластер начинает работу с непрерывных диапазонов слоёв.** Поэкспертное распределение включается по измеренной выгоде.
9. **SSD используется как управляемый уровень хранения весов.** Промахи измеряются в байтах и времени на токен.
10. **Каждая оптимизация подтверждается численной сверкой и измерением скорости.**

## Что поручить Claude Code в первую очередь

Самый полезный первый цикл разработки я вижу таким:

```text
01. Исправить тесты CUDA gpt-oss и E8M0.
02. Проверить существующее новое ядро MXFP4.
03. Добавить профилирование времени по операциям.
04. Устранить копирование весов при подсчёте размера.
05. Пересчитать фактический VRAM-бюджет.
06. Ввести TensorCatalog, ModelSpec и Graph.
07. Добавить NodeId, DeviceId, StagePlan и StateSpec.
08. Перевести CPU и CUDA на единый граф.
09. Реализовать GPU top-k и grouped experts.
10. Подключить асинхронный CPU/GPU dispatch.
11. Проверить первый удалённый диапазон через bflink-wire.
12. По измерениям переходить к tiled GEMM и кэшированию.
```

**Главное преимущество будущего bfmoe я вижу в способности автоматически собирать исполняемую модель из доступных вычислительных ресурсов пользователя.** RTX 3060 выполняет выгодные для неё операции, Ryzen обслуживает подходящую часть экспертов, оперативная память хранит дополнительный банк, NVMe обеспечивает доступ к редко используемым весам, а ноутбук или Mac добавляют самостоятельные вычислительные этапы.

Такое ядро одновременно отвечает требованиям универсальности, локальной производительности, гибридной памяти и собственного кластерного режима BlackFox Link.
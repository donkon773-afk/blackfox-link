# BlackFox Link

**English** · [Українська](#українська)

BlackFox Link is a Windows desktop app that turns several of your own computers into one
local AI workstation. It runs a large language model split across a desktop PC and other machines
(laptops, spare PCs), manages the inference engines, and includes **BFCode**, a local coding and
document agent that works with your own models. No cloud and no central server are required.

Written in Rust with [egui](https://github.com/emilk/egui). No Python needed.

> **Status: experimental (0.2.0-dev).** Expect rough edges and breaking changes. The interface is
> in English, Ukrainian and Russian. The built-in agent instructions are mostly in Russian.

> [!NOTE]
> **🇬🇧 A note from the author**
>
> Hi to anyone who clicked the wrong link and ended up here. I'm a beginner "vibe coder" (lol) from Ukraine, and everything you see here is my new hobby, which I picked up in summer 2026. Fair warning: I build all of this mostly for my own needs. A random idea pops into my head, and I start hammering the keyboard like a maniac at night, while something explodes over the rooftops again.
>
> The big idea: an ecosystem for running and managing LLMs comfortably, using every method available, on a tight budget. Long story short, money's tight. Have you SEEN RAM prices?? :(
>
> I'm not chasing attention or stars, but I'll be glad if any of this turns out useful to someone.

<details>
<summary>🇺🇦 Від автора (українською)</summary>

Привіт тим, хто випадково натиснув не те посилання й опинився тут. Я «вайбкодер»-початківець (лол) з України, і все, що ви тут бачите, це моє нове захоплення, яким я займаюся з літа 2026 року. Одразу попереджаю: усе це я роблю насамперед під власні потреби. Приходить випадкова ідея, і я починаю маніакально гамселити по клавішах уночі, поки над дахом знову щось вибухає.

Головна ідея: екосистема для зручного запуску й керування LLM усіма доступними способами за обмеженого бюджету. Коротше, грошей мало. Ви взагалі бачили ціни на пам'ять?? :(

Я не женуся за увагою та зірочками, але буду радий, якщо мої напрацювання комусь знадобляться.

</details>

<details>
<summary>🇷🇺 От автора (на русском)</summary>

Привет тем, кто случайно нажал не ту ссылку и оказался здесь. Я начинающий «вайб-кодер» (лол) из Украины, и всё, что вы тут видите, это моё новое увлечение, которым я занимаюсь с лета 2026 года. Сразу предупреждаю: всё это я делаю в первую очередь под свои нужды. Приходит случайная идея, и я начинаю маниакально долбить по клавишам ночью, пока над крышей что-то опять взрывается.

Основная идея: экосистема для удобного запуска и управления LLM всеми доступными способами при ограниченном бюджете. Короче, денег мало. Вы вообще видели цены на память?? :(

Я не гонюсь за вниманием и звёздочками, но буду рад, если мои наработки кому-то пригодятся.

</details>

## Screenshots

Taken on a demo profile with a small local model (Qwen3-0.6B).

<table>
  <tr>
    <td align="center" valign="top"><a href="docs/screenshots/overview.png"><img src="docs/screenshots/overview.png" width="420" alt="Overview: this PC and connected machines"></a><br><sub>Overview: this PC and connected machines</sub></td>
    <td align="center" valign="top"><a href="docs/screenshots/launch.png"><img src="docs/screenshots/launch.png" width="420" alt="A running model and ready-made presets"></a><br><sub>A running model and ready-made presets</sub></td>
  </tr>
  <tr>
    <td align="center" valign="top"><a href="docs/screenshots/launch-parameters.png"><img src="docs/screenshots/launch-parameters.png" width="420" alt="llama.cpp parameters"></a><br><sub>llama.cpp parameters</sub></td>
    <td align="center" valign="top"><a href="docs/screenshots/parameter-help.png"><img src="docs/screenshots/parameter-help.png" width="420" alt="Built-in explanation of a parameter"></a><br><sub>Built-in explanation of a parameter</sub></td>
  </tr>
  <tr>
    <td align="center" valign="top"><a href="docs/screenshots/chat.png"><img src="docs/screenshots/chat.png" width="420" alt="Chat with the local model"></a><br><sub>Chat with the local model</sub></td>
    <td align="center" valign="top"><a href="docs/screenshots/models.png"><img src="docs/screenshots/models.png" width="420" alt="Local GGUF files and Hugging Face"></a><br><sub>Local GGUF files and Hugging Face</sub></td>
  </tr>
  <tr>
    <td align="center" valign="top"><a href="docs/screenshots/bfcode.png"><img src="docs/screenshots/bfcode.png" width="420" alt="BFCode, the local coding agent"></a><br><sub>BFCode, the local coding agent</sub></td>
  </tr>
</table>

## Features

**Machines and models**
- **Machines**: add a laptop or another PC, see its CPU, RAM, GPU and engine state, start and stop
  `rpc-server` remotely. Machines run the small `bf-agent` node. The agent is paired with the PC by a
  code that a person confirms on that machine.
- **One model on several computers**: llama.cpp `llama-server` on the PC plus `rpc-server` on the
  machines, or the built-in **bfmoe** engine (GGUF: llama, qwen2/3, qwen3moe, gpt-oss; CPU and CUDA).
- **Models**: local GGUF library with header metadata, Hugging Face search and resumable downloads.
- **Engines**: llama.cpp, bfmoe, ik_llama.cpp, ExLlamaV3 (TabbyAPI) and others. About 60 engine
  parameters, each with an explanation, presets and automatic tuning for your GPU memory.
- **Apps**: shows which BlackFox programs run on this PC and opens them.
- **Launch and chat**: one-click launch of the whole cluster, a chat with the running model,
  network and log views.

**BFCode agent**
- Works with code, documents (DOCX/PDF/PPTX/MD), spreadsheets (XLSX/CSV), text, images and archives.
- **Tools made for small local models**:
  - Files: `glob`, `grep` with context, `tree`, `outline` (functions and classes with line numbers),
    `read` with line ranges, edits by exact text or by line numbers.
  - Utilities: `calc` for exact arithmetic, `json_query`, `web_fetch`/`http`, `env_info`.
  - Tool-call dialects of local models (`{"tool":…,"arguments":…}`, `read_file`, `file_path`…) are
    normalised automatically.
- **61 built-in skills** (debug, refactor, write-tests, code-review, security-review, sql, regex,
  docx, xlsx, local-llm, …). A matching skill is picked automatically from the task text.
- **Plugins with scripts**: a folder with `plugin.json` and PowerShell (or any other) scripts. Fifteen
  built-in plugins provide 36 tools: code stats, TODO scanner, PC health (processes, ports, GPU,
  disks), git history, developer checks, linters, dependencies, SQLite, program logs, local API probe,
  GGUF metadata, Arma 3, Strata, Multi-Harness and text/encoding checks.
- **Agents**: explore, reviewer, analyst, writer, doc-editor and an **Arma 3** agent with its own
  knowledge pack (SQF, configs, missions, multiplayer, Eden, headless clients).
- **Connectors**: HTTP APIs described in `connectors.json`. llama.cpp, Ollama and LM Studio are
  built in; SearXNG and GitHub are ready-made templates. API keys come from environment
  variables (`${env:NAME}`).
- **MCP** servers (stdio and Streamable HTTP), hooks, project memory, `BFCODE.md` / `CLAUDE.md` / `AGENTS.md`
  instructions.
- **Permission modes**:
  - read-only actions run freely;
  - file edits, scripts of untrusted plugins and internet requests ask for confirmation unless
    you choose otherwise;
  - a "Plan" mode waits for your approval before changing anything.

## Security model

- `bf-agent` talks to Link over a Noise IK channel: the device code is the public key, so a machine
  can't be impersonated on the network. It accepts only private subnet addresses, and only after
  pairing.
- Roles:
  - *monitoring* is read-only;
  - *full access* runs actions only after confirmation on the machine;
  - *owner* runs actions without asking.

  There are no arbitrary commands. The owner's shell stays off until it is enabled on the machine
  itself.
- llama.cpp `rpc-server` has no authentication, so its port is opened only for the PC's address.
- Device keys are stored encrypted with Windows DPAPI for the current user.

## Requirements

- Windows 10 or 11, x64.
- To build: [Rust](https://rustup.rs) stable (tested with 1.100) and the MSVC toolchain (Visual Studio
  Build Tools).
- For inference: [llama.cpp](https://github.com/ggml-org/llama.cpp) binaries and GGUF models. The
  CUDA path of bfmoe needs an NVIDIA GPU and driver.

## Build and run

```powershell
git clone https://github.com/donkon773-afk/blackfox-link
cd blackfox-link
cargo build --release -p bflink-app -p bf-agent
.\target\release\bflink.exe
```

Tests: `cargo test --workspace`. Release package: `powershell -ExecutionPolicy Bypass -File link\scripts\release.ps1`
creates `dist\BlackFoxLink-<version>-win-x64.zip`, which includes `bf-agent.exe`.

**First machine**:
1. In Link, open **Machines** → *Add machine* → *Build package* and copy the zip to the machine.
2. On the machine, run `pair_agent.bat`. It shows the machine's address and code.
3. In Link, enter the code, send the request and pick a role.
4. On the machine, run `start_agent.bat` or `install_autostart.bat`.

## Repository layout

```
link/crates/
  bflink-app      the window: overview, machines, models, engines, launch, chat, BFCode, network, log
  bflink-code     BFCode agent: tools, skills, plugins, connectors, MCP, sessions
  bflink-core     configuration and shared types
  bflink-net      client for bf-agent nodes, device key, discovery by code
  bflink-setup    machine package builder and pairing wizard
  bflink-engines  llama.cpp and other engines, parameter registry, presets, auto-tuning
  bflink-engine   bfmoe inference engine (CPU / CUDA)
  bflink-gguf     GGUF header reader
  bflink-hf       Hugging Face search and downloads
  bflink-sys      PC information (CPU, RAM, GPUs)
crates/
  bf-agent        the machine node (Noise channel, pairing, machine actions)
  bf-core         device identity, Noise channel, protected storage
  bf-apps         manifests of BlackFox programs: discovery, state, launch
hub/crates/
  bf-proto        shared protocol contracts used by bf-agent
link/docs         design notes (bfmoe, cluster, hub connector); mostly in Russian
```

More detail (in Russian): [link/README.md](link/README.md).

## 🦊 BlackFox ecosystem

| Project | What it is |
|---|---|
| [BlackFox Link](https://github.com/donkon773-afk/blackfox-link) | Several PCs as one local AI workstation: one LLM across machines, plus the BFCode agent |
| [BlackFox AI Workstation](https://github.com/donkon773-afk/BlackFoxAI-public) | Web platform for a cluster of local LLMs: hub, node agents, PWA |
| [OnePC Plus](https://github.com/donkon773-afk/OnePC-Plus) | Links your Windows PCs: files, programs, shared compute, remote windows, AI agent |
| [BlackFox Multi-Harness](https://github.com/donkon773-afk/BlackFox-Multi-Harness) | Android remote for Claude Code, Codex, Antigravity and Mistral Vibe on your PC |
| [Antigravity Remote](https://github.com/donkon773-afk/Antigravity-Remote) | Archived. Unofficial Android client for Google Antigravity on your PC |

## License

[MIT](LICENSE)

---

## Українська

**BlackFox Link** — настільна програма для Windows, яка об'єднує кілька ваших комп'ютерів в одну
локальну робочу станцію для ШІ. Вона запускає велику мовну модель, розподілену між основним ПК та
іншими машинами (ноутбуками, запасними ПК), керує рушіями інференсу й містить **BFCode** — локального
агента для коду та документів, який працює з вашими власними моделями. Хмара й центральний сервер не
потрібні.

Написано на Rust з [egui](https://github.com/emilk/egui). Python не потрібен.

> **Стан: експериментальний (0.2.0-dev).** Можливі недоліки та несумісні зміни. Інтерфейс
> англійською, українською та російською. Вбудовані інструкції агента переважно російською.

### Можливості

**Машини й моделі**
- **Машини**: додайте ноутбук чи інший ПК, бачте його процесор, пам'ять, відеокарту та стан рушіїв,
  віддалено запускайте й зупиняйте `rpc-server`. На машинах працює невеликий вузол `bf-agent`.
  Вузол пов'язується з ПК за кодом, який людина підтверджує на самій машині.
- **Одна модель на кількох комп'ютерах**: `llama-server` з llama.cpp на ПК і `rpc-server` на машинах
  або власний рушій **bfmoe** (GGUF: llama, qwen2/3, qwen3moe, gpt-oss; CPU і CUDA).
- **Моделі**: локальна бібліотека GGUF з метаданими, пошук на Hugging Face і завантаження з докачуванням.
- **Рушії**: llama.cpp, bfmoe, ik_llama.cpp, ExLlamaV3 (TabbyAPI) та інші. Близько 60 параметрів
  із поясненнями, набори параметрів і автоматичний підбір під пам'ять відеокарти.
- **Програми**: видно, які програми BlackFox працюють на цьому ПК, і їх можна відкрити.
- **Запуск і чат**: запуск усього кластера однією кнопкою, чат із запущеною моделлю, мережа й журнал.

**Агент BFCode**
- Працює з кодом, документами (DOCX/PDF/PPTX/MD), таблицями (XLSX/CSV), текстами, зображеннями й архівами.
- **Інструменти для невеликих локальних моделей**:
  - Файли: `glob`, `grep` з контекстом, `tree`, `outline` (функції та класи з номерами рядків),
    `read` за діапазоном рядків, правки за точним текстом або за номерами рядків.
  - Утиліти: `calc` для точних обчислень, `json_query`, `web_fetch`/`http`, `env_info`.
  - Різні формати викликів інструментів від локальних моделей (`{"tool":…,"arguments":…}`,
    `read_file`, `file_path`…) приводяться до єдиного вигляду автоматично.
- **Вбудовані навички (скіли), 61**: debug, refactor, write-tests, code-review, security-review, sql,
  regex, docx, xlsx, local-llm… Відповідна навичка добирається автоматично за текстом завдання.
- **Плагіни зі скриптами**: тека з `plugin.json` і скриптами PowerShell (або будь-якими іншими).
  П'ятнадцять вбудованих плагінів дають 36 інструментів: статистика коду, пошук TODO, стан ПК (процеси,
  порти, відеокарта, диски), історія git, перевірки для розробника, лінтери, залежності, SQLite, журнали
  програм, перевірка локального API, метадані GGUF, Arma 3, Strata, Multi-Harness, текст і кодування.
- **Агенти**: explore, reviewer, analyst, writer, doc-editor та агент **Arma 3** з власною базою знань
  (SQF, конфіги, місії, мультиплеєр, Eden, headless-клієнти).
- **Конектори**: HTTP API, описані в `connectors.json`. llama.cpp, Ollama і LM Studio вбудовані;
  SearXNG і GitHub — готові шаблони. Ключі API беруться зі змінних середовища (`${env:NAME}`).
- **MCP**-сервери (stdio і Streamable HTTP), хуки, пам'ять проєкту, інструкції `BFCODE.md` / `CLAUDE.md` / `AGENTS.md`.
- **Режими дозволів**:
  - дії лише для читання виконуються вільно;
  - правки файлів, скрипти недовірених плагінів і запити в інтернет потребують підтвердження,
    якщо ви не оберете інакше;
  - режим «План» чекає вашого схвалення, перш ніж щось змінювати.

### Безпека

- `bf-agent` спілкується з Link каналом Noise IK: код пристрою — це відкритий ключ, тож підмінити
  машину в мережі неможливо. Вузол приймає лише адреси приватної підмережі й лише після пов'язування.
- Ролі:
  - *моніторинг* — лише читання;
  - *повний доступ* — дії лише після підтвердження на машині;
  - *власник* — дії без запитань.

  Довільних команд немає. Командний рядок власника вимкнено, доки його не ввімкнуть на самій машині.
- `rpc-server` з llama.cpp не має автентифікації, тому його порт відкривається лише для адреси ПК.
- Ключі пристроїв зберігаються зашифрованими через Windows DPAPI для поточного користувача.

### Вимоги

- Windows 10 або 11, x64.
- Для збирання: стабільний [Rust](https://rustup.rs) (перевірено на 1.100) і інструменти MSVC
  (Visual Studio Build Tools).
- Для інференсу: бінарні файли [llama.cpp](https://github.com/ggml-org/llama.cpp) і моделі GGUF. Для
  CUDA в bfmoe потрібні відеокарта NVIDIA й драйвер.

### Збирання й запуск

```powershell
git clone https://github.com/donkon773-afk/blackfox-link
cd blackfox-link
cargo build --release -p bflink-app -p bf-agent
.\target\release\bflink.exe
```

Тести: `cargo test --workspace`. Пакет випуску: `powershell -ExecutionPolicy Bypass -File link\scripts\release.ps1`
створює `dist\BlackFoxLink-<версія>-win-x64.zip`, разом із `bf-agent.exe`.

**Перша машина**:
1. У Link відкрийте **Машини** → «Додати машину» → «Зібрати пакет» і скопіюйте zip на машину.
2. На машині запустіть `pair_agent.bat`. Він покаже адресу й код машини.
3. У Link введіть код, надішліть запит і оберіть роль.
4. На машині запустіть `start_agent.bat` або `install_autostart.bat`.

### Будова репозиторію

Див. розділ [Repository layout](#repository-layout) вище.

### Ліцензія

[MIT](LICENSE)

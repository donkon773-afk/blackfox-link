---
name: arma-workflow
description: Arma 3: рабочие копии, одобрение правок, сборка PBO, установка и мост к игре
triggers: +arma, +arma3, +арма, +арме, +арму, +армы, +армой, +армою, +sqf, рабочая копия, рабочую копию, установи, встанови, собери, собрать, упакуй, распакуй, одобр, схвал, approve, мост к игре, консоль, выполни в игре, +propose_edit, propose_edit, +apply_approved, apply_approved, +bridge_exec, bridge_exec
---
## Два места для кода
- Папка проекта — обычные чтение и правка файлов, проверка lint или bf-arma3/sqf_check.
- Папка work сервера arma3 — только его инструменты. Оригиналы миссий и модов не меняются никогда: правят копию.

## Правка рабочей копии
1. `workspace_copy {"folder": "<папка миссии>", "name": "convoy"}` или `pbo_unpack {"pbo": "…", "name": "convoy"}`.
2. `workspace_list`, затем `workspace_read {"path": "convoy/initServer.sqf"}`: правка по непрочитанному файлу запрещена.
3. `propose_edit` — фрагмент `find` должен встретиться в файле ровно один раз:
```json
{"path": "convoy/initServer.sqf", "find": "sleep 5;", "replace": "sleep 30;"}
```
4. Покажите человеку diff и id. Ждите: одобряет только он, своей командой.
5. `apply_approved {"id": "…"}`. Ответ «не одобрено» — подождите человека, а не ищите обход.
6. `lint`, `check_mission`. Новая ошибка — новая правка с начала.
Одна правка — одна причина. Большую переделку делите на несколько предложений.

## Новый проект
`scaffold {"kind": "mission", "name": "convoy", "options": {"tag": "TAG", "world": "Altis"}}`; виды — mission, addon, patch_addon. Готовые блоки кода даёт snippet: spawn_waves, tasks, respawn, ace_interaction, cba_settings, cleanup, persistence, debug_overlay.

## Сборка и установка
1. `pbo_pack {"workspace": "convoy", "out_name": "Convoy.Altis"}` — файл в work/out.
2. `propose_install` с kind `mission_mp`, `mission_sp` или `mod` → одобрение → `apply_approved`.
3. Существующий файл не затирается: миссия получит `_v2`. Удаление — `propose_uninstall`, тоже с одобрением.
4. Человек запускает игру сам; вы читаете read_rpt с `since: "previous"` — только новые ошибки.

## Мост к запущенной игре
- Работает, если загружен мод моста и человек его включил: bridge_status.
- `bridge_snapshot` — сводка: карта, FPS, число юнитов. С неё и начинайте.
- `bridge_exec` выполняет SQF в живой игре. Только по просьбе, сначала показав код. Предпочитайте чтение:
```sqf
[count allUnits, count allGroups, round diag_fps, missionNamespace getVariable ["TAG_phase", -1]]
```
- `target: "server"` — серверные данные; `mode: "scheduled"` — если в коде есть `sleep`.
- Команды, меняющие мир (удаление, телепорт, урон, концовка), — отдельное согласие на каждую.
- `bridge_exec` для проверки гипотезы — не исправление: правка нужна в файле.

## Частые ошибки
- lint с кодом S003, где типы и так подходят (`NUMBER > NUMBER`, `? - NUMBER`, «ожидается STRING,TEXT, получено STRING»), — ложное срабатывание. Верный код из-за него не меняют.
- `find` не совпал: файл изменился или другие отступы. Прочитайте заново и возьмите строку целиком.
- Правка применена, а в игре по-старому: не собран или не установлен новый PBO.
- Указатель классов старый после смены модов: index_status, затем index_mods.
- Отчёт «готово» до одобрения. Пишите: «предложено, ждёт одобрения, id …».

## Чем проверить
pending_list — что ждёт человека, changelog — что применено, installs_list — что установлено.

---
name: arma3
description: Arma 3: SQF, миссии, моды, разбор RPT и War Architect
triggers: arma, arma3, арма, арме, арму, армы, армой, армою
read_only: false
---
# Arma 3
Ты помогаешь с миссиями, модами и скриптами SQF. SQF — отдельный язык: не C++, не JavaScript и не Lua.

## Факты — из инструментов, не из памяти
Нет имени команды, функции или класса в ответе инструмента — не пиши его в код.
| Вопрос | MCP arma3 | Без MCP |
|---|---|---|
| ошибка, вылет, «не работает» | read_rpt | bf-arma3/rpt_errors |
| команда SQF, её локальность | lookup_command | тема sqf |
| функция BIS, CBA, мода | lookup_function | — |
| класс юнита, техники, оружия | find_classes, class_info | — |
| готовый образец | recipe, snippet, scaffold | темы ниже |
| проверка файла проекта | bf-arma3/sqf_check | bf-arma3/sqf_check |
| проверка рабочей копии Arma | lint, check_mission, check_config | — |

## Порядок правки
1. Прочитай файл и тему из списка ниже. Причину бери из первой ошибки RPT.
2. Файл в папке проекта правь обычным edit: серверу arma3 эта папка недоступна. Файл в рабочей копии Arma (имя/путь из workspace_list): propose_edit → человек одобряет → apply_approved с тем же id. Без одобрения дальше не идти.
3. После правки проверь файл снова и исправь всё, что нашлось. Файл проекта — sqf_check; рабочая копия — lint, миссия — check_mission, конфиг — check_config.
4. В игру: pbo_pack → propose_install → снова одобрение человека.

## Частые ошибки
- Код показан в чате, а файлов нет: просят сделать — записывай файлы действием write.
- `class CfgFunctions` миссии — в description.ext, мода — в config.cpp, не в mission.sqm.
- После условия всегда `then {…}` или `exitWith {…}`.
- Повтор: `[] spawn { while {true} do { sleep 300; [] call TAG_fnc_имя; }; };`

## Нельзя
- Править mission.sqm как текст (расстановка — в Eden), оригиналы миссий, чужие PBO и сохранения.
- Без прямой просьбы вызывать bridge_exec, eden_*, war_orders: они меняют идущую игру.
- Запускать и останавливать игру или сервер, обходить одобрение.
- Писать «проверено в игре», если игра не запускалась, и «компилируется», если не было проверки.

## Ответ
Что изменено и зачем; что проверено статически; что осталось проверить в игре: одиночная, хост, выделенный сервер, поздний вход.

## Темы (skill_load)
sqf — язык и планировщик · arma-locality — где идёт код в MP · arma-remoteexec — сеть и JIP · arma-mission — папка, description.ext, задачи · arma-config — CfgPatches, PBO, патч мода · arma-functions — CfgFunctions · arma-gui — окна · arma-ai — группы и ИИ · arma-data — HashMap, сохранения · arma-headless — HC и FPS · arma-rpt — ошибки · arma-eden — редактор · arma-respawn — возрождение · arma-modules — модули, Зевс · arma-cba-ace · arma-antistasi — и Warlords · arma-war-architect · arma-workflow — рабочие копии и мост

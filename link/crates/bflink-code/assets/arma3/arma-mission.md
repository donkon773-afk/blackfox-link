---
name: arma-mission
description: Arma 3: папка миссии, description.ext, задачи, триггеры, маркеры, брифинг
triggers: +arma, +arma3, +арма, +арме, +арму, +армы, +армой, +армою, +sqf, мисси, місі, mission, сценари, брифинг, briefing, задани, завдан, триггер, тригер, trigger, маркер, marker, лобби, параметры миссии, концовк, cfgsounds, звук, bis_fnc_task, +description.ext, description.ext, +mission.sqm, +initplayerlocal, initplayerlocal, +initserver.sqf, initserver.sqf
---
## Папка
`Имя.Карта` (например, `Convoy.Altis`): `mission.sqm` (редактор Eden), `description.ext`, `initServer.sqf`, `initPlayerLocal.sqf`, `onPlayerRespawn.sqf`, `functions\fn_*.sqf`, `sounds\*.ogg`. Пути в скриптах — от корня миссии.
- Серверная логика — в `initServer.sqf`, клиентская — в `initPlayerLocal.sqf`. `init.sqf` идёт на всех машинах.
- `mission.sqm` правит только редактор: он часто двоичный, а счётчики и id связаны между собой.

## description.ext
Нужно всегда:
```cpp
author = "Автор";
onLoadName = "Конвой";
class Header { gameType = "Coop"; minPlayers = 1; maxPlayers = 10; };
respawn = 3;                 // 3 — BASE, нужен маркер respawn_west
respawnDelay = 15;
disabledAI = 1;              // пустые слоты не занимает ИИ
```
Только если об этом просили:
```cpp
respawnOnStart = -1; corpseManagerMode = 1; corpseLimit = 30;
class Params { class TAG_waves { title = "Волн"; values[] = {3, 5, 8}; texts[] = {"3", "5", "8"}; default = 5; }; };
class CfgSounds { sounds[] = {}; class TAG_alarm { name = "TAG_alarm"; sound[] = {"sounds\alarm.ogg", 1, 1}; titles[] = {}; }; };
class CfgDebriefing { class TAG_win { title = "Победа"; subtitle = ""; description = "Конвой дошёл."; }; };
```
Функции миссии объявляют здесь же: `class CfgFunctions { class TAG { class Ops { file = "functions"; class patrol {}; }; }; };` — это файл `functions\fn_patrol.sqf` и вызов `[] call TAG_fnc_patrol`.
После правки description.ext миссию в редакторе надо сохранить или перезагрузить.

## Задача, триггер, маркер — на сервере
```sqf
// initServer.sqf
private _waves = ["TAG_waves", 5] call BIS_fnc_getParamValue;
diag_log format ["[TAG] волн: %1", _waves];

private _pos = getMarkerPos "mrk_town";
private _m = createMarker ["TAG_mrk_target", _pos];
_m setMarkerTypeLocal "mil_objective";
_m setMarkerColorLocal "ColorRed";
_m setMarkerText "Город";                    // последняя глобальная команда рассылает всё

[west, "TAG_town", ["Зачистите город.", "Зачистить город", ""], _pos, "ASSIGNED", 1, true, "attack"] call BIS_fnc_taskCreate;

private _t = createTrigger ["EmptyDetector", _pos, false];   // false — только на сервере
_t setTriggerArea [200, 200, 0, false];
_t setTriggerActivation ["EAST", "NOT PRESENT", false];
// TAG_spawned ставит код спавна: пока врага нет, «NOT PRESENT» истинно сразу
_t setTriggerStatements ["this && {!isNil 'TAG_spawned'}", "['TAG_town', 'SUCCEEDED'] call BIS_fnc_taskSetState", ""];
```
- Владелец задачи: `true` — все, сторона, группа или юнит. Создавать один раз на сервере, зашедшие позже её увидят.
- Состояния: CREATED, ASSIGNED, SUCCEEDED, FAILED, CANCELED.

## Вражеский патруль — functions\fn_patrol.sqf
```sqf
params [["_marker", "patrol_1", [""]], ["_count", 4, [0]]];
private _pos = getMarkerPos _marker;
private _grp = createGroup [east, true];
for "_i" from 1 to _count do { _grp createUnit ["O_Soldier_F", _pos, [], 5, "FORM"] };
[_grp, _pos, 200] call BIS_fnc_taskPatrol;
```
Начало имени класса — сторона: `B_` west, `O_` east, `I_` independent, `C_` мирные. Повтор: в `initServer.sqf` `[] spawn { while {true} do { ["patrol_1"] call TAG_fnc_patrol; sleep 300 } };`.

## Игрок
```sqf
// initPlayerLocal.sqf
params ["_player", "_didJIP"];
_player createDiaryRecord ["Diary", ["Задача", "Займите <marker name='mrk_town'>город</marker>."]];
if (_didJIP) then { systemChat "Вы зашли в идущую миссию" };
```
Конец для всех, с сервера: `["TAG_win", true] remoteExecCall ["BIS_fnc_endMission", 0];`. Звук всем: `["TAG_alarm"] remoteExec ["playSound", 0];`.

## Частые ошибки
- Триггер с `true` срабатывает на каждой машине и N раз создаёт врагов: ставьте «только сервер» или локальный.
- Задача создана в `init.sqf` без `isServer` — дубли.
- `respawn_guerrila` пишется именно так, с одной `l`; неверное имя маркера — возрождение в углу карты.
- «addons missing» при загрузке: миссия помнит моды, чьи объекты стоят в редакторе. Удалите объекты в Eden, а не строку в файле.
- Имя папки без карты (`Convoy` вместо `Convoy.Altis`) — миссии нет в списке.

## Чем проверить
check_mission — вся папка, lint — отдельный файл, scaffold с kind mission — готовый каркас, recipe mission-structure.

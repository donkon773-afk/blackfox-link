---
name: arma-ai
description: Arma 3: группы и ИИ — создание, маршруты, поведение, навыки, патруль, очистка
triggers: +arma, +arma3, +арма, +арме, +арму, +армы, +армой, +армою, +sqf, ии, бот, враги, врагов, противник, отряд, группа, группу, группы, патрул, маршрут, вейпоинт, waypoint, спавн, spawn, волны, навык, экипаж, гарнизон, конвой, +createunit, createunit, +bis_fnc_spawngroup, bis_fnc_spawngroup, +taskpatrol, taskpatrol
---
## Правила
- ИИ создаёт сервер (или HC): `if (!isServer) exitWith {};`. Клиентский код даст копию от каждого игрока.
- Вражду определяет сторона группы, а не класс бойца.
- Классы берите из find_classes: имена у ванили, CUP и RHS разные.
- На сторону — не больше 288 групп, пустые тоже занимают место: `createGroup [east, true]` удалит группу сама.
- Команды поведения и навыков — там, где юнит локален; после передачи на HC повторите их.

## Отряд с маршрутом
```sqf
// TAG_fnc_attackGroup, сервер: отряд идёт от точки спавна к цели
params [["_from", [0, 0, 0], [[]]], ["_to", [0, 0, 0], [[]]]];
if (!isServer) exitWith { grpNull };
private _grp = [_from, east, ["O_Soldier_TL_F", "O_Soldier_AR_F", "O_Soldier_F", "O_Soldier_F"]] call BIS_fnc_spawnGroup;
_grp deleteGroupWhenEmpty true;
_grp setBehaviour "AWARE";
_grp setCombatMode "RED";
{
    _x setSkill ["aimingAccuracy", 0.25];
    _x setSkill ["spotDistance", 0.6];
} forEach units _grp;

private _wp = _grp addWaypoint [_to, 50];
_wp setWaypointType "SAD";
_wp setWaypointSpeed "NORMAL";
_wp setWaypointCompletionRadius 30;
{ _x addCuratorEditableObjects [units _grp, true] } forEach allCurators;   // видны Зевсу
_grp
```

## Техника с экипажем
```sqf
([getMarkerPos "mrk_spawn", 90, "O_MRAP_02_hmg_F", east] call BIS_fnc_spawnVehicle) params ["_veh", "_crew", "_vehGrp"];
[_vehGrp, getMarkerPos "mrk_area", 300] call BIS_fnc_taskPatrol;
```
Отдельно: `createVehicle` → `createVehicleCrew _veh` → `group effectiveCommander _veh`.

## Поведение
| Команда | Значения |
|---|---|
| `setBehaviour` | CARELESS, SAFE, AWARE, COMBAT, STEALTH |
| `setCombatMode` | BLUE (не стрелять), GREEN, WHITE, YELLOW, RED |
| `setSpeedMode` | LIMITED, NORMAL, FULL |
| `setWaypointType` | MOVE, SAD, HOLD, GUARD, GETIN, GETOUT, UNLOAD, CYCLE, LOITER |
- `disableAI "PATH"` — стоит, но стреляет: гарнизон. `disableAI "AUTOCOMBAT"` — не бросает движение под огнём.
- `BIS_fnc_taskPatrol` — случайный обход, `BIS_fnc_taskDefend` — занять оборону и пулемёты.
- Далёкие группы замораживает динамическая симуляция: `_grp enableDynamicSimulation true` (не для тех, кто должен ехать без игроков).

## Волны без лавины
```sqf
[] spawn {
    TAG_waveGroups = [];
    for "_i" from 1 to 5 do {
        TAG_waveGroups pushBack ([getMarkerPos "mrk_spawn", getMarkerPos "mrk_town"] call TAG_fnc_attackGroup);
        waitUntil {
            sleep 5;
            ({ ({ alive _x } count units _x) > 0 } count TAG_waveGroups) < 3
        };
    };
};
```

## Уборка
Трупы и обломки — `corpseManagerMode` и `wreckManagerMode` в description.ext. Своё: `deleteVehicleCrew _veh; deleteVehicle _veh;`, бойцы — `{ deleteVehicle _x } forEach units _grp;`, затем `deleteGroup _grp`.

## Частые ошибки
- `"O_Soldier_F" createUnit [_pos, _grp]` ничего не возвращает; берите `_grp createUnit ["O_Soldier_F", _pos, [], 0, "FORM"]`.
- Спавн в `[0, 0, 0]`: маркера нет или имя с опечаткой, `getMarkerPos` молча вернул ноль.
- Отряд стоит: группа удалена, нет сервера-владельца, поведение CARELESS или точка в воде.
- `spawn` на каждого бойца вместо одного цикла.
- 150 активных ИИ на сервере: FPS сервера падает, у всех рассинхрон — см. тему arma-headless.

## Чем проверить
find_classes, class_info, lookup_function BIS_fnc_spawnGroup, snippet spawn_waves, recipe ai-and-groups.

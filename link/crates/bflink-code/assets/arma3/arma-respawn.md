---
name: arma-respawn
description: Arma 3: возрождение — description.ext, точки, наборы снаряжения, тикеты, зритель
triggers: +arma, +arma3, +арма, +арме, +арму, +армы, +армой, +армою, +sqf, респаун, респавн, respawn, возрожд, відродж, тикет, тікет, ticket, точка сбора, после смерти, снаряжение после, зрител, spectator, +onplayerrespawn, onplayerrespawn, +cfgrespawninventory, cfgrespawninventory, +respawntemplates
---
## description.ext
```cpp
respawn = 3;                      // 0 нет, 1 птица, 2 на месте, 3 база, 4 группа, 5 сторона
respawnDelay = 20;
respawnOnStart = -1;              // -1 — на старте ничего; 0 — только скрипт; 1 — сразу возродить
respawnDialog = 0;
respawnTemplates[] = {"MenuPosition", "MenuInventory", "Tickets"};
class CfgRespawnInventory {
    class TAG_rifleman {
        displayName = "Стрелок";
        weapons[] = {"arifle_MX_F", "Binocular"};
        magazines[] = {"30Rnd_65x39_caseless_mag", "30Rnd_65x39_caseless_mag"};
        items[] = {"FirstAidKit"};
        linkedItems[] = {"V_PlateCarrier1_rgr", "H_HelmetB", "ItemMap", "ItemCompass", "ItemRadio"};
        uniformClass = "U_B_CombatUniform_mcam";
        backpack = "B_AssaultPack_mcamo";
    };
};
```
| Шаблон | Что делает |
|---|---|
| `MenuPosition` | выбор точки на карте |
| `MenuInventory` | выбор набора из `CfgRespawnInventory` |
| `Tickets` | вычитать тикет при смерти |
| `Counter` | отсчёт до возрождения |
| `Wave` | возрождение волнами |
| `Spectator`, `EndMission` | наблюдение; провал, когда погибли все |
Для одной стороны: `respawnTemplatesWest[] = {…};`, `respawnDelayWest`.

## Точки
- Маркеры в Eden: `respawn_west`, `respawn_east`, `respawn_guerrila` (с одной `l`), `respawn_civilian`; несколько — `respawn_west_1`, `respawn_west_2`.
- Или модуль `ModuleRespawnPosition_F`, или скрипт на сервере:
```sqf
// initServer.sqf
TAG_respawnBase = [west, getMarkerPos "mrk_base", "База"] call BIS_fnc_addRespawnPosition;
[west, "TAG_rifleman"] call BIS_fnc_addRespawnInventory;
[west, 50] call BIS_fnc_respawnTickets;
```
Убрать точку: `TAG_respawnBase call BIS_fnc_removeRespawnPosition;`. Подвижная точка — передайте объект (машину КШМ) вместо позиции.

## После возрождения
```sqf
// onPlayerRespawn.sqf — у самого игрока
params ["_newUnit", "_oldUnit", "_respawn", "_respawnDelay"];
private _loadout = missionNamespace getVariable ["TAG_loadout", []];
if (_loadout isNotEqualTo []) then { _newUnit setUnitLoadout _loadout };
if (!isNull _oldUnit) then { removeAllActions _oldUnit };
```
```sqf
// onPlayerKilled.sqf — запомнить снаряжение до смерти
params ["_oldUnit", "_killer", "_respawn", "_respawnDelay"];
TAG_loadout = getUnitLoadout _oldUnit;
```
- После смерти игрок — новый объект: `addAction` и `disableAI` повторите в onPlayerRespawn.sqf. Обработчики `addEventHandler`, добавленные там, где боец был локален, движок обычно переносит сам: второй раз добавите — сработают дважды. Проверьте это в игре.
- Зевсу после смерти куратора назначают снова на сервере, если владелец модуля не задан через UID.
- Задержка скриптом: `setPlayerRespawnTime 30;` — у игрока.

## Частые ошибки
- Возрождение в углу карты или в воде: нет маркера с точным именем или он с опечаткой.
- `MenuPosition` в списке, но точек нет: игроку негде появиться.
- `BIS_fnc_addRespawnPosition` вызвана на каждом клиенте — точки дублируются.
- `respawnOnStart = 1`: onPlayerRespawn.sqf выполнится и на старте, а `_oldUnit` тогда пуст.
- Боты в пустых слотах тоже возрождаются при типах 2–5: `disabledAI = 1`.

## Чем проверить
check_mission — классы наборов и шаблоны; lookup_function BIS_fnc_respawnTickets; snippet respawn. Проверка в игре: смерть, возрождение и поздний вход на сервере.

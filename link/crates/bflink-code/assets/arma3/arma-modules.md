---
name: arma-modules
description: Arma 3: модули Eden и Зевс — куратор скриптом, события, свой модуль в моде
triggers: +arma, +arma3, +арма, +арме, +арму, +армы, +армой, +армою, +sqf, модул, module, зевс, +zeus, zeus, zen, куратор, curator, мастер игры, game master, +modulecurator, +addcuratoreditableobjects, addcuratoreditableobjects
---
## Зевс в редакторе
Системы → Модули → Зевс → «Мастер игры» (`ModuleCurator_F`). Владелец — имя переменной юнита, UID игрока или `#adminLogged`. В «Аддонах» выберите все, включая неофициальные, иначе вещей модов в списке не будет.

## Зевс скриптом — только сервер
```sqf
// TAG_fnc_makeZeus: [игрок] remoteExecCall ["TAG_fnc_makeZeus", 2]
params [["_player", objNull, [objNull]]];
if (!isServer || {isNull _player}) exitWith {};
// право на Зевса проверяет сервер: иначе его возьмёт любой игрок
if !(getPlayerUID _player in (missionNamespace getVariable ["TAG_zeusUIDs", []])) exitWith {};
if (!isNull getAssignedCuratorLogic _player) exitWith {};
private _grp = createGroup sideLogic;
private _curator = _grp createUnit ["ModuleCurator_F", [0, 0, 0], [], 0, "NONE"];
_curator addCuratorAddons activatedAddons;
_curator addCuratorEditableObjects [vehicles + allUnits, true];
_player assignCurator _curator;
```
- Созданное потом добавляйте сразу после спавна: `{ _x addCuratorEditableObjects [units _grp, true] } forEach allCurators;` — на сервере.
- После возрождения владельца: `unassignCurator _curator; _newUnit assignCurator _curator;` — сервер. Модуль с UID делает это сам.
- Поставленное Зевсом локально у него: ИИ считает его компьютер, пока группу не передали серверу или HC.

## События Зевса — на его клиенте
```sqf
[] spawn {
    waitUntil { sleep 1; !isNull getAssignedCuratorLogic player };
    (getAssignedCuratorLogic player) addEventHandler ["CuratorObjectPlaced", {
        params ["_curator", "_entity"];
        [_entity] remoteExecCall ["TAG_fnc_onZeusPlaced", 2];
    }];
};
```
Есть также `CuratorGroupPlaced`, `CuratorObjectDeleted`, `CuratorWaypointPlaced`.

## Свой модуль в моде
```cpp
class CfgPatches {
    class TAG_zeus {
        units[] = {"TAG_ModuleHeal"};             // без этого модуля нет в Зевсе
        weapons[] = {};
        requiredVersion = 2.10;
        requiredAddons[] = {"A3_Modules_F_Curator"};
    };
};
class CfgFactionClasses {
    class TAG_modules { displayName = "Мои модули"; priority = 8; side = 7; };
};
class CfgVehicles {
    class Module_F;
    class TAG_ModuleHeal: Module_F {
        scope = 1; scopeCurator = 2;              // только Зевс; для редактора scope = 2
        displayName = "Вылечить";
        category = "TAG_modules";
        function = "TAG_fnc_moduleHeal";
        isGlobal = 1;                             // функция стартует везде, машину выберет проверка ниже
        isTriggerActivated = 0;
        curatorCanAttach = 1;                     // можно бросить на юнита
    };
};
```
```sqf
// TAG_fnc_moduleHeal
params ["_logic", "_units", "_activated"];
if (!_activated || {!local _logic}) exitWith {};   // модуль Зевса локален у Зевса
private _target = attachedTo _logic;
if (!isNull _target) then { _target setDamage 0 };
deleteVehicle _logic;
```
С модом ZEN проще, на каждом клиенте: `["Мои модули", "Вылечить", { params ["_posASL", "_object"]; _object setDamage 0 }] call zen_custom_modules_fnc_register;`.

## Частые ошибки
- Модуля нет в списке Зевса: класса нет в `units[]`, не та `scopeCurator` или аддон не разрешён модулю куратора.
- `assignCurator` у клиента: молча не работает.
- `addCuratorEditableObjects [allMissionObjects "All", true]` в цикле — рывки.
- `isGlobal = 0` — функция идёт только на сервере. Вместе с `if (!local _logic) exitWith {}` модуль Зевса не сделает ничего.
- `isGlobal = 1` без проверки `local _logic` — эффект повторится на каждой машине.
- С медициной ACE `setDamage 0` раны не лечит — тема arma-cba-ace.

## Чем проверить
find_classes с `parent: "Module_F"`, class_info, recipe zeus. Где выполняется функция модуля, проверяют в игре записью `diag_log`.

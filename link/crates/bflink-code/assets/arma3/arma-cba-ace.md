---
name: arma-cba-ace
description: Arma 3: CBA и ACE3 — события, XEH, настройки, меню взаимодействия, медицина, груз
triggers: +arma, +arma3, +арма, +арме, +арму, +армы, +армой, +армою, +sqf, cba, ace, ace3, асе, xeh, макрос, меню взаимодействия, interaction, медицин, addon options, настройки мода, +cba_a3, cba_a3, +cba_fnc, cba_fnc, +ace3, +ace_medical, ace_medical, +ace_interact, ace_interact, +ace_cargo, ace_cargo
---
## Зависимость
- Мод без них не живёт: `requiredAddons[] = {"cba_main"};` или `{"ace_main"}` (ACE сам требует CBA).
- Мод живёт и без них: проверяйте `isClass (configFile >> "CfgPatches" >> "ace_main")`.

## CBA: задержки без планировщика
```sqf
[{ hint "прошло 3 секунды" }, [], 3] call CBA_fnc_waitAndExecute;
[{ !isNil "TAG_ready" }, { systemChat "сервер готов" }, [], 60, { diag_log "[TAG] не дождались" }] call CBA_fnc_waitUntilAndExecute;
[{
    params ["_args", "_handle"];
    _args params ["_unit"];
    if (!alive _unit) exitWith { [_handle] call CBA_fnc_removePerFrameHandler };
    if (fuel vehicle _unit < 0.1) then { hintSilent "Мало топлива" };
}, 1, [player]] call CBA_fnc_addPerFrameHandler;
```

## CBA: события вместо своих remoteExec
```sqf
// подписка на каждой машине, лучше в preInit
["TAG_captured", { params ["_sector", "_side"]; systemChat format ["%1: %2", _sector, _side] }] call CBA_fnc_addEventHandler;
["TAG_captured", ["Порт", west]] call CBA_fnc_globalEvent;                     // всем
["TAG_captured", ["Порт", west]] call CBA_fnc_serverEvent;                     // серверу
["TAG_fuel", [TAG_truck, 1], TAG_truck] call CBA_fnc_targetEvent;              // где объект локален
["TAG_phase", [2], "TAG_phaseJip"] call CBA_fnc_globalEventJIP;                // и зашедшим позже
```

## CBA: настройки (preInit, на всех машинах)
```sqf
["TAG_enemyCount", "SLIDER", ["Врагов в волне", "От 5 до 50"], "Мой мод", [5, 50, 20, 0], 1] call CBA_fnc_addSetting;
["TAG_debug", "CHECKBOX", ["Отладка", ""], "Мой мод", false] call CBA_fnc_addSetting;
```
Значение — глобальная переменная с тем же именем. Предпоследний аргумент `1` — общая для всех, её задаёт сервер.

## XEH — код на класс
```cpp
class Extended_PreInit_EventHandlers {
    class TAG_main { init = "call compile preprocessFileLineNumbers '\tag\main\XEH_preInit.sqf'"; };
};
class Extended_Init_EventHandlers {
    class CAManBase { class TAG_unit { init = "_this call TAG_fnc_unitInit"; }; };
};
```

## ACE: меню — на каждом клиенте
```sqf
private _action = ["TAG_search", "Обыскать", "", {
    params ["_target", "_player"];
    [_player, _target] remoteExecCall ["TAG_fnc_search", 2];
}, { params ["_target", "_player"]; alive _player }] call ace_interact_menu_fnc_createAction;
[TAG_box, 0, ["ACE_MainActions"], _action] call ace_interact_menu_fnc_addActionToObject;
["CAManBase", 1, ["ACE_SelfActions"], _action, true] call ace_interact_menu_fnc_addActionToClass;
```
`0` — действие с объектом, `1` — с собой; последний `true` — и для наследников класса.

## ACE: готовые функции
| Нужно | Вызов |
|---|---|
| без сознания | `[_unit, true, 30] call ace_medical_fnc_setUnconscious` |
| рана | `[_unit, 0.5, "Body", "bullet"] call ace_medical_fnc_addDamageToUnit` |
| вылечить | `[_medic, _unit] call ace_medical_treatment_fnc_fullHeal` (внутренняя, может измениться) |
| положить в кузов | `["ACE_Wheel", _truck] call ace_cargo_fnc_loadItem` |
| место и размер груза | `[_truck, 20] call ace_cargo_fnc_setSpace`, `[_crate, 2] call ace_cargo_fnc_setSize` |
| арсенал | `[_box, true] call ace_arsenal_fnc_initBox` |

## Частые ошибки
- `setDamage 0` не лечит раны ACE, а `damage _unit` их не показывает.
- Подписка на событие позже самого события: она молча пропущена.
- Действие ACE добавлено на сервере — игроки его не увидят.
- `sleep` внутри обработчика CBA: там нет ожидания.
- Функция из памяти: у ACE имена меняются между версиями.

## Чем проверить
lookup_function — функции CBA с шапкой; функции ACE (`ace_*_fnc_*`) в указателе может не быть — ищите файл `fnc_имя.sqf` в аддоне и метку `Public: Yes`; recipe cba-ace; snippet ace_interaction и cba_settings.

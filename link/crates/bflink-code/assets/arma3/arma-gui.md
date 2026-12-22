---
name: arma-gui
description: Arma 3: окна, диалоги, кнопки и HUD — createDialog, ctrlCreate, RscTitles
triggers: +arma, +arma3, +арма, +арме, +арму, +армы, +армой, +армою, +sqf, диалог, діалог, dialog, окно, окна, вікно, кнопк, интерфейс, інтерфейс, меню, gui, ui, hud, список, экран, display, +createdialog, createdialog, +ctrlcreate, ctrlcreate, +rsctitles, rsctitles, +cutrsc, cutrsc
---
## Что выбрать
| Нужно | Чем |
|---|---|
| одна-две команды | `addAction` или `hint` |
| окно с курсором, вид задан заранее | класс в description.ext + `createDialog` |
| окно, где число строк заранее неизвестно | `createDisplay "RscDisplayEmpty"` + `ctrlCreate` |
| надпись поверх игры, без курсора | класс в `RscTitles` + `cutRsc` |
| вопрос «да/нет» | `BIS_fnc_guiMessage` (внутри `spawn`) |
Всё это работает только у игрока: код начинайте с `if (!hasInterface) exitWith {};`.

## Окно скриптом
```sqf
// TAG_fnc_openShop: список и кнопка «Купить»
if (!hasInterface) exitWith {};
private _display = (findDisplay 46) createDisplay "RscDisplayEmpty";
private _w = 0.4 * safeZoneW;
private _h = 0.5 * safeZoneH;
private _x0 = safeZoneX + (safeZoneW - _w) / 2;
private _y0 = safeZoneY + (safeZoneH - _h) / 2;

private _back = _display ctrlCreate ["RscText", -1];
_back ctrlSetPosition [_x0, _y0, _w, _h];
_back ctrlSetBackgroundColor [0, 0, 0, 0.8];
_back ctrlCommit 0;

private _list = _display ctrlCreate ["RscListBox", 1500];
_list ctrlSetPosition [_x0 + 0.01, _y0 + 0.01, _w - 0.02, _h - 0.08];
_list ctrlCommit 0;
{
    _x params ["_class", "_price"];
    private _name = getText (configFile >> "CfgVehicles" >> _class >> "displayName");
    private _row = _list lbAdd format ["%1 — %2", _name, _price];
    _list lbSetData [_row, _class];
} forEach [["B_MRAP_01_F", 300], ["B_supplyCrate_F", 50]];
_list lbSetCurSel 0;

private _buy = _display ctrlCreate ["RscButton", 1600];
_buy ctrlSetPosition [_x0 + 0.01, _y0 + _h - 0.06, _w - 0.02, 0.05];
_buy ctrlSetText "Купить";
_buy ctrlCommit 0;
_buy ctrlAddEventHandler ["ButtonClick", {
    params ["_ctrl"];
    private _disp = ctrlParent _ctrl;
    private _box = _disp displayCtrl 1500;
    private _class = _box lbData (lbCurSel _box);
    if (_class != "") then { [player, _class] remoteExecCall ["TAG_fnc_buy", 2] };
    _disp closeDisplay 1;
}];
```
Цену и право на покупку проверяет сервер в `TAG_fnc_buy`: окну клиента верить нельзя.

## Надпись на экране (HUD)
```cpp
import RscText;
class RscTitles {
    class TAG_hud {
        idd = -1;
        duration = 1e10;
        fadeIn = 0; fadeOut = 0;
        onLoad = "uiNamespace setVariable ['TAG_hud', _this select 0]";
        class controls {
            class Score: RscText {
                idc = 1000;
                x = "safeZoneX + 0.02"; y = "safeZoneY + 0.1"; w = 0.3; h = 0.05;
                text = "";
            };
        };
    };
};
```
```sqf
"TAG_hud" cutRsc ["TAG_hud", "PLAIN"];
((uiNamespace getVariable ["TAG_hud", displayNull]) displayCtrl 1000) ctrlSetText "Очки: 10";
```

## Правила
- Размеры — от `safeZoneX/Y/W/H`, иначе окно уедет на другом разрешении.
- После `ctrlSetPosition` обязателен `ctrlCommit 0`.
- Ссылки на окна и элементы храните в `uiNamespace` или ищите по `idc`: в `missionNamespace` они ломают сохранение.
- Базовые классы (`RscText`, `RscButton`) в description.ext подключают строкой `import RscText;`.
- Обработчики окна идут без ожидания: для `sleep` — `[] spawn {…};`.

## Частые ошибки
- `findDisplay 46` ещё пуст в начале миссии: `waitUntil { sleep 0.1; !isNull findDisplay 46 };`.
- `RscTitles` второй раз в том же файле затирает первый: сводите в один класс.
- Одинаковые `idc` в окне; `idc = -1` нельзя найти через `displayCtrl`.
- Перехват клавиш без `false` в конце обработчика глушит управление.

## Чем проверить
lookup_command по каждой команде `ctrl…`/`lb…`; lint. Вид и щелчки проверяет только человек в игре.

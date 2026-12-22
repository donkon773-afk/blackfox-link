---
name: arma-functions
description: Arma 3: CfgFunctions — объявить, вызвать и отладить функции миссии или мода
triggers: +arma, +arma3, +арма, +арме, +арму, +армы, +армой, +армою, +sqf, функци, функці, function, библиотек, preinit, postinit, compilefinal, компиляц, recompile, fn_, +cfgfunctions, cfgfunctions, +_fnc_, _fnc_
---
## Объявление
Миссия — в `description.ext`, мод — в `config.cpp`:
```cpp
class CfgFunctions {
    class TAG {                       // тег: функции будут TAG_fnc_<имя>
        class spawn {                 // раздел — только для порядка
            file = "functions\spawn"; // папка; в моде — "\tag\main\functions\spawn"
            class wave {};            // functions\spawn\fn_wave.sqf → TAG_fnc_wave
            class cleanup { postInit = 1; };
        };
        class core {
            file = "functions\core";
            class settings { preInit = 1; };
        };
    };
};
```
- Имя файла — `fn_<класс>.sqf`. Без `file` путь по умолчанию — `functions\<раздел>\fn_<имя>.sqf`.
- `preInit = 1` — до объектов, без ожидания (`sleep` нельзя). `postInit = 1` — после объектов, в планировщике, на каждой машине.
- `preStart = 1` — только в моде, при запуске игры.
- Функции есть на всех машинах сами: `publicVariable` для кода не нужен.

## Файл функции
```sqf
/*
    TAG_fnc_wave — волна противника у точки. Только сервер.
    0: позиция <ARRAY>, 1: число бойцов <NUMBER> (6), 2: сторона <SIDE> (east)
    Возвращает: <GROUP>, grpNull при ошибке
*/
params [["_pos", [], [[]], [2, 3]], ["_count", 6, [0]], ["_side", east, [east]]];
if (!isServer || {_pos isEqualTo []}) exitWith { grpNull };
private _grp = createGroup [_side, true];
for "_i" from 1 to _count do {
    private _unit = _grp createUnit ["O_Soldier_F", _pos, [], 10, "FORM"];
    // класс OPFOR в группе другой стороны: переводим явно
    if (side _unit != _side) then { [_unit] joinSilent _grp };
};
_grp
```
Вызов: `private _grp = [getMarkerPos "mrk_spawn", 8, east] call TAG_fnc_wave;`, на сервер — `[_pos, 8] remoteExec ["TAG_fnc_wave", 2];`.

## Правила
- `params` проверяет число, тип и умолчание: неверный тип — запись в RPT и значение по умолчанию.
- Одна функция — одно дело; сверху короткая шапка: что делает, где выполняется, аргументы, ответ.
- `call` возвращает значение; `spawn` — только хэндл.
- Массив приходит ссылкой: меняете на месте — меняется и у вызывающего. Копия — `+_arr`.
- `execVM` каждый раз читает и компилирует файл. Всё, что зовётся чаще раза, — в CfgFunctions.

## Правка без перезапуска
Функции защищены от замены. В миссии на время разработки поставьте в description.ext `allowFunctionsRecompile = 1;` и зовите `[] call BIS_fnc_recompile;`. Перед выпуском уберите. В моде нужен запуск с `-filePatching`, иначе — перепаковка PBO.

## Частые ошибки
- Функция равна nil: нет класса в CfgFunctions, опечатка в теге, файл не `fn_имя.sqf` или в нём синтаксическая ошибка. Смотрите RPT в момент загрузки.
- В моде `file` без ведущей черты или не тот `$PBOPREFIX$`: `Script … not found`.
- `sleep` в `preInit`: «Suspending not allowed in this context».
- Долгий `waitUntil` в `postInit` держит экран загрузки: внутри начните `[] spawn {…};`.
- Два мода с одинаковым тегом перекрывают друг друга: берите свой уникальный.
- Рекурсия без условия выхода; `exitWith` внутри `forEach` не выходит из функции.

## Чем проверить
lookup_function — чужие функции и их параметры; lint — файл; check_mission — все ли файлы из CfgFunctions на месте; read_rpt — загрузка; recipe functions-and-addons.

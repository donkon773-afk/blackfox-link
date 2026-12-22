---
name: sqf
description: Arma 3: язык SQF и планировщик — синтаксис, области видимости, sleep и spawn
triggers: +arma, +arma3, +арма, +арме, +арму, +армы, +армой, +армою, +sqf, sqf, скрипт, script, синтакси, цикл, params, private, foreach, sleep, spawn, планировщик, планувальник, scheduler, +waituntil, waituntil, +execvm, execvm, +suspending not allowed, suspending not allowed
---
## Язык
- Каждый оператор заканчивается `;`. Блок кода — `{…}`, это значение типа CODE: `if (a) then {…} else {…};`.
- `=` присваивает, `==` сравнивает. Строки: `==` без учёта регистра, `isEqualTo` — с учётом и для массивов.
- `else if` нет: вложите `if` в `else {…}` или берите `switch (true) do { case (a): {…}; default {…}; };`.
- Бинарные команды равноправны и читаются слева направо: `count _a > 0` верно, а аргумент из выражения берите в скобки: `(_a select 0) distance _b`.
- Результат блока — последнее выражение без `;`. `return` нет.
- `exitWith` выходит только из текущего блока: внутри `forEach` он прерывает цикл, а не функцию.
- Условие `&& {…}` со скобками считается лениво: `!isNull _u && {alive _u}`.
- Локальная переменная начинается с `_` и объявляется `private`. Глобальная — с вашим тегом: `TAG_score`.
- Кавычка внутри строки удваивается: `"он сказал ""да"""`.

## Функция-образец
```sqf
// TAG_fnc_nearestEnemy: ближайший враг в радиусе или objNull
params [["_unit", objNull, [objNull]], ["_radius", 300, [0]]];
if (isNull _unit) exitWith { objNull };
private _side = side group _unit;
private _found = (_unit nearEntities [["CAManBase"], _radius]) select {
    alive _x && {[side group _x, _side] call BIS_fnc_sideIsEnemy}
};
if (_found isEqualTo []) exitWith { objNull };
private _sorted = [_found, [], { _x distance _unit }, "ASCEND"] call BIS_fnc_sortBy;
_sorted select 0
```

## Два окружения
| Без ожидания (unscheduled) | С ожиданием (scheduled) |
|---|---|
| обработчики событий, триггеры, поле init, `preInit`, `remoteExecCall`, `isNil {…}` | `spawn`, `execVM`, `init.sqf`, `initServer.sqf`, `initPlayerLocal.sqf`, `postInit`, функция через `remoteExec` |
- В первом `sleep` и `waitUntil` дают «Suspending not allowed in this context»: оберните в `[] spawn {…};`.
- `call` наследует окружение вызывающего. Узнать своё — `canSuspend`.
- Все scheduled-скрипты делят около 3 мс на кадр. Сотня `spawn` тормозит друг друга: держите один цикл по массиву.
- Между двумя строками scheduled-кода может пройти кадр. Неделимый участок — `isNil {…};`.
```sqf
// цикл, который можно вызвать откуда угодно
TAG_fnc_loop = {
    params [["_delay", 5, [0]]];
    if (!canSuspend) exitWith { _this spawn TAG_fnc_loop };
    while { missionNamespace getVariable ["TAG_loopOn", true] } do {
        { if (fuel _x < 0.1) then { _x setVariable ["TAG_lowFuel", true] } } forEach vehicles;
        sleep _delay;
    };
};
[10] call TAG_fnc_loop;
waitUntil { sleep 1; !isNil "TAG_ready" };
```

## Частые ошибки
- `if (_a = 1)` вместо `==`; пропущенная `;` перед следующей строкой — ошибка показывает строку ниже.
- `_x` внутри вложенного `forEach` или `count` — уже другой элемент: сохраните внешний в `private _outer = _x;`.
- Переменная объявлена внутри `if {…}`, а читается снаружи: объявите `private` до блока.
- `spawn` возвращает хэндл, а не результат; внутри него не видны ваши `_переменные` — передайте их аргументами.
- `while {true}` без `sleep`; `waitUntil` без `sleep` проверяет условие каждый кадр.
- `select` с индексом больше длины массива — «Zero divisor»: сначала `count`.
- `onEachFrame` — один слот на всю миссию; берите `addMissionEventHandler ["EachFrame", {…}]`.
- `call compile` над данными игрока или профиля — запуск чужого кода; для данных есть `parseSimpleArray`.

## Чем проверить
lookup_command — синтаксис и локальность; lint или bf-arma3/sqf_check — скобки, `;`, `=` (S003 у lint с подходящими типами — ложная тревога); recipe scheduler — подробнее.

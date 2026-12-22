---
name: arma-data
description: Arma 3: данные в SQF — массивы, HashMap, строки, сохранение прогресса
triggers: +arma, +arma3, +арма, +арме, +арму, +армы, +армой, +армою, +sqf, массив, масив, array, hashmap, хэш, словар, строк, рядок, json, сохран, збереж, save, загрузить прогресс, прогресс, профиль, persistence, база данных, +profilenamespace, profilenamespace, +createhashmap, createhashmap, +parsesimplearray, parsesimplearray
---
## Массивы
```sqf
private _alive = allUnits select { alive _x && {side group _x == east} };   // отбор
private _names = _alive apply { name _x };                                  // преобразование
private _index = _alive findIf { _x distance player < 100 };                // номер или -1
private _hurt = { damage _x > 0.5 } count _alive;                           // сколько
private _near = [_alive, [], { _x distance player }, "ASCEND"] call BIS_fnc_sortBy;
{ diag_log format ["%1: %2", _forEachIndex, _x] } forEach _names;
```
- Массив — ссылка: `_b = _a` это тот же массив. Копия вместе с вложенными — `+_a`.
- `pushBack` добавляет на месте, `pushBackUnique` вернёт -1, если уже есть; `append` склеивает на месте; `_a - [5]` строит новый.
- `_a select 0` и `_a # 0` — одно и то же. Индекс равен длине — nil, больше — ошибка «Zero divisor».
- Нельзя удалять из массива внутри его же `forEach`: соберите новый через `select`.

## HashMap
```sqf
private _prices = createHashMapFromArray [["B_MRAP_01_F", 300], ["B_supplyCrate_F", 50]];
_prices set ["B_Soldier_F", 20];
private _price = _prices getOrDefault ["O_Soldier_F", 0];
if ("B_MRAP_01_F" in _prices) then { _prices deleteAt "B_MRAP_01_F" };
{ diag_log format ["%1 = %2", _x, _y] } forEach _prices;      // _x — ключ, _y — значение
```
- Ключи-строки различают регистр. Объект ключом быть не может: берите `netId _obj` или `_obj setVariable`.
- `get` без ключа даёт nil, и дальше «Undefined variable» — берите `getOrDefault`.
- Тоже ссылка: копия — `+_prices`.

## Строки
```sqf
private _parts = "alpha,bravo" splitString ",";     // разделитель — набор символов, а не слово
private _line = _parts joinString "; ";
private _num = parseNumber "12.5";                  // не число — 0
private _text = format ["%1 из %2", 3, 10];
```
`==` не различает регистр, `isEqualTo` — различает.

## Сохранение между запусками (сервер)
```sqf
// TAG_fnc_save
if (!isServer) exitWith {};
private _boxes = (missionNamespace getVariable ["TAG_boxes", []]) select { !isNull _x };
private _data = [
    ["version", 1],
    ["score", missionNamespace getVariable ["TAG_score", 0]],
    ["boxes", _boxes apply { [typeOf _x, getPosATL _x, getDir _x, damage _x] }]
];
missionProfileNamespace setVariable ["TAG_save", _data];
saveMissionProfileNamespace;
```
```sqf
// TAG_fnc_load
if (!isServer) exitWith {};
private _data = createHashMapFromArray (missionProfileNamespace getVariable ["TAG_save", []]);
if ((_data getOrDefault ["version", 0]) != 1) exitWith { diag_log "[TAG] сохранения нет или формат другой" };
TAG_score = _data getOrDefault ["score", 0];
TAG_boxes = (_data getOrDefault ["boxes", []]) apply {
    _x params ["_class", "_pos", "_dir", "_damage"];
    private _box = createVehicle [_class, _pos, [], 0, "CAN_COLLIDE"];
    _box setDir _dir;
    _box setPosATL _pos;
    _box setDamage _damage;
    _box
};
```
- Сохраняйте классы, позиции и числа: ссылки на объекты и группы после перезапуска бесполезны.
- `missionProfileNamespace` — отдельный файл миссии; `profileNamespace` — общий профиль, засорять его не стоит.
- Запись на диск дорогая: раз в несколько минут и при завершении, а не после каждого события.
- Номер версии в данных обязателен: старый формат читать вслепую нельзя.

## Частые ошибки
- `==` с массивами — ошибка типа: `isEqualTo`.
- `call compile` над сохранённой строкой — запуск чужого кода; `parseSimpleArray` принимает только данные.
- Данные из профиля игрока сервер проверяет сам: игрок может их подменить.
- Сохраняет клиент, а загружает сервер: это профили разных машин.

## Чем проверить
lookup_command по каждой команде (версия игры!), lint, recipe hashmaps-and-data, snippet persistence.

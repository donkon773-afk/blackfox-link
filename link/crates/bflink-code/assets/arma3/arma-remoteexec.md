---
name: arma-remoteexec
description: Arma 3: remoteExec, поздний вход (JIP) и CfgRemoteExec
triggers: +arma, +arma3, +арма, +арме, +арму, +армы, +армой, +армою, +sqf, jip, join in progress, поздно зашед, зашедш, вошедш, подключился позже, подключившихся, пізніше, по сети, сервер вызывает, на клиенте, +remoteexec, remoteexec, +cfgremoteexec, cfgremoteexec, +bis_fnc_mp, bis_fnc_mp
---
## Вызов
`[аргументы] remoteExec ["имя", цель, jip];` — имя функции или команды строкой.
| Цель | Где выполнится |
|---|---|
| `0` | везде |
| `2` | на сервере |
| `-2` | везде, кроме сервера (на хосте с игроком он сам не получит) |
| объект или группа | где они локальны |
| сторона, массив | у игроков стороны; у всех из списка |
| число | у машины с этим `clientOwner` |
- `remoteExec` запускает функцию в планировщике (можно `sleep`), `remoteExecCall` — сразу и без `sleep`.
- Без аргументов — пустой массив: `[] remoteExec ["TAG_fnc_x", 2];`.
- Бинарная команда: `[левый, правый] remoteExec ["команда", цель]`.
- `BIS_fnc_MP` устарела.
```sqf
["Конвой вышел"] remoteExec ["systemChat", 0];
[_unit, "PATH"] remoteExec ["disableAI", _unit];
[player, "ammo"] remoteExecCall ["TAG_fnc_request", 2];
[TAG_box, ["Открыть", { params ["_target", "_caller"]; [_target, _caller] remoteExecCall ["TAG_fnc_open", 2] }]]
    remoteExec ["addAction", 0, TAG_box];
```

## Поздний вход (JIP)
- Третий аргумент `true` — выполнить и у тех, кто зайдёт позже.
- Строка — свой номер записи: новый вызов с ним заменяет старый. Удалить: `remoteExec ["", "TAG_state"];`.
- Объект или группа — запись живёт вместе с ним. Так привязывают `addAction` к ящику.
- Одноразовое (звук, `hint`, вспышка) шлите без JIP, иначе каждый новый игрок получит старые события.
- Состояние лучше хранить переменной: `publicVariable` и `setVariable […, true]` доходят до зашедших сами.
```sqf
// сервер: состояние миссии, одна запись на всех зашедших позже
[TAG_phase] remoteExec ["TAG_fnc_showPhase", -2, "TAG_state"];
```

## Сервер не верит клиенту
```sqf
// TAG_fnc_request на сервере: вызвал ли владелец юнита и хватает ли запаса
params [["_unit", objNull, [objNull]], ["_what", "", [""]]];
if (!isServer || {isNull _unit}) exitWith {};
if (isRemoteExecuted && {remoteExecutedOwner != owner _unit}) exitWith {
    diag_log format ["[TAG] чужой запрос от %1", remoteExecutedOwner];
};
private _stock = missionNamespace getVariable ["TAG_stock", 0];
if (_what != "ammo" || {_stock <= 0}) exitWith {};
TAG_stock = _stock - 1;
publicVariable "TAG_stock";
```

## Белый список в description.ext
```cpp
class CfgRemoteExec {
    class Functions {
        mode = 1;   // 0 — запрещено, 1 — только список, 2 — всё (по умолчанию)
        jip = 1;
        class TAG_fnc_request { allowedTargets = 2; };    // 0 — любая цель, 1 — клиенты, 2 — сервер
        class TAG_fnc_showPhase { allowedTargets = 1; };
    };
    class Commands {
        mode = 1;
        class systemChat { allowedTargets = 0; };
    };
};
```
При `mode = 1` внесите всё, что зовёте удалённо, включая `BIS_fnc_*` и функции модов; отказ виден в RPT.

## Частые ошибки
- Имя без кавычек или блок кода вместо имени: `remoteExec [{…}, 0]` не работает. Код — в функцию из CfgFunctions.
- Функция есть только на сервере, а вызвана у клиента: объявляйте в CfgFunctions, тогда она есть у всех.
- `[…] remoteExec ["hint", 0, true]` в цикле — очередь JIP растёт без конца.
- Вызов из кода, который сам идёт на каждой машине: получится N×N выполнений. Оборачивайте в `if (isServer)`.

## Чем проверить
lookup_command remoteExec, lint, read_rpt с фильтром remoteExec. Поздний вход проверяют в игре: выйти в лобби и зайти снова.

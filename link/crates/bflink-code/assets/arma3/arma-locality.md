---
name: arma-locality
description: Arma 3: локальность в мультиплеере — где выполняется код и кому принадлежит объект
triggers: +arma, +arma3, +арма, +арме, +арму, +армы, +армой, +армою, +sqf, локальност, locality, мультиплеер, мультиплєєр, multiplayer, владелец, owner, рассинхрон, desync, у клиентов, у других игроков, только у хоста, выделенный сервер, выделенном сервере, dedicated, в сети, порядок инициализации, +isserver, isserver, +hasinterface, hasinterface, +publicvariable, publicvariable, +setowner, setowner
---
## Кто есть кто
| Проверка | Выделенный сервер | Хост | Клиент | HC | Одиночная |
|---|---|---|---|---|---|
| `isServer` | да | да | нет | нет | да |
| `hasInterface` | нет | да | да | нет | да |
| `isDedicated` | да | нет | нет | нет | нет |
HC — `!hasInterface && !isDedicated`. На выделенном сервере и HC `player` равен `objNull`.

## Локальность команды
lookup_command отвечает двумя парами букв:
- `AL` — аргумент обязан быть локальным (`setFuel`, `disableAI`, `addWeapon`), `AG` — любым.
- `EL` — эффект только здесь (`hint`, `addAction`, `systemChat`), `EG` — разойдётся всем (`setDamage`, `createVehicle`).
- `server` — работает только на сервере (`setGroupOwner`, `hideObjectGlobal`, `enableSimulationGlobal`).
Правило: `AL` — выполнить там, где объект локален; `EL` — на каждой машине, где нужен эффект; `AG EG` — один раз.

## Чей объект
- Созданное скриптом локально там, где создано. ИИ — у сервера или HC, а группа игрока-командира — у него.
- Машина переходит к игроку, севшему за руль: серверный `setFuel` на ней перестаёт работать.
- `local _obj` — проверка; `owner _obj` и `groupOwner _grp` — только на сервере.
- Обработчики `addEventHandler` при смене владельца не переезжают; `MPKilled` через `addMPEventHandler` срабатывает у всех.

## Пример: заправка по действию игрока
```sqf
// клиент: действие видно только здесь, поэтому добавляем его на каждом клиенте
if (hasInterface) then {
    TAG_depot addAction ["Заправить", {
        params ["_target", "_caller"];
        private _veh = vehicle _caller;
        if (_veh == _caller) exitWith { hint "Сядьте в машину" };
        [_veh, 1] remoteExec ["setFuel", _veh];   // туда, где машина локальна
    }];
};
```

## Переменные по сети
```sqf
if (isServer) then {
    TAG_phase = 2;
    publicVariable "TAG_phase";                       // всем и зашедшим позже
    TAG_depot setVariable ["TAG_stock", 100, true];   // третий аргумент — рассылка
};
```
Рассылайте по событию, а не в цикле: каждый вызов — трафик всем. Состояние хранит сервер, клиент его только показывает.

## Порядок запуска
1. Функции `preInit` на каждой машине. 2. Поля init объектов — на каждой машине, включая зашедших позже. 3. `initServer.sqf` — сервер, `initPlayerLocal.sqf` — клиент. 4. `postInit` и `init.sqf` — все.
Порядок между init-файлами не гарантирован: сервер в конце ставит `TAG_ready = true; publicVariable "TAG_ready";`, клиент ждёт `waitUntil { sleep 0.5; !isNil "TAG_ready" };`.

## Частые ошибки
- `createVehicle` или `createUnit` в `init.sqf` без `if (isServer)` — копия от каждой машины.
- `player` в серверном коде: берите `allPlayers` или параметры события.
- Одна логика и в `init.sqf` под `isServer`, и в `initServer.sqf` — выполнится дважды.
- Проверка только на хосте: там `isServer` и `hasInterface` истинны вместе и прячут ошибку. Нужен выделенный сервер и клиент.
- `setVariable […, true]` каждую секунду вместо одного раза при изменении.

## Чем проверить
lookup_command — пометка локальности; recipe multiplayer. Окончательно — только запуск на выделенном сервере.

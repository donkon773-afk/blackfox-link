---
name: arma-headless
description: Arma 3: headless client, FPS сервера и клиента, оптимизация скриптов
triggers: +arma, +arma3, +арма, +арме, +арму, +армы, +армой, +армою, +sqf, headless, hc, hc1, hc2, fps, фпс, производительн, продуктивн, performance, оптимиз, оптиміз, лагает, лаги, тормоз, гальму, динамическ, dynamic simulation, нагрузк, хедлесс, хэдлесс, +headless client, headless client, +setgroupowner, setgroupowner, +diag_codeperformance, diag_codeperformance
---
## Сначала измерить
```sqf
[] spawn {
    while { !isNil "TAG_perfLog" } do {
        diag_log format ["[TAG] fps %1, ИИ %2 (свои %3), групп %4, скрипты %5",
            round diag_fps, count allUnits, { local _x } count allUnits, count allGroups, diag_activeScripts];
        sleep 30;
    };
};
diag_codePerformance [{ allUnits select { side group _x == east } }, 0, 1000];   // мс на вызов
```
- Низкий FPS на сервере (админ в чате: `#monitor 5`) — ИИ и скрипты. Низкий только у игрока — дальность, объекты, графика.
- Выделенный сервер держит до 50 FPS; ниже 20 ИИ глупеет, а техника дёргается.

## Что обычно тормозит
| Плохо | Лучше |
|---|---|
| `allUnits`, `allMissionObjects` каждый кадр | раз в несколько секунд, результат — в переменную |
| `nearestObjects` с радиусом 2000 в цикле | `nearEntities` с нужными типами и меньшим радиусом |
| `spawn` на каждого бойца | один цикл по массиву |
| `waitUntil {…}` без `sleep` | `waitUntil { sleep 1; … }` |
| `setVariable […, true]` в цикле | рассылка при изменении |
| сотни триггеров с тяжёлым условием | один цикл на сервере или `setTriggerInterval` |
| `diag_log` каждый кадр | запись по событию |
Далёкие группы: `enableDynamicSimulationSystem true;` и `_grp enableDynamicSimulation true;`. Трупы и обломки — сборщик в description.ext.

## Headless client
HC — игра без экрана, на которую сервер перекладывает расчёт ИИ. Нужны: в Eden играбельный `HeadlessClient_F` с именем `HC1`; в server.cfg адреса в `headlessClients[]` и `localClient[]`; запуск игры с `-client -connect=<адрес> -port=<порт>` и тем же набором модов, что у сервера.
```sqf
// сервер: раз в минуту отдать HC пехотные группы без игроков
[] spawn {
    while { true } do {
        sleep 60;
        private _hcs = (entities "HeadlessClient_F") select { owner _x > 2 };   // занятые слоты
        if (_hcs isNotEqualTo []) then {
            {
                private _grp = _x;
                private _free = units _grp isNotEqualTo []
                    && {groupOwner _grp == 2}
                    && {(units _grp) findIf { isPlayer _x || {vehicle _x != _x} } == -1}
                    && {!(_grp getVariable ["TAG_noHC", false])};
                if (_free) then {
                    _grp setGroupOwner (owner (_hcs select (_forEachIndex mod count _hcs)));
                    sleep 0.2;
                };
            } forEach allGroups;
        };
    };
};
```
- `setGroupOwner` работает только на сервере и возвращает успех.
- После передачи не переезжают `addEventHandler`, `disableAI`, навыки и локальные переменные группы: повторите их на HC через `remoteExec […, _grp]`.
- Код, который командует группой, идёт туда, где она локальна: `[_grp, _pos] remoteExec ["move", _grp]`.
- HC вылетел — его ИИ вернётся на сервер: проверяйте владельца по кругу, как выше.
- Балансировщик должен быть один. Уже есть у режима, ACE или другого мода — свой не добавляйте.
- HC помогает, когда узкое место — процессор сервера. FPS игрока он не поднимает; запуск HC на ПК, где идёт и игра, и сервер, может замедлить всё.

## Частые ошибки
- HC не занял слот: не играбельный, нет адреса в server.cfg или другой набор модов.
- `if (!isServer)` как признак клиента: HC тоже не сервер. Для окон — `hasInterface`.
- Передача группы, которую скрипт в этот момент сажает в машину: посадка срывается.
- Замер «на глаз»: сравнивайте одинаковую сцену до и после, одно изменение за раз.

## Чем проверить
read_rpt (свои записи `[TAG]`), snippet debug_overlay, recipe performance. Выигрыш подтверждает только замер в игре.

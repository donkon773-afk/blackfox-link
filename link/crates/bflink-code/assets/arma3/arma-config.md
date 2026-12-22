---
name: arma-config
description: Arma 3: аддон и PBO — config.cpp, CfgPatches, наследование, патч чужого мода, подписи
triggers: +arma, +arma3, +арма, +арме, +арму, +армы, +армой, +армою, +sqf, мод, моддинг, аддон, addon, config.cpp, конфиг, cfgvehicles, cfgweapons, наследован, подпис, bikey, bisign, +cfgpatches, cfgpatches, +pbo, pbo, +requiredaddons, requiredaddons, +hemtt, hemtt, +pboprefix, pboprefix
---
## Состав мода
```text
@TAG_mod\mod.cpp
@TAG_mod\keys\tag.bikey
@TAG_mod\addons\tag_main.pbo + tag_main.pbo.<ключ>.bisign
исходник tag_main\: $PBOPREFIX$ (одна строка tag\main), config.cpp, functions\fn_*.sqf
```
Файл внутри PBO адресуют через префикс с ведущей чертой: `\tag\main\functions\fn_init.sqf`.

## config.cpp
```cpp
class CfgPatches {
    class TAG_main {                          // уникальное имя, на него ссылаются другие аддоны
        name = "TAG Main";
        author = "Автор";
        requiredVersion = 2.10;
        requiredAddons[] = {"A3_Functions_F"}; // после чего грузиться
        units[] = {"TAG_Truck"};               // иначе класса нет в Зевсе
        weapons[] = {};
    };
};
class CfgFunctions {
    class TAG {
        class main {
            file = "\tag\main\functions";
            class init { postInit = 1; };
        };
    };
};
class CfgVehicles {
    class B_MRAP_01_F;                         // внешнее объявление: класс уже есть
    class TAG_Truck: B_MRAP_01_F {
        scope = 2;                             // 2 — виден в редакторе, 1 — только скрипту, 0 — базовый
        scopeCurator = 2;
        displayName = "Штабная машина";
        maxSpeed = 90;
    };
};
```
Это не C++: после `}` класса всегда `;`, массив — `имя[] = {…}`, строки в двойных кавычках, `if` и функций нет.

## Правила
- `requiredAddons` задаёт порядок загрузки. Наследуете или меняете чужой класс — впишите CfgPatches его аддона (patch_info, class_info → declared_in).
- Зависимости: CBA — `"cba_main"`, ACE — `"ace_main"`. После всей ванили — `"A3_Data_F_Decade_Loadorder"`.
- Внешнее `class X;` не создаёт класс, а только ссылается на него.
- Вложенные `Turrets`, `HitPoints`, `AnimationSources` меняйте с их родителями: `class Turrets: Turrets { class MainTurret: MainTurret {…}; };` — и объявите эти родители внешне, иначе блок заменится целиком.

## Патч чужого мода
```cpp
class CfgPatches {
    class TAG_patch {
        units[] = {}; weapons[] = {};
        requiredVersion = 2.10;
        requiredAddons[] = {"A3_Soft_F_MRAP_01"};
    };
};
class CfgVehicles {
    class Car_F;
    class MRAP_01_base_F: Car_F { maxSpeed = 110; };   // тот же класс, тот же родитель, только новое свойство
};
```
- Родитель должен совпасть с исходным (class_info → inherits). Иначе в RPT `Updating base class A->B`, и класс теряет свойства.
- Чужой PBO не перепаковывают и не правят: только свой аддон рядом.

## Подписи
Пару ключей делает DSCreateKey из Arma 3 Tools, PBO подписывает DSSignFile. `.biprivatekey` никому не отдают, `.bikey` лежит в `keys` мода и сервера. Перепаковали PBO — подпишите заново; сервер с `verifySignatures = 2` не пустит без подписи.

## Частые ошибки
| RPT | Причина |
|---|---|
| `No entry 'bin\config.bin/CfgVehicles/X.scope'` | класса нет: опечатка или мод не загружен |
| `requires addon 'X'` | нет аддона из `requiredAddons` |
| `Updating base class A->B` | указан не тот родитель |
| `encountered instead of '='` | синтаксис: пропущены `;`, `[]` или кавычка |
| `Script \tag\… not found` | неверны `$PBOPREFIX$` или `file` |
Одно имя в CfgPatches у двух аддонов — `Conflicting addon` в RPT: оставьте одно.

## Чем проверить
scaffold с kind addon или patch_addon — каркас; check_config — классы, родители и зависимости; lint; hemtt_check, если установлен HEMTT; pbo_pack — сборка в рабочую папку. Поведение — только в игре.

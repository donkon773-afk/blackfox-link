//! Знания об Arma 3 и остальной встроенный набор: размеры под маленькие модели, выбор темы
//! по словам человека и отсутствие личных данных.

use std::path::{Path, PathBuf};
use std::sync::Once;

use bflink_code::arma;
use bflink_code::extensibility::{load_skills, load_subagents, match_skills, SkillDef};

/// Русский текст — около трёх знаков на токен: карточка не больше 900 токенов.
const CARD_CHARS: usize = 2700;
const TOPIC_CHARS: usize = 6000;

fn skills() -> Vec<SkillDef> {
    static HOME: Once = Once::new();
    let home = std::env::temp_dir().join(format!("bfcode-arma-{}", std::process::id()));
    HOME.call_once(|| {
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("BFLINK_HOME", &home);
    });
    load_skills(&home, false)
}

fn is_arma(name: &str) -> bool {
    name == "sqf" || name.starts_with("arma")
}

fn assets() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("assets")
}

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            files(&p, out);
        } else {
            out.push(p);
        }
    }
}

#[test]
fn card_and_topics_fit_small_models() {
    let skills = skills();
    let topics: Vec<&SkillDef> = skills.iter().filter(|s| is_arma(&s.name) && s.name != "arma3").collect();
    let on_disk = std::fs::read_dir(assets().join("arma3")).unwrap().count();
    assert_eq!(topics.len(), on_disk, "тема есть в папке, но не подключена в arma::SKILLS");

    let card = skills.iter().find(|s| s.name == "arma3").expect("карточка");
    assert!(card.instructions.chars().count() <= CARD_CHARS);
    for t in &topics {
        let n = t.instructions.chars().count();
        assert!((800..TOPIC_CHARS).contains(&n), "{}: {n} знаков", t.name);
        assert!(!t.description.is_empty() && !t.description.contains('\n'), "{}", t.name);
        assert!(t.triggers.iter().any(|x| x == "+arma") && t.triggers.iter().any(|x| !x.starts_with('+')), "{}", t.name);
        // модель находит тему по указателю в карточке
        assert!(card.instructions.contains(t.name.as_str()), "{} нет в указателе карточки", t.name);
    }
    let agent = load_subagents(&assets(), false).into_iter().find(|a| a.name == "arma3").expect("агент");
    assert!(!agent.system_prompt.contains("triggers:") && agent.system_prompt.chars().count() <= CARD_CHARS);
    assert!(arma::AGENT_MD.contains(agent.system_prompt.trim()));
}

/// Сервер появляется в реестре только по вызову `register`, и один раз.
#[test]
fn server_is_registered_only_on_request() {
    skills(); // задаёт временную домашнюю папку
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("arma_mcp")).unwrap();
    std::fs::write(dir.path().join("run_server.py"), "").unwrap();
    let was = std::env::var_os(arma::ENV_DIR);
    std::env::set_var(arma::ENV_DIR, dir.path());

    let before = arma::status(true);
    assert!(before.found.is_some() && !before.registered && before.reachable.is_none());
    assert_eq!(arma::register(), Ok(true));
    let after = arma::status(false);
    assert!(after.registered && after.reachable.is_none());
    assert_eq!(arma::register(), Ok(false), "второй раз настройки не трогаются");
    assert!(arma::save_dir(&dir.path().join("arma_mcp")).is_err());

    match was {
        Some(v) => std::env::set_var(arma::ENV_DIR, v),
        None => std::env::remove_var(arma::ENV_DIR),
    }
}

#[test]
fn every_skill_has_triggers_and_a_unique_name() {
    let skills = skills();
    let mut names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
    names.dedup();
    assert_eq!(names.len(), skills.len(), "повтор имени: поздний скилл закрыл бы ранний");
    for s in &skills {
        assert!(!s.triggers.is_empty() && s.instructions.trim().len() > 100, "{}", s.name);
        // регистр и пробелы: сравнение идёт со строчным текстом
        assert!(s.triggers.iter().all(|t| *t == t.to_lowercase() && t.trim_start_matches('+').len() > 1), "{}", s.name);
    }
}

#[test]
fn requests_choose_the_right_topic() {
    let skills = skills();
    let first = |text: &str| match_skills(&skills, text).first().map(|(_, s)| s.name.clone()).unwrap_or_default();
    for (text, want) in [
        ("Почему в арме юнит не лечится у других игроков, setDamage работает только у меня?", "arma-locality"),
        ("Как вызвать функцию у всех клиентов через remoteExec, чтобы сработало и для JIP?", "arma-remoteexec"),
        ("Сделай description.ext для кооператива в Arma 3", "arma-mission"),
        ("В арме ошибки в журнале RPT, посмотри последний лог", "arma-rpt"),
        ("Напиши config.cpp с CfgPatches для мода Arma", "arma-config"),
        ("Как зарегистрировать функции через CfgFunctions?", "arma-functions"),
        ("Нужен диалог с кнопками для Arma 3, RscButton", "arma-gui"),
        ("Настрой headless client для сервера армы", "arma-headless"),
        ("Настрой возрождение игроков с выбором точки в arma", "arma-respawn"),
        ("Сделай модуль Zeus для моего мода Arma 3", "arma-modules"),
        ("Как в ACE вылечить бойца из скрипта в арме", "arma-cba-ace"),
        ("Как работает Antistasi и её гарнизоны", "arma-antistasi"),
        ("Добавь событие в кампанию War Architect", "arma-war-architect"),
        ("Чем отличается spawn от call в SQF и где можно sleep", "sqf"),
        ("Проверь init.sqf: найди синтаксические ошибки и исправь их", "sqf"),
        ("Зроби в армі патруль для групи ботів", ""), // «в армі» — и «в армии»: без другого слова не Arma
        ("Зроби патруль ботів для Arma 3", "arma-ai"),
        ("Помилка в arma: скрипт не працює, ось лог", "arma-rpt"),
        ("Make a squad patrol with waypoints in Arma 3", "arma-ai"),
        ("arma error in expression undefined variable in my mission log", "arma-rpt"),
    ] {
        let got = first(text);
        if want.is_empty() {
            assert!(!is_arma(&got), "{text} -> {got}");
        } else {
            assert_eq!(got, want, "{text}: {:?}", match_skills(&skills, text).iter().take(4).map(|(n, s)| (n, &s.name)).collect::<Vec<_>>());
        }
    }
}

#[test]
fn unrelated_requests_do_not_load_arma() {
    let skills = skills();
    for text in [
        "Рассчитай арматуру для фундамента дома 6 на 8",
        "Напиши реферат об армии Украины в XX веке",
        "Скільки людей служить в армії?",
        "Сделай плагин для Obsidian",
        "Настрой сервер nginx и конфиг для сайта",
        "Функция возвращает не тот массив в JavaScript",
        "Replace the pharma table with a new one",
        "Почему падает с panic в main.rs?",
        "Создай диалог подтверждения в egui",
        "Собери миссию компании и ценности бренда",
        "Проверь лог сервера на ошибки",
        "Нарисуй маркер на карте в leaflet",
        "Командир роты написал рапорт, исправь ошибки",
        "Give the karma field a default value",
    ] {
        let hits: Vec<_> = match_skills(&skills, text).into_iter().filter(|(_, s)| is_arma(&s.name)).map(|(n, s)| (n, s.name.clone())).collect();
        assert!(hits.is_empty(), "{text}: {hits:?}");
    }
}

#[test]
fn new_general_skills_are_chosen_for_their_tasks() {
    let skills = skills();
    let first = |text: &str| match_skills(&skills, text).first().map(|(_, s)| s.name.clone()).unwrap_or_default();
    for (text, want) in [
        ("Вчера раньше работало, найди, какой коммит сломал сборку", "git-bisect"),
        ("Срочно: сервис лежит и не отвечает", "incident"),
        ("Перепиши промпт: маленькая модель путается в инструкциях", "prompt-for-small-models"),
        ("error[E0502]: cannot borrow `x` as mutable, borrow checker ругается", "rust-errors"),
        ("sqlite пишет database is locked", "sqlite"),
        ("Проверь, всё ли готово перед релизом: чек-лист релиза", "release-check"),
        ("Составь модель угроз для локального сервера", "threat-model"),
        ("Подготовь локализацию: перевод интерфейса на украинский", "i18n"),
    ] {
        assert_eq!(first(text), want, "{text}: {:?}", match_skills(&skills, text).iter().take(4).map(|(n, s)| (n, &s.name)).collect::<Vec<_>>());
    }
}

/// Набор публикуется вместе с программой: в нём не должно быть путей, адресов и имён чужого ПК.
#[test]
fn embedded_assets_hold_no_private_data() {
    let banned = [
        ("путь с буквой диска", r"(?i)(?:^|[^\\a-z0-9])[a-z]:[\\/]{1,2}[a-z0-9_%{][a-z0-9_ .%{-]"),
        ("папка пользователя", r"(?i)[\\/](?:users|home)[\\/][a-z0-9]"),
        ("адрес домашней сети", r"\b(?:192\.168|10\.\d{1,3}|172\.(?:1[6-9]|2\d|3[01]))\.\d{1,3}(?:\.\d{1,3})?\b"),
        ("почта", r"(?i)\b[a-z0-9._%+-]+@[a-z0-9-]+\.(?:com|net|org|ua|ru|io|me)\b"),
        ("имя компьютера", r"\b(?:DESKTOP|LAPTOP)-[A-Z0-9]{5,}\b"),
        ("ключ или токен", r"\b(?:sk-[A-Za-z0-9]{16,}|gh[pousr]_[A-Za-z0-9]{20,}|AKIA[A-Z0-9]{12,})\b"),
    ]
    .map(|(what, rx)| (what, regex::Regex::new(rx).unwrap()));
    // сам детектор должен срабатывать
    for (sample, what) in [
        (r"C:\Users\ivan\x", "путь с буквой диска"),
        (r#""D:\\Games""#, "путь с буквой диска"),
        ("E:/work", "путь с буквой диска"),
        (r"\Users\ivan", "папка пользователя"),
        ("192.168.0.7", "адрес домашней сети"),
        ("10.0.0.5", "адрес домашней сети"),
        ("ivan@mail.com", "почта"),
        ("DESKTOP-AB12CD3", "имя компьютера"),
    ] {
        assert!(banned.iter().any(|(w, rx)| *w == what && rx.is_match(sample)), "{sample}");
    }
    // имена этого компьютера и пользователя не вписаны в тест: они берутся из окружения сборки
    let local: Vec<String> = ["COMPUTERNAME", "USERNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .map(|v| v.to_lowercase())
        .filter(|v| v.len() > 3 && !["admin", "user", "administrator", "runneradmin", "root"].contains(&v.as_str()))
        .collect();

    let mut all = Vec::new();
    files(&assets(), &mut all);
    assert!(all.len() > 40);
    for p in all {
        let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        for (i, line) in text.lines().enumerate() {
            for (what, rx) in &banned {
                assert!(!rx.is_match(line), "{}:{}: {what}: {line}", p.display(), i + 1);
            }
            let low = line.to_lowercase();
            assert!(!local.iter().any(|n| low.contains(n.as_str())), "{}:{}: имя этого ПК", p.display(), i + 1);
        }
    }
}

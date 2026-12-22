//! Язык интерфейса не должен менять содержимое, которое видит модель. Отдельный файл:
//! язык — общее состояние процесса.

use bflink_code::Project;
use serde_json::json;

#[test]
fn file_names_and_lines_are_never_translated() {
    let dir = std::env::temp_dir().join(format!("bfcode-i18n-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::env::set_var("BFLINK_HOME", dir.join("home"));
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    // «Обзор» — строка интерфейса: в каталоге у неё есть перевод Overview
    std::fs::write(work.join("Обзор"), "Обзор\n").unwrap();
    bflink_i18n::set(bflink_i18n::Lang::En);
    assert_eq!(bflink_i18n::tr("Обзор"), "Overview");

    let mut p = Project::new(&work).unwrap();
    let mut run = |v| p.execute(&v, &mut |_, _| false, true).unwrap();
    let glob = run(json!({"action": "glob", "pattern": "*"}));
    assert!(glob.ends_with("\nОбзор") && !glob.contains("совпадений"), "{glob}");
    let grep = run(json!({"action": "grep", "pattern": "Обзор"}));
    assert!(grep.contains("Обзор") && !grep.contains("Overview"), "{grep}");
    let _ = std::fs::remove_dir_all(&dir);
}

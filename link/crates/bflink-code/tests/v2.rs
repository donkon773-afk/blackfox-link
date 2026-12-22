//! Тесты новых подсистем BFCode v2: сессии, вложения/архивы/документы/таблицы/изображения,
//! cron, QR-код, безопасность, политика computer use, Remote Control HTTP-сервер.

use std::fs;
use std::path::PathBuf;

use bflink_code::attachments::{
    classify, create_zip, create_zip_until, edit_image, extract_archive, extract_document_text, ingest_attachment,
    list_archive, read_spreadsheet_preview, write_document, write_spreadsheet, AttachmentKind,
};
use bflink_code::automation::{
    cron_matches, save_artifact, AppAccessLevel, ComputerPolicy, RemoteControlServer,
};
use bflink_code::git_ops::{security_scan_diff, suggest_branch_name};
use bflink_code::session::{export_transcript, EntryKind, ExportFormat, Session, SessionStore};
use bflink_code::{diff_stats, qr, split_diff_files};
use serde_json::json;

#[path = "common/tar.rs"]
mod tar;

#[test]
fn sessions_lifecycle_search_export_and_compact() {
    let tmp = tempfile::tempdir().unwrap();
    let mut store = SessionStore::open(tmp.path().join("sessions"));
    let id = store.create("Тестовый проект", None);
    {
        let s = store.get_mut(&id).unwrap();
        assert!(s.is_scratch());
        s.push_chapter("Исследование");
        for i in 0..8 {
            s.push(EntryKind::User, format!("Вопрос номер {i} про оптимизацию SQL"));
            s.push(EntryKind::Assistant, format!("Ответ номер {i} с разбором"));
        }
        let folded = s.compact_local(4);
        assert!(folded > 0);
        assert!(!s.compacted_summary.is_empty());
        assert_eq!(s.token_usage.compactions, 1);
    }
    store.save_by_id(&id).unwrap();

    // Поиск по всем транскриптам
    let hits = store.search("оптимизацию SQL");
    assert!(!hits.is_empty());

    // Экспорт в Markdown / HTML / JSON / Text
    let s = store.get(&id).unwrap();
    assert!(export_transcript(s, ExportFormat::Markdown).contains("Исследование"));
    assert!(export_transcript(s, ExportFormat::Html).contains("<!doctype html>"));
    assert!(export_transcript(s, ExportFormat::Json).contains("\"compacted_summary\""));
    assert!(export_transcript(s, ExportFormat::Text).contains("ГЛАВА"));

    // Перезагрузка с диска
    let reloaded = SessionStore::open(tmp.path().join("sessions"));
    assert!(reloaded.get(&id).is_some());
}

#[test]
fn scratch_save_to_permanent_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let mut s = Session::new("Без папки", None);
    let scratch = s.ensure_scratch();
    fs::write(scratch.join("draft.txt"), "Привет из черновика").unwrap();
    assert!(s.has_scratch_files());

    let dest = tmp.path().join("saved_project");
    let count = s.save_scratch_to(&dest).unwrap();
    assert!(count >= 1);
    assert!(!s.is_scratch());
    assert_eq!(
        fs::read_to_string(dest.join("draft.txt")).unwrap(),
        "Привет из черновика"
    );
    let _ = fs::remove_dir_all(&scratch);
}

#[test]
fn attachments_zip_and_zip_slip_blocked() {
    let tmp = tempfile::tempdir().unwrap();
    let src_dir = tmp.path().join("src");
    fs::create_dir_all(&src_dir).unwrap();
    let f1 = src_dir.join("notes.txt");
    fs::write(&f1, "hello archive").unwrap();
    let zip_path = tmp.path().join("pack.zip");
    assert_eq!(create_zip(&src_dir, &[f1.clone()], &zip_path).unwrap(), 1);
    let entries = list_archive(&zip_path).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "notes.txt");

    let out_dir = tmp.path().join("out");
    assert_eq!(extract_archive(&zip_path, &out_dir).unwrap(), 1);
    assert_eq!(fs::read_to_string(out_dir.join("notes.txt")).unwrap(), "hello archive");

    // Проверяем ingest и классификацию
    assert_eq!(classify(&zip_path).0, AttachmentKind::Archive);
    let att = ingest_attachment(&f1, &tmp.path().join("sess")).unwrap();
    assert_eq!(att.kind, "text");

    // Создаём злонамеренный ZIP с `../evil.txt` и убеждаемся, что распаковка отклоняет его.
    let bad_zip = tmp.path().join("evil.zip");
    {
        let file = fs::File::create(&bad_zip).unwrap();
        let mut w = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        w.start_file("../evil.txt", opts).unwrap();
        use std::io::Write;
        w.write_all(b"pwned").unwrap();
        w.finish().unwrap();
    }
    assert!(extract_archive(&bad_zip, &tmp.path().join("safe_dst")).is_err());
    assert!(!tmp.path().join("evil.txt").exists());
}

/// TAR распаковывается без `tar -x`: обычный — как раньше, а с записями, которые ведут в другие
/// файлы или не являются файлами, не распаковывается совсем.
#[test]
#[cfg(windows)]
fn tar_brings_only_plain_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let run = |args: &[&str]| assert!(std::process::Command::new("tar").current_dir(root).args(args).status().unwrap().success());
    let files = [("a.txt", "привет"), ("вложено/б в.txt", "б"), ("x link to y.txt", "имя как в списке ссылок")];
    for (rel, body) in files {
        let p = root.join("src").join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }
    for (name, how) in [("a.tar.gz", "-czf"), ("a.tgz", "-czf"), ("a.tar", "-cf"), ("a.tar.bz2", "-cjf")] {
        run(&[how, name, "src"]);
        let out = root.join(format!("out-{name}"));
        extract_archive(&root.join(name), &out).unwrap();
        for (rel, body) in files {
            assert_eq!(fs::read_to_string(out.join("src").join(rel)).unwrap(), body, "{name}: {rel}");
        }
    }

    let bad = root.join("bad.tar");
    let refused = |entries: &[tar::Entry], what: &str| {
        let mut list = vec![("ok.txt", b'0', "", &b"new"[..])];
        list.extend_from_slice(entries);
        fs::write(&bad, tar::tar(&list)).unwrap();
        let dst = root.join("dst");
        let e = extract_archive(&bad, &dst).expect_err(what);
        assert!(!dst.join("ok.txt").exists(), "{what}: {e}");
        e
    };
    // тип `1` — жёсткая ссылка, `2` — символьная, `3` и `4` — устройства, `6` — канал
    for (kind, what) in [(b'1', "hard"), (b'2', "sym"), (b'3', "chr"), (b'4', "blk"), (b'6', "fifo")] {
        let e = refused(&[("docs/notes.txt", kind, "ok.txt", b"")], what);
        assert!(e.contains("notes.txt"), "{what}: {e}");
    }
    for name in ["../up.txt", "/abs.txt", "C:/abs.txt"] {
        refused(&[(name, b'0', "", b"x")], name);
    }
    assert!(!root.join("up.txt").exists());

    // список mtree под именем TAR: `tar` взяла бы содержимое из любого файла диска
    fs::write(root.join("secret.txt"), "СЕКРЕТ").unwrap();
    let secret = root.join("secret.txt").to_string_lossy().replace('\\', "/");
    fs::write(&bad, format!("#mtree\n./x.txt type=file mode=0644 contents={secret}\n")).unwrap();
    let e = extract_archive(&bad, &root.join("dst")).unwrap_err();
    assert!(e.contains("не TAR") && !root.join("dst/x.txt").exists(), "{e}");
}

/// Архив проекта не уносит ключи, не включает сам себя и не портит прежний файл при остановке.
#[test]
fn new_archive_skips_closed_files_and_replaces_the_old_one_whole() {
    use std::sync::atomic::AtomicBool;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for (rel, text) in [("src/a.txt", "a"), ("src/.env", "KEY=1"), ("src/.git/config", "x"), ("src/deep/b.txt", "b"), ("src/id_rsa", "x")] {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    let (src, dst) = (root.join("src"), root.join("src/pack.zip"));
    // второй раз в папке уже лежит прежний архив
    for _ in 0..2 {
        assert_eq!(create_zip_until(root, std::slice::from_ref(&src), &dst, None).unwrap(), 2);
        let mut names: Vec<String> = list_archive(&dst).unwrap().into_iter().map(|e| e.name).collect();
        names.sort();
        assert_eq!(names, ["src/a.txt", "src/deep/b.txt"]);
    }
    let before = fs::read(&dst).unwrap();
    assert!(create_zip_until(root, std::slice::from_ref(&src), &dst, Some(&AtomicBool::new(true))).is_err());
    assert!(create_zip_until(root, &[src.clone(), root.join("нет")], &dst, None).is_err());
    assert_eq!(fs::read(&dst).unwrap(), before);
    assert_eq!(fs::read_dir(&src).unwrap().count(), 6, "временного файла не осталось");
    // Windows не различает регистр: архив по пути `SRC` лежит в той же папке
    #[cfg(windows)]
    for _ in 0..2 {
        assert_eq!(create_zip_until(root, std::slice::from_ref(&src), &root.join("SRC/Pack.ZIP"), None).unwrap(), 2);
    }
}

#[test]
fn csv_docx_xlsx_pdf_and_image_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();

    // CSV
    let csv_path = tmp.path().join("table.csv");
    write_spreadsheet(
        &csv_path,
        "Лист1",
        &[
            vec!["Имя".into(), "Сумма".into()],
            vec!["Тест".into(), "42".into()],
        ],
    )
    .unwrap();
    let prev = read_spreadsheet_preview(&csv_path, None, 10).unwrap();
    assert_eq!(prev.total_rows, 2);
    assert_eq!(prev.rows[1][1], "42");

    // PNG resize & grayscale
    let img_path = tmp.path().join("sample.png");
    let out_img = tmp.path().join("small.png");
    let img = image::RgbaImage::from_pixel(64, 48, image::Rgba([249, 115, 22, 255]));
    img.save(&img_path).unwrap();
    edit_image(&img_path, &out_img, &json!({"max_side": 32, "grayscale": true})).unwrap();
    assert_eq!(image::image_dimensions(&out_img).unwrap(), (32, 24));

    // Если есть Python с библиотеками, проверяем DOCX/XLSX/PDF.
    let docx = tmp.path().join("doc.docx");
    if write_document(&docx, "Отчёт", "# Заголовок\nПривет мир\n- пункт 1").is_ok() {
        let text = extract_document_text(&docx, 2000).unwrap();
        assert!(text.contains("Привет мир"), "{text}");
    }
    let xlsx = tmp.path().join("book.xlsx");
    if write_spreadsheet(
        &xlsx,
        "Данные",
        &[vec!["A".into(), "B".into()], vec!["10".into(), "20".into()]],
    )
    .is_ok()
    {
        let p = read_spreadsheet_preview(&xlsx, None, 10).unwrap();
        assert_eq!(p.total_rows, 2);
    }
    let pdf = tmp.path().join("report.pdf");
    if write_document(&pdf, "PDF Отчёт", "Проверка кириллицы в PDF").is_ok() {
        let text = extract_document_text(&pdf, 2000).unwrap();
        assert!(text.contains("кириллиц") || !text.trim().is_empty(), "{text}");
    }
}

#[test]
fn git_helpers_diff_cron_qr_policy_and_remote_auth() {
    assert_eq!(
        suggest_branch_name("bfcode/", "Починить вход в профиль"),
        "bfcode/pochinit-vhod-v-profil"
    );
    let diff = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-let x = 1;\n+let key = \"sk-secret12345\";\n";
    let st = diff_stats(diff);
    assert_eq!((st.files, st.added, st.removed), (1, 1, 1));
    assert_eq!(split_diff_files(diff).len(), 1);
    let findings = security_scan_diff(diff);
    assert!(findings.iter().any(|f| f.severity == "high"));

    // Cron: 2026-01-01 09:30:00 UTC = 1767259800
    assert!(cron_matches("30 9 * * *", 1_767_259_800));
    assert!(!cron_matches("0 10 * * *", 1_767_259_800));

    // QR-код
    let mat = qr::encode_matrix("http://192.168.0.10:47890/?token=0123456789abcdef0123456789abcdef").unwrap();
    assert!(mat.len() >= 29 && mat.len() == mat[0].len());

    // Computer Use per-app policy
    let pol = ComputerPolicy::default();
    assert_eq!(pol.access_for("chrome.exe"), AppAccessLevel::ReadOnly);
    assert_eq!(pol.access_for("powershell.exe"), AppAccessLevel::ClickOnly);

    // Artifact
    let art = save_artifact("test-sess", "Demo", "html", "<h1>Hi</h1>").unwrap();
    assert!(art.private && PathBuf::from(&art.path).is_file());

    // Remote Control требует токен
    let srv = RemoteControlServer::start(0, false, "super_secret_token_123456".into()).unwrap();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .into();
    let bad = agent
        .get(format!("http://127.0.0.1:{}/api/state", srv.port))
        .call()
        .unwrap();
    assert_eq!(bad.status().as_u16(), 401);
    let ok = agent
        .get(format!("http://127.0.0.1:{}/api/state?token=super_secret_token_123456", srv.port))
        .call()
        .unwrap();
    assert_eq!(ok.status().as_u16(), 200);
    srv.stop();
}

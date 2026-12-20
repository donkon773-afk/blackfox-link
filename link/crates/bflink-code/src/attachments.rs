//! Универсальная работа с вложениями: текст/код, фото и картинки, документы
//! (DOCX/PDF/PPTX/RTF/ODT/MD), таблицы (XLSX/CSV/TSV) и архивы (ZIP/TAR/TGZ).
//!
//! Базовая обработка идёт на чистом Rust (`zip`, `image`, `base64`, UTF-8/cp1251);
//! для богатого чтения и записи DOCX/XLSX/PDF/PPTX и конвертации редких форматов
//! картинок (WEBP/GIF/BMP) подключается встроенный Python-мост (если установлен Python).

use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD as B64, Engine};
use image::imageops::FilterType;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::session::AttachmentRef;
use crate::util::{clip_chars, decode_text_bytes, fmt_bytes, new_id, python_bin, run_cmd};

/// Максимальный размер файла вложения для копирования/чтения (64 МиБ).
pub const MAX_ATTACHMENT_BYTES: u64 = 64 * 1024 * 1024;
/// Максимум символов, извлекаемых в промпт модели из одного документа/таблицы.
pub const MAX_EXTRACT_CHARS: usize = 24_000;
/// Максимум файлов при распаковке архива (защита от zip-бомб).
pub const MAX_ARCHIVE_FILES: usize = 500;
/// Максимум суммарных байт при распаковке архива (128 МиБ).
pub const MAX_ARCHIVE_EXTRACT_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Text,
    Image,
    Document,
    Spreadsheet,
    Archive,
    Binary,
}

impl AttachmentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AttachmentKind::Text => "text",
            AttachmentKind::Image => "image",
            AttachmentKind::Document => "document",
            AttachmentKind::Spreadsheet => "spreadsheet",
            AttachmentKind::Archive => "archive",
            AttachmentKind::Binary => "binary",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AttachmentKind::Text => bflink_i18n::tr("Текст/Код"),
            AttachmentKind::Image => bflink_i18n::tr("Изображение"),
            AttachmentKind::Document => bflink_i18n::tr("Документ"),
            AttachmentKind::Spreadsheet => bflink_i18n::tr("Таблица"),
            AttachmentKind::Archive => bflink_i18n::tr("Архив"),
            AttachmentKind::Binary => bflink_i18n::tr("Двоичный"),
        }
    }
}

/// Определяет категорию и MIME-тип по расширению файла.
pub fn classify(path: &Path) -> (AttachmentKind, &'static str) {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" => (AttachmentKind::Image, "image/png"),
        "jpg" | "jpeg" => (AttachmentKind::Image, "image/jpeg"),
        "webp" => (AttachmentKind::Image, "image/webp"),
        "gif" => (AttachmentKind::Image, "image/gif"),
        "bmp" => (AttachmentKind::Image, "image/bmp"),
        "tif" | "tiff" => (AttachmentKind::Image, "image/tiff"),
        "ico" => (AttachmentKind::Image, "image/x-icon"),
        "svg" => (AttachmentKind::Text, "image/svg+xml"),
        "pdf" => (AttachmentKind::Document, "application/pdf"),
        "docx" => (
            AttachmentKind::Document,
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ),
        "doc" => (AttachmentKind::Document, "application/msword"),
        "pptx" => (
            AttachmentKind::Document,
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        ),
        "odt" => (AttachmentKind::Document, "application/vnd.oasis.opendocument.text"),
        "rtf" => (AttachmentKind::Document, "application/rtf"),
        "epub" => (AttachmentKind::Document, "application/epub+zip"),
        "xlsx" => (
            AttachmentKind::Spreadsheet,
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ),
        "xls" => (AttachmentKind::Spreadsheet, "application/vnd.ms-excel"),
        "csv" => (AttachmentKind::Spreadsheet, "text/csv"),
        "tsv" => (AttachmentKind::Spreadsheet, "text/tab-separated-values"),
        "ods" => (AttachmentKind::Spreadsheet, "application/vnd.oasis.opendocument.spreadsheet"),
        "zip" => (AttachmentKind::Archive, "application/zip"),
        "tar" => (AttachmentKind::Archive, "application/x-tar"),
        "gz" | "tgz" => (AttachmentKind::Archive, "application/gzip"),
        "7z" => (AttachmentKind::Archive, "application/x-7z-compressed"),
        "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "cpp" | "h" | "hpp" | "cs" | "go"
        | "java" | "kt" | "swift" | "sqf" | "sqm" | "sql" | "sh" | "bat" | "ps1" | "html"
        | "htm" | "css" | "scss" | "xml" | "json" | "jsonl" | "yaml" | "yml" | "toml" | "ini"
        | "cfg" | "md" | "markdown" | "txt" | "log" | "tex" | "bib" | "cmake" | "gradle" => {
            (AttachmentKind::Text, "text/plain")
        }
        _ => {
            if let Ok(mut f) = File::open(path) {
                let mut buf = [0u8; 512];
                if let Ok(n) = f.read(&mut buf) {
                    if n > 0 && !buf[..n].contains(&0) {
                        return (AttachmentKind::Text, "text/plain");
                    }
                }
            }
            (AttachmentKind::Binary, "application/octet-stream")
        }
    }
}

/// Строка архива для предпросмотра.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveEntry {
    pub name: String,
    pub size: u64,
    pub compressed: u64,
    pub is_dir: bool,
}

/// Декодированное RGBA-изображение (для миниатюр в `egui` без лишних зависимостей).
#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Предпросмотр таблицы (CSV/TSV/XLSX).
#[derive(Debug, Clone, Default)]
pub struct SheetPreview {
    pub sheets: Vec<String>,
    pub active_sheet: String,
    pub rows: Vec<Vec<String>>,
    pub total_rows: usize,
    pub truncated: bool,
}

/// Копирует прикреплённый файл в папку вложений сессии и собирает метаданные.
pub fn ingest_attachment(src: &Path, session_dir: &Path) -> Result<AttachmentRef, String> {
    let meta = fs::metadata(src).map_err(|e| bflink_i18n::trs(format!("Не удалось открыть файл: {e}")))?;
    if !meta.is_file() {
        return Err(bflink_i18n::tr("Нужен обычный файл, а не папка").into());
    }
    if meta.len() > MAX_ATTACHMENT_BYTES {
        return Err(bflink_i18n::trs(format!(
            "Файл слишком большой ({}, лимит {})",
            fmt_bytes(meta.len()),
            fmt_bytes(MAX_ATTACHMENT_BYTES)
        )));
    }
    let name = src
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let (kind, mime) = classify(src);
    let attach_dir = session_dir.join(".bfcode_attachments");
    fs::create_dir_all(&attach_dir).map_err(|e| bflink_i18n::trs(format!("Не удалось создать папку вложений: {e}")))?;
    let id = new_id("att");
    let safe_name: String = name
        .chars()
        .map(|c| if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
        .collect();
    let dst = attach_dir.join(format!("{id}_{safe_name}"));
    fs::copy(src, &dst).map_err(|e| bflink_i18n::trs(format!("Не удалось скопировать вложение: {e}")))?;

    let mut width = None;
    let mut height = None;
    let summary = match kind {
        AttachmentKind::Image => {
            if let Ok((w, h)) = image_dimensions(&dst) {
                width = Some(w);
                height = Some(h);
                format!("{w}×{h} px · {}", fmt_bytes(meta.len()))
            } else {
                bflink_i18n::trs(format!("Изображение · {}", fmt_bytes(meta.len())))
            }
        }
        AttachmentKind::Archive => match list_archive(&dst) {
            Ok(entries) => bflink_i18n::trs(format!("{} файлов · {}", entries.len(), fmt_bytes(meta.len()))),
            Err(_) => bflink_i18n::trs(format!("Архив · {}", fmt_bytes(meta.len()))),
        },
        AttachmentKind::Spreadsheet => match read_spreadsheet_preview(&dst, None, 10) {
            Ok(sh) => bflink_i18n::trs(format!(
                "{} строк · {} · {}",
                sh.total_rows,
                if sh.sheets.is_empty() { bflink_i18n::tr("лист 1").into() } else { bflink_i18n::trs(format!("{} лист(ов)", sh.sheets.len())) },
                fmt_bytes(meta.len())
            )),
            Err(_) => bflink_i18n::trs(format!("Таблица · {}", fmt_bytes(meta.len()))),
        },
        AttachmentKind::Document => match extract_document_text(&dst, 200) {
            Ok(t) => format!("{} · {}", clip_chars(t.replace('\n', " ").trim(), 80), fmt_bytes(meta.len())),
            Err(_) => bflink_i18n::trs(format!("Документ · {}", fmt_bytes(meta.len()))),
        },
        AttachmentKind::Text => match fs::read(&dst) {
            Ok(b) => {
                let s = decode_text_bytes(&b);
                bflink_i18n::trs(format!("{} строк · {}", s.lines().count(), fmt_bytes(meta.len())))
            }
            Err(_) => fmt_bytes(meta.len()),
        },
        AttachmentKind::Binary => fmt_bytes(meta.len()),
    };

    Ok(AttachmentRef {
        id,
        name,
        path: dst.to_string_lossy().into_owned(),
        kind: kind.as_str().into(),
        size_bytes: meta.len(),
        mime: mime.into(),
        summary,
        width,
        height,
    })
}

/// Строит текстовый контекст вложения для отправки в LLM (с ограничением длины).
pub fn attachment_context_text(att: &AttachmentRef, max_chars: usize) -> String {
    let path = Path::new(&att.path);
    let body = match att.kind.as_str() {
        "image" => bflink_i18n::trs(format!(
            "Изображение {} ({}x{}, {}, mime={}). Путь: {}",
            att.name,
            att.width.unwrap_or(0),
            att.height.unwrap_or(0),
            fmt_bytes(att.size_bytes),
            att.mime,
            att.path
        )),
        "archive" => match list_archive(path) {
            Ok(entries) => {
                let list: Vec<String> = entries
                    .iter()
                    .take(80)
                    .map(|e| {
                        if e.is_dir {
                            format!("  {}/", e.name)
                        } else {
                            format!("  {} ({})", e.name, fmt_bytes(e.size))
                        }
                    })
                    .collect();
                bflink_i18n::trs(format!(
                    "Архив {} ({} записей):\n{}",
                    att.name,
                    entries.len(),
                    list.join("\n")
                ))
            }
            Err(e) => bflink_i18n::trs(format!("Архив {} (ошибка чтения: {e})", att.name)),
        },
        "spreadsheet" => match read_spreadsheet_preview(path, None, 120) {
            Ok(sh) => {
                let mut lines = vec![bflink_i18n::trs(format!(
                    "Таблица {} (листы: {}; строк: {}):",
                    att.name,
                    sh.sheets.join(", "),
                    sh.total_rows
                ))];
                for row in sh.rows.iter().take(120) {
                    lines.push(row.join(" | "));
                }
                if sh.truncated {
                    lines.push(bflink_i18n::tr("... (показаны первые строки)").into());
                }
                lines.join("\n")
            }
            Err(e) => bflink_i18n::trs(format!("Таблица {} (ошибка чтения: {e})", att.name)),
        },
        "document" => match extract_document_text(path, max_chars) {
            Ok(t) => bflink_i18n::trs(format!("Документ {}:\n{t}", att.name)),
            Err(e) => bflink_i18n::trs(format!("Документ {} (ошибка чтения: {e})", att.name)),
        },
        "text" => match fs::read(path) {
            Ok(b) => {
                let text = decode_text_bytes(&b);
                bflink_i18n::trs(format!("Файл {}:\n{}", att.name, clip_chars(&text, max_chars)))
            }
            Err(e) => bflink_i18n::trs(format!("Файл {} (ошибка чтения: {e})", att.name)),
        },
        _ => bflink_i18n::trs(format!("Двоичный файл {} ({})", att.name, fmt_bytes(att.size_bytes))),
    };
    clip_chars(&body, max_chars).to_string()
}

/// Возвращает размеры изображения `(width, height)`.
pub fn image_dimensions(path: &Path) -> Result<(u32, u32), String> {
    if let Ok(dim) = image::image_dimensions(path) {
        return Ok(dim);
    }
    let script = r#"import sys; from PIL import Image; im = Image.open(sys.argv[1]); print(f"{im.width}x{im.height}")"#;
    let out = run_cmd(
        &python_bin(),
        &["-c".into(), script.into(), path.to_string_lossy().into_owned()],
        None,
        None,
        Duration::from_secs(15),
        None,
    )?;
    if out.success() {
        let s = out.stdout.trim();
        if let Some((w, h)) = s.split_once('x') {
            if let (Ok(w), Ok(h)) = (w.parse(), h.parse()) {
                return Ok((w, h));
            }
        }
    }
    Err(bflink_i18n::tr("Не удалось определить размеры изображения").into())
}

/// Декодирует изображение в RGBA с уменьшением до `max_side` для превью в `egui`.
pub fn decode_image_preview(path: &Path, max_side: u32) -> Result<DecodedImage, String> {
    let img = if let Ok(i) = image::open(path) {
        i
    } else {
        // Fallback через Python Pillow (WEBP/GIF/BMP/ICO/HEIC и т.п.) -> временный PNG.
        let tmp = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
        let tmp_path = tmp.path().to_path_buf();
        let script = r#"import sys; from PIL import Image; im = Image.open(sys.argv[1]).convert("RGBA"); im.save(sys.argv[2], "PNG")"#;
        let out = run_cmd(
            &python_bin(),
            &[
                "-c".into(),
                script.into(),
                path.to_string_lossy().into_owned(),
                tmp_path.to_string_lossy().into_owned(),
            ],
            None,
            None,
            Duration::from_secs(20),
            None,
        )?;
        if !out.success() {
            return Err(bflink_i18n::trs(format!("Не удалось открыть изображение: {}", out.stderr.trim())));
        }
        image::open(&tmp_path).map_err(|e| bflink_i18n::trs(format!("Ошибка декодирования изображения: {e}")))?
    };
    let img = if max_side > 0 && (img.width() > max_side || img.height() > max_side) {
        img.resize(max_side, max_side, FilterType::Triangle)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Ok(DecodedImage {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

/// Готовит data-URI изображения для vision-моделей (`data:image/png;base64,...`).
pub fn image_to_data_uri(path: &Path, max_side: u32) -> Result<String, String> {
    let (_, mime) = classify(path);
    let raw = fs::read(path).map_err(|e| e.to_string())?;
    // Если файл небольшой и совместим — шлём как есть, иначе сжимаем в PNG.
    if raw.len() <= 2 * 1024 * 1024 && matches!(mime, "image/png" | "image/jpeg" | "image/webp") {
        return Ok(format!("data:{mime};base64,{}", B64.encode(&raw)));
    }
    let decoded = decode_image_preview(path, max_side.max(1024))?;
    let mut buf = Cursor::new(Vec::new());
    let img = image::RgbaImage::from_raw(decoded.width, decoded.height, decoded.rgba)
        .ok_or_else(|| bflink_i18n::tr("Ошибка буфера изображения").to_string())?;
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(format!("data:image/png;base64,{}", B64.encode(buf.into_inner())))
}

/// Базовые правки изображения (ресайз, поворот, отражение, ч/б, конвертация формата).
pub fn edit_image(src: &Path, dst: &Path, ops: &Value) -> Result<String, String> {
    let mut img = image::open(src).map_err(|e| bflink_i18n::trs(format!("Не удалось открыть изображение: {e}")))?;
    if let (Some(w), Some(h)) = (ops["width"].as_u64(), ops["height"].as_u64()) {
        if w > 0 && h > 0 && w <= 8192 && h <= 8192 {
            img = img.resize_exact(w as u32, h as u32, FilterType::Lanczos3);
        }
    } else if let Some(max_s) = ops["max_side"].as_u64() {
        if max_s > 0 && max_s <= 8192 {
            img = img.resize(max_s as u32, max_s as u32, FilterType::Lanczos3);
        }
    }
    if let Some(deg) = ops["rotate"].as_i64() {
        img = match deg.rem_euclid(360) {
            90 => img.rotate90(),
            180 => img.rotate180(),
            270 => img.rotate270(),
            _ => img,
        };
    }
    if ops["flip_h"].as_bool().unwrap_or(false) {
        img = img.fliph();
    }
    if ops["flip_v"].as_bool().unwrap_or(false) {
        img = img.flipv();
    }
    if ops["grayscale"].as_bool().unwrap_or(false) {
        img = image::DynamicImage::ImageLuma8(img.to_luma8());
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    img.save(dst).map_err(|e| bflink_i18n::trs(format!("Не удалось сохранить изображение: {e}")))?;
    Ok(bflink_i18n::trs(format!(
        "Сохранено изображение {} ({}×{})",
        dst.display(),
        img.width(),
        img.height()
    )))
}

/// Читает изображение из буфера обмена Windows в PNG-файл через PowerShell/Pillow.
pub fn grab_clipboard_image(dst_png: &Path) -> Result<bool, String> {
    if let Some(parent) = dst_png.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let script = r#"
import sys
from PIL import ImageGrab
im = ImageGrab.grabclipboard()
if im is None:
    print("EMPTY")
elif hasattr(im, "save"):
    im.save(sys.argv[1], "PNG")
    print(f"OK:{im.width}x{im.height}")
elif isinstance(im, list) and len(im) > 0:
    from PIL import Image
    img = Image.open(im[0])
    img.save(sys.argv[1], "PNG")
    print(f"OK:{img.width}x{img.height}")
else:
    print("EMPTY")
"#;
    let out = run_cmd(
        &python_bin(),
        &["-c".into(), script.into(), dst_png.to_string_lossy().into_owned()],
        None,
        None,
        Duration::from_secs(15),
        None,
    )?;
    if !out.success() {
        return Err(bflink_i18n::trs(format!("Буфер обмена: {}", out.stderr.trim())));
    }
    Ok(out.stdout.trim().starts_with("OK:"))
}

/// Извлекает текст из документа (DOCX/PDF/PPTX/ODT/RTF/MD/TXT).
pub fn extract_document_text(path: &Path, max_chars: usize) -> Result<String, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "txt" | "md" | "markdown" | "log" | "html" | "htm" | "xml" | "json" => {
            let b = fs::read(path).map_err(|e| e.to_string())?;
            Ok(clip_chars(&decode_text_bytes(&b), max_chars).to_string())
        }
        "docx" => {
            if let Ok(t) = extract_via_python("doc_read", path, max_chars, None) {
                if !t.is_empty() {
                    return Ok(t);
                }
            }
            extract_zip_xml_text(path, &["word/document.xml"], max_chars)
        }
        "pptx" => {
            if let Ok(t) = extract_via_python("doc_read", path, max_chars, None) {
                if !t.is_empty() {
                    return Ok(t);
                }
            }
            extract_pptx_xml_text(path, max_chars)
        }
        "odt" => extract_zip_xml_text(path, &["content.xml"], max_chars),
        "pdf" => extract_via_python("doc_read", path, max_chars, None),
        "rtf" => {
            let b = fs::read(path).map_err(|e| e.to_string())?;
            let raw = decode_text_bytes(&b);
            Ok(clip_chars(&strip_rtf(&raw), max_chars).to_string())
        }
        _ => extract_via_python("doc_read", path, max_chars, None),
    }
}

/// Создаёт или перезаписывает документ (`.docx`, `.pptx`, `.pdf`, `.md`, `.txt`, `.html`).
pub fn write_document(path: &Path, title: &str, content: &str) -> Result<String, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "txt" | "md" | "markdown" | "html" | "htm" => {
            fs::write(path, content.as_bytes()).map_err(|e| e.to_string())?;
            Ok(bflink_i18n::trs(format!("Записан документ {}", path.display())))
        }
        "docx" | "pptx" | "pdf" => {
            let payload = json!({
                "path": path.to_string_lossy(),
                "title": title,
                "content": content,
            });
            let out = run_doc_bridge("doc_write", &payload)?;
            Ok(out)
        }
        _ => Err(bflink_i18n::tr("Поддерживаемые форматы документов: .md, .txt, .html, .docx, .pptx, .pdf").into()),
    }
}

/// Читает предпросмотр таблицы (CSV/TSV на чистом Rust, XLSX через Python или XML fallback).
pub fn read_spreadsheet_preview(
    path: &Path,
    sheet: Option<&str>,
    max_rows: usize,
) -> Result<SheetPreview, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(ext.as_str(), "csv" | "tsv") {
        let b = fs::read(path).map_err(|e| e.to_string())?;
        let text = decode_text_bytes(&b);
        let sep = if ext == "tsv" { '\t' } else { detect_csv_sep(&text) };
        let all_rows = parse_delimited(&text, sep);
        let total = all_rows.len();
        let truncated = total > max_rows;
        return Ok(SheetPreview {
            sheets: vec![bflink_i18n::tr("Лист1").into()],
            active_sheet: bflink_i18n::tr("Лист1").into(),
            rows: all_rows.into_iter().take(max_rows).collect(),
            total_rows: total,
            truncated,
        });
    }
    if ext == "xlsx" {
        let payload = json!({
            "path": path.to_string_lossy(),
            "sheet": sheet.unwrap_or(""),
            "max_rows": max_rows,
        });
        if let Ok(raw) = run_doc_bridge("sheet_read", &payload) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                let sheets = v["sheets"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                let rows = v["rows"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|r| {
                                r.as_array()
                                    .map(|c| c.iter().map(val_to_cell).collect())
                                    .unwrap_or_default()
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                return Ok(SheetPreview {
                    sheets,
                    active_sheet: v["active_sheet"].as_str().unwrap_or("").into(),
                    total_rows: v["total_rows"].as_u64().unwrap_or(0) as usize,
                    truncated: v["truncated"].as_bool().unwrap_or(false),
                    rows,
                });
            }
        }
        // Fallback: простое извлечение sharedStrings из XLSX как текста.
        let txt = extract_zip_xml_text(path, &["xl/sharedStrings.xml"], 8000)?;
        let rows: Vec<Vec<String>> = txt.lines().take(max_rows).map(|l| vec![l.into()]).collect();
        let total_rows = rows.len();
        return Ok(SheetPreview {
            sheets: vec!["XML".into()],
            active_sheet: "XML".into(),
            rows,
            total_rows,
            truncated: false,
        });
    }
    Err(bflink_i18n::trs(format!("Неподдерживаемый формат таблицы: .{ext}")))
}

/// Записывает таблицу (`.csv`, `.tsv` или `.xlsx` через `openpyxl`).
pub fn write_spreadsheet(
    path: &Path,
    sheet_name: &str,
    rows: &[Vec<String>],
) -> Result<String, String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "csv" | "tsv" => {
            let sep = if ext == "tsv" { '\t' } else { ',' };
            let mut out = String::new();
            for row in rows {
                let line: Vec<String> = row
                    .iter()
                    .map(|c| {
                        if c.contains(sep) || c.contains('"') || c.contains('\n') {
                            format!("\"{}\"", c.replace('"', "\"\""))
                        } else {
                            c.clone()
                        }
                    })
                    .collect();
                out.push_str(&line.join(&sep.to_string()));
                out.push('\n');
            }
            fs::write(path, out.as_bytes()).map_err(|e| e.to_string())?;
            Ok(bflink_i18n::trs(format!("Записана таблица {} ({} строк)", path.display(), rows.len())))
        }
        "xlsx" => {
            let payload = json!({
                "path": path.to_string_lossy(),
                "sheet": if sheet_name.is_empty() { "Лист1" } else { sheet_name },
                "rows": rows,
            });
            run_doc_bridge("sheet_write", &payload)
        }
        _ => Err(bflink_i18n::tr("Поддерживаемые форматы таблиц: .csv, .tsv, .xlsx").into()),
    }
}

/// Список содержимого архива (`ZIP`, `TAR`, `TAR.GZ`, `TGZ`).
pub fn list_archive(path: &Path) -> Result<Vec<ArchiveEntry>, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if ext == "zip" || ext == "docx" || ext == "xlsx" || ext == "pptx" || ext == "odt" || ext == "epub" {
        let f = File::open(path).map_err(|e| e.to_string())?;
        let mut zip = ZipArchive::new(f).map_err(|e| bflink_i18n::trs(format!("Некорректный ZIP: {e}")))?;
        let mut out = Vec::new();
        for i in 0..zip.len().min(MAX_ARCHIVE_FILES) {
            if let Ok(entry) = zip.by_index(i) {
                if let Ok(name) = entry.name() {
                    out.push(ArchiveEntry {
                        name: name.into_owned(),
                        size: entry.size(),
                        compressed: entry.compressed_size(),
                        is_dir: entry.is_dir(),
                    });
                }
            }
        }
        return Ok(out);
    }
    if ext == "tar" || ext == "tgz" || lower.ends_with(".tar.gz") || lower.ends_with(".tar.bz2") {
        let out = run_cmd(
            "tar",
            &["-tf".into(), path.to_string_lossy().into_owned()],
            None,
            None,
            Duration::from_secs(30),
            None,
        )?;
        if !out.success() {
            return Err(format!("tar: {}", out.stderr.trim()));
        }
        return Ok(out
            .stdout
            .lines()
            .take(MAX_ARCHIVE_FILES)
            .map(|name| ArchiveEntry {
                name: name.to_string(),
                size: 0,
                compressed: 0,
                is_dir: name.ends_with('/'),
            })
            .collect());
    }
    Err(bflink_i18n::trs(format!("Формат архива не поддерживается: {}", path.display())))
}

/// Проверяет, что имя внутри архива не выходит за пределы папки (защита от zip-slip).
fn safe_archive_rel(name: &str) -> Option<PathBuf> {
    let normalized = name.replace('\\', "/");
    if normalized.starts_with('/') || normalized.contains(':') {
        return None;
    }
    let mut out = PathBuf::new();
    for c in Path::new(&normalized).components() {
        match c {
            Component::CurDir => {}
            Component::Normal(p) => out.push(p),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// Безопасная распаковка ZIP (с проверкой zip-slip и лимитами файлов/размера).
pub fn extract_archive(path: &Path, dst_dir: &Path) -> Result<usize, String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    fs::create_dir_all(dst_dir).map_err(|e| e.to_string())?;
    if ext == "zip" {
        let f = File::open(path).map_err(|e| e.to_string())?;
        let mut zip = ZipArchive::new(f).map_err(|e| bflink_i18n::trs(format!("Некорректный ZIP: {e}")))?;
        if zip.len() > MAX_ARCHIVE_FILES {
            return Err(bflink_i18n::trs(format!("В архиве больше {MAX_ARCHIVE_FILES} файлов")));
        }
        let mut count = 0usize;
        let mut total_bytes = 0u64;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
            let name = entry.name().map_err(|e| bflink_i18n::trs(format!("Некорректное имя в архиве: {e}")))?.into_owned();
            if entry.is_dir() {
                if let Some(rel) = safe_archive_rel(&name) {
                    let _ = fs::create_dir_all(dst_dir.join(rel));
                }
                continue;
            }
            let Some(rel) = safe_archive_rel(&name) else {
                return Err(bflink_i18n::trs(format!("Опасный путь в архиве: {name}")));
            };
            let target = dst_dir.join(rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut out = File::create(&target).map_err(|e| e.to_string())?;
            let mut limited = (&mut entry).take(MAX_ARCHIVE_EXTRACT_BYTES.saturating_sub(total_bytes) + 1);
            let n = std::io::copy(&mut limited, &mut out).map_err(|e| e.to_string())?;
            total_bytes = total_bytes.saturating_add(n);
            if total_bytes > MAX_ARCHIVE_EXTRACT_BYTES {
                return Err(bflink_i18n::tr("Превышен лимит размера распаковки (128 МиБ)").into());
            }
            count += 1;
        }
        return Ok(count);
    }
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if ext == "tar" || ext == "tgz" || lower.ends_with(".tar.gz") {
        // Сначала проверяем все пути против zip-slip.
        for e in list_archive(path)? {
            if !e.is_dir && safe_archive_rel(&e.name).is_none() {
                return Err(bflink_i18n::trs(format!("Опасный путь в архиве: {}", e.name)));
            }
        }
        let out = run_cmd(
            "tar",
            &[
                "-xf".into(),
                path.to_string_lossy().into_owned(),
                "-C".into(),
                dst_dir.to_string_lossy().into_owned(),
            ],
            None,
            None,
            Duration::from_secs(60),
            None,
        )?;
        if !out.success() {
            return Err(format!("tar: {}", out.stderr.trim()));
        }
        return Ok(list_archive(path)?.len());
    }
    Err(bflink_i18n::tr("Поддерживается распаковка ZIP и TAR/TAR.GZ").into())
}

/// Создаёт ZIP-архив из списка файлов/папок относительно `base`.
pub fn create_zip(base: &Path, entries: &[PathBuf], dst_zip: &Path) -> Result<usize, String> {
    if let Some(parent) = dst_zip.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let file = File::create(dst_zip).map_err(|e| e.to_string())?;
    let mut writer = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    let mut count = 0usize;
    for item in entries {
        add_path_to_zip(&mut writer, base, item, opts, &mut count)?;
    }
    writer.finish().map_err(|e| e.to_string())?;
    Ok(count)
}

fn add_path_to_zip(
    writer: &mut ZipWriter<File>,
    base: &Path,
    path: &Path,
    opts: SimpleFileOptions,
    count: &mut usize,
) -> Result<(), String> {
    if *count >= MAX_ARCHIVE_FILES {
        return Err(bflink_i18n::trs(format!("Лимит архива: {MAX_ARCHIVE_FILES} файлов")));
    }
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        for e in fs::read_dir(path).map_err(|e| e.to_string())?.flatten() {
            add_path_to_zip(writer, base, &e.path(), opts, count)?;
        }
        return Ok(());
    }
    let rel = path
        .strip_prefix(base)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/");
    writer.start_file(rel, opts).map_err(|e| e.to_string())?;
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    std::io::copy(&mut f, writer).map_err(|e| e.to_string())?;
    *count += 1;
    Ok(())
}

// --- Вспомогательные парсеры XML / RTF / CSV / Python bridge ---

fn extract_zip_xml_text(path: &Path, members: &[&str], max_chars: usize) -> Result<String, String> {
    let f = File::open(path).map_err(|e| e.to_string())?;
    let mut zip = ZipArchive::new(f).map_err(|e| bflink_i18n::trs(format!("Некорректный Office ZIP: {e}")))?;
    let mut out = String::new();
    for m in members {
        if let Ok(mut entry) = zip.by_name(m) {
            let mut xml = String::new();
            let _ = (&mut entry).take(2 * 1024 * 1024).read_to_string(&mut xml);
            out.push_str(&strip_xml_tags(&xml));
            out.push('\n');
        }
    }
    Ok(clip_chars(out.trim(), max_chars).to_string())
}

fn extract_pptx_xml_text(path: &Path, max_chars: usize) -> Result<String, String> {
    let f = File::open(path).map_err(|e| e.to_string())?;
    let mut zip = ZipArchive::new(f).map_err(|e| bflink_i18n::trs(format!("Некорректный PPTX: {e}")))?;
    let mut slide_names: Vec<String> = Vec::new();
    for i in 0..zip.len() {
        if let Ok(entry) = zip.by_index(i) {
            if let Ok(name) = entry.name() {
                let n = name.into_owned();
                if n.starts_with("ppt/slides/slide") && n.ends_with(".xml") {
                    slide_names.push(n);
                }
            }
        }
    }
    slide_names.sort();
    let mut out = String::new();
    for (idx, name) in slide_names.iter().enumerate() {
        if let Ok(mut entry) = zip.by_name(name) {
            let mut xml = String::new();
            let _ = (&mut entry).take(1024 * 1024).read_to_string(&mut xml);
            out.push_str(&bflink_i18n::trs(format!("--- Слайд {} ---\n{}\n", idx + 1, strip_xml_tags(&xml))));
        }
    }
    Ok(clip_chars(out.trim(), max_chars).to_string())
}

fn strip_xml_tags(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len() / 2);
    let mut in_tag = false;
    let mut tag = String::new();
    for c in xml.chars() {
        match c {
            '<' => {
                in_tag = true;
                tag.clear();
            }
            '>' => {
                in_tag = false;
                if tag.starts_with("/w:p")
                    || tag.starts_with("/text:p")
                    || tag.starts_with("/a:p")
                    || tag.starts_with("/si")
                    || tag.starts_with("w:br")
                {
                    if !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
            }
            _ if in_tag => tag.push(c),
            _ => out.push(c),
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn strip_rtf(raw: &str) -> String {
    let mut out = String::new();
    let mut chars = raw.chars().peekable();
    let mut depth = 0i32;
    while let Some(c) = chars.next() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            '\\' => {
                if let Some(&next) = chars.peek() {
                    if matches!(next, '\\' | '{' | '}') {
                        out.push(next);
                        chars.next();
                    } else {
                        let mut word = String::new();
                        while let Some(&ch) = chars.peek() {
                            if ch.is_ascii_alphabetic() {
                                word.push(ch);
                                chars.next();
                            } else {
                                break;
                            }
                        }
                        while let Some(&ch) = chars.peek() {
                            if ch.is_ascii_digit() || ch == '-' {
                                chars.next();
                            } else {
                                break;
                            }
                        }
                        if chars.peek() == Some(&' ') {
                            chars.next();
                        }
                        if matches!(word.as_str(), "par" | "line") {
                            out.push('\n');
                        } else if word == "tab" {
                            out.push('\t');
                        }
                    }
                }
            }
            '\n' | '\r' => {}
            _ if depth <= 1 => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}

fn detect_csv_sep(text: &str) -> char {
    let first = text.lines().next().unwrap_or("");
    let semis = first.matches(';').count();
    let commas = first.matches(',').count();
    let tabs = first.matches('\t').count();
    if tabs > semis && tabs > commas {
        '\t'
    } else if semis > commas {
        ';'
    } else {
        ','
    }
}

fn parse_delimited(text: &str, sep: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut cell = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    cell.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                cell.push(c);
            }
        } else if c == '"' && cell.is_empty() {
            in_quotes = true;
        } else if c == sep {
            row.push(cell.trim().to_string());
            cell.clear();
        } else if c == '\n' {
            row.push(cell.trim_end_matches('\r').trim().to_string());
            cell.clear();
            if !(row.len() == 1 && row[0].is_empty()) {
                rows.push(row);
            }
            row = Vec::new();
        } else {
            cell.push(c);
        }
    }
    if !cell.is_empty() || !row.is_empty() {
        row.push(cell.trim_end_matches('\r').trim().to_string());
        rows.push(row);
    }
    rows
}

fn val_to_cell(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn extract_via_python(
    op: &str,
    path: &Path,
    max_chars: usize,
    sheet: Option<&str>,
) -> Result<String, String> {
    let payload = json!({
        "path": path.to_string_lossy(),
        "max_chars": max_chars,
        "sheet": sheet.unwrap_or(""),
    });
    run_doc_bridge(op, &payload)
}

const PY_DOC_BRIDGE: &str = r####"
import json, sys, os
op = sys.argv[1]
payload = json.loads(sys.stdin.read())
path = payload.get("path", "")

if op == "doc_read":
    max_chars = int(payload.get("max_chars", 24000))
    ext = os.path.splitext(path)[1].lower()
    parts = []
    if ext == ".docx":
        import docx
        d = docx.Document(path)
        for p in d.paragraphs:
            if p.text.strip():
                parts.append(p.text)
        for ti, table in enumerate(d.tables):
            parts.append(f"\n[Таблица {ti+1}]")
            for row in table.rows:
                parts.append(" | ".join(c.text.replace("\n", " ").strip() for c in row.cells))
    elif ext == ".pdf":
        try:
            import pymupdf
            doc = pymupdf.open(path)
            for i, page in enumerate(doc):
                parts.append(f"--- Стр. {i+1} ---\n" + page.get_text())
                if sum(len(x) for x in parts) > max_chars:
                    break
        except Exception:
            from pypdf import PdfReader
            r = PdfReader(path)
            for i, page in enumerate(r.pages):
                parts.append(f"--- Стр. {i+1} ---\n" + (page.extract_text() or ""))
                if sum(len(x) for x in parts) > max_chars:
                    break
    elif ext == ".pptx":
        from pptx import Presentation
        prs = Presentation(path)
        for i, slide in enumerate(prs.slides):
            parts.append(f"--- Слайд {i+1} ---")
            for shape in slide.shapes:
                if getattr(shape, "has_text_frame", False):
                    txt = shape.text_frame.text.strip()
                    if txt:
                        parts.append(txt)
    else:
        with open(path, "r", encoding="utf-8", errors="replace") as f:
            parts.append(f.read(max_chars))
    sys.stdout.write("\n".join(parts)[:max_chars])

elif op == "doc_write":
    title = payload.get("title", "")
    content = payload.get("content", "")
    ext = os.path.splitext(path)[1].lower()
    if ext == ".docx":
        import docx
        d = docx.Document()
        if title:
            d.add_heading(title, level=1)
        for line in content.splitlines():
            if line.startswith("### "):
                d.add_heading(line[4:], level=3)
            elif line.startswith("## "):
                d.add_heading(line[3:], level=2)
            elif line.startswith("# "):
                d.add_heading(line[2:], level=1)
            elif line.startswith("- ") or line.startswith("* "):
                d.add_paragraph(line[2:], style="List Bullet")
            else:
                d.add_paragraph(line)
        d.save(path)
        sys.stdout.write(f"Создан DOCX: {path}")
    elif ext == ".pptx":
        from pptx import Presentation
        prs = Presentation()
        blocks = [b.strip() for b in content.split("\n---\n") if b.strip()] or [content]
        for i, block in enumerate(blocks):
            layout = prs.slide_layouts[1] if len(prs.slide_layouts) > 1 else prs.slide_layouts[0]
            slide = prs.slides.add_slide(layout)
            lines = block.splitlines()
            if slide.shapes.title:
                slide.shapes.title.text = (lines[0].lstrip("# ") if lines else (title or f"Слайд {i+1}"))
            if len(slide.placeholders) > 1:
                slide.placeholders[1].text = "\n".join(lines[1:]) if len(lines) > 1 else ""
        prs.save(path)
        sys.stdout.write(f"Создан PPTX: {path} ({len(blocks)} слайдов)")
    elif ext == ".pdf":
        import pymupdf
        doc = pymupdf.open()
        page = doc.new_page()
        font_file = None
        for cand in [r"C:\Windows\Fonts\segoeui.ttf", r"C:\Windows\Fonts\arial.ttf"]:
            if os.path.exists(cand):
                font_file = cand
                break
        text = (title + "\n\n" if title else "") + content
        chunks = [text[i:i+2800] for i in range(0, max(1, len(text)), 2800)]
        for ci, chunk in enumerate(chunks):
            if ci > 0:
                page = doc.new_page()
            rect = pymupdf.Rect(42, 42, 553, 800)
            if font_file:
                page.insert_textbox(rect, chunk, fontsize=11, fontname="ui", fontfile=font_file)
            else:
                page.insert_textbox(rect, chunk, fontsize=11, fontname="helv")
        doc.save(path)
        sys.stdout.write(f"Создан PDF: {path}")

elif op == "sheet_read":
    import openpyxl
    wb = openpyxl.load_workbook(path, read_only=True, data_only=True)
    sheets = list(wb.sheetnames)
    req = payload.get("sheet") or (sheets[0] if sheets else "")
    ws = wb[req] if req in wb.sheetnames else wb.active
    max_rows = int(payload.get("max_rows", 120))
    rows = []
    total = 0
    for r in ws.iter_rows(values_only=True):
        total += 1
        if len(rows) < max_rows:
            rows.append(["" if c is None else str(c) for c in r])
    wb.close()
    sys.stdout.write(json.dumps({
        "sheets": sheets,
        "active_sheet": ws.title if ws else "",
        "total_rows": total,
        "truncated": total > max_rows,
        "rows": rows,
    }, ensure_ascii=False))

elif op == "sheet_write":
    import openpyxl
    sheet = payload.get("sheet") or "Лист1"
    rows = payload.get("rows", [])
    if os.path.exists(path):
        wb = openpyxl.load_workbook(path)
        ws = wb[sheet] if sheet in wb.sheetnames else wb.create_sheet(sheet)
        ws.delete_rows(1, ws.max_row)
    else:
        wb = openpyxl.Workbook()
        ws = wb.active
        ws.title = sheet
    for r in rows:
        ws.append(r)
    wb.save(path)
    sys.stdout.write(f"Записан XLSX: {path} ({len(rows)} строк)")
"####;

fn run_doc_bridge(op: &str, payload: &Value) -> Result<String, String> {
    let body = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    let out = run_cmd(
        &python_bin(),
        &["-c".into(), PY_DOC_BRIDGE.into(), op.into()],
        None,
        Some(&body),
        Duration::from_secs(45),
        None,
    )?;
    if !out.success() {
        return Err(format!("doc-bridge ({op}): {}", out.combined().trim()));
    }
    Ok(out.stdout)
}

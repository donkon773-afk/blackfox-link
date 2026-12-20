//! `cargo run -p bflink-hf --example fetch -- <репозиторий> <файл.gguf> <папка моделей>`
//!
//! Тот же путь, что у вкладки «Модели»: список файлов, докачка, проверка sha256.

use std::path::Path;
use std::sync::atomic::AtomicBool;

use bflink_hf::HfClient;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [repo, name, dir] = args.as_slice() else {
        return Err("нужны: репозиторий, файл, папка моделей".into());
    };
    let hf = HfClient::new(None);
    let file = hf
        .files(repo)?
        .into_iter()
        .find(|f| &f.path == name)
        .ok_or("в репозитории нет такого файла")?;
    println!("{} байт, sha256 {:?}", file.size, file.sha256);
    let mut shown = 0;
    let path = hf.download(repo, &file, Path::new(dir), &AtomicBool::new(false), |p| {
        let percent = p.done * 100 / p.total.max(1);
        if percent >= shown + 20 {
            shown = percent;
            println!("{percent}%");
        }
    })?;
    println!("{}", path.display());
    Ok(())
}

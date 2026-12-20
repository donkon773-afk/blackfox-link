//! Добавление машины: пакет `bf-agent` для Windows и пошаговый мастер с сопряжением.

pub mod package;
pub mod wizard;

pub use package::{agent_exe, build_package, PackageError, PackageParams};
pub use wizard::{check, check_with, new_draft, problems, save, Check, Level};

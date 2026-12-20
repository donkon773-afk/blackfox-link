//! Байты файла модели без копирования в память процесса.
//!
//! Веса занимают гигабайты. Отображённые страницы Windows может выбросить и перечитать из файла,
//! а копию пришлось бы выгружать в своп. На других системах файл просто читается целиком.

use std::fs::File;
use std::ops::{Deref, Range};
use std::sync::Arc;

#[cfg(windows)]
mod os {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::io::AsRawHandle;

    type Handle = *mut c_void;

    extern "system" {
        fn CreateFileMappingW(
            file: Handle,
            attributes: *const c_void,
            protect: u32,
            size_high: u32,
            size_low: u32,
            name: *const u16,
        ) -> Handle;
        fn MapViewOfFile(
            mapping: Handle,
            access: u32,
            offset_high: u32,
            offset_low: u32,
            bytes: usize,
        ) -> *const u8;
        fn UnmapViewOfFile(base: *const u8) -> i32;
        fn CloseHandle(object: Handle) -> i32;
    }

    const PAGE_READONLY: u32 = 2;
    const FILE_MAP_READ: u32 = 4;

    pub struct Map {
        base: *const u8,
        len: usize,
    }

    // SAFETY: отображение только для чтения и не меняется, пока живёт `Map`.
    unsafe impl Send for Map {}
    unsafe impl Sync for Map {}

    impl Map {
        pub fn new(file: &File) -> io::Result<Self> {
            let len = usize::try_from(file.metadata()?.len()).map_err(io::Error::other)?;
            // SAFETY: дескриптор файла открыт; имя и атрибуты не нужны.
            let mapping = unsafe {
                CreateFileMappingW(
                    file.as_raw_handle(),
                    std::ptr::null(),
                    PAGE_READONLY,
                    0,
                    0,
                    std::ptr::null(),
                )
            };
            if mapping.is_null() {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: отображаем файл целиком; представление держит объект живым и без дескриптора.
            let base = unsafe { MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, 0) };
            let error = io::Error::last_os_error();
            // SAFETY: дескриптор получен выше и больше не нужен.
            unsafe { CloseHandle(mapping) };
            if base.is_null() {
                return Err(error);
            }
            Ok(Self { base, len })
        }

        pub fn bytes(&self) -> &[u8] {
            // SAFETY: `base` указывает на `len` байт до `drop`. Windows не даёт укоротить или
            // удалить файл, пока он отображён.
            unsafe { std::slice::from_raw_parts(self.base, self.len) }
        }
    }

    impl Drop for Map {
        fn drop(&mut self) {
            // SAFETY: представление создано в `new` и освобождается один раз.
            unsafe { UnmapViewOfFile(self.base) };
        }
    }
}

#[cfg(not(windows))]
mod os {
    use std::fs::File;
    use std::io::{self, Read};

    pub struct Map(Vec<u8>);

    impl Map {
        pub fn new(mut file: &File) -> io::Result<Self> {
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            Ok(Self(bytes))
        }

        pub fn bytes(&self) -> &[u8] {
            &self.0
        }
    }
}

const PREFAULT_LIMIT: usize = 4 << 30;

/// Кусок отображённого файла (или собственная копия).
#[derive(Clone)]
pub enum Bytes {
    Owned(Arc<[u8]>),
    Mapped(Arc<os::Map>, Range<usize>),
}

impl Bytes {
    /// Всё содержимое файла.
    pub fn file(file: &File) -> std::io::Result<Self> {
        let map = Arc::new(os::Map::new(file)?);
        let len = map.bytes().len();
        // небольшой файл подгружается сразу: иначе это случится во время первого прохода и замедлит
        // его. Большой так читать нельзя — он вытеснил бы из памяти сам себя
        if len <= PREFAULT_LIMIT {
            for page in map.bytes().iter().step_by(4096) {
                std::hint::black_box(*page);
            }
        }
        Ok(Self::Mapped(map, 0..len))
    }

    /// Часть тех же данных без копирования; `None` — выходит за конец.
    pub fn slice(&self, range: Range<usize>) -> Option<Self> {
        if range.start > range.end || range.end > self.len() {
            return None;
        }
        Some(match self {
            Self::Owned(b) => Self::Owned(b[range].into()),
            Self::Mapped(map, whole) => Self::Mapped(
                map.clone(),
                whole.start + range.start..whole.start + range.end,
            ),
        })
    }
}

impl Deref for Bytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        match self {
            Self::Owned(b) => b,
            Self::Mapped(map, range) => &map.bytes()[range.clone()],
        }
    }
}

impl std::fmt::Debug for Bytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} байт", self.len())
    }
}

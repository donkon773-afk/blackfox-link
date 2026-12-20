//! Минимум CUDA Driver API из `nvcuda.dll`, которую ставит драйвер видеокарты.
//! CUDA Toolkit не нужен ни для сборки, ни для запуска.

use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::OnceLock;

use crate::EngineError;

type Code = i32;
pub type DevicePtr = u64;
type Handle = *mut c_void;

#[cfg(windows)]
extern "system" {
    fn LoadLibraryA(name: *const c_char) -> Handle;
    fn GetProcAddress(module: Handle, name: *const c_char) -> Handle;
}

macro_rules! api {
    ($($field:ident = $symbol:literal: fn($($arg:ty),*);)*) => {
        struct Api {
            $($field: unsafe extern "system" fn($($arg),*) -> Code,)*
        }

        impl Api {
            #[cfg(windows)]
            fn load() -> Option<Self> {
                // SAFETY: имена оканчиваются нулём; отсутствующий символ даёт `None`,
                // а типы функций соответствуют заголовку cuda.h.
                unsafe {
                    let library = LoadLibraryA(c"nvcuda.dll".as_ptr());
                    if library.is_null() {
                        return None;
                    }
                    Some(Self {
                        $($field: {
                            let symbol = GetProcAddress(library, $symbol.as_ptr());
                            if symbol.is_null() {
                                return None;
                            }
                            std::mem::transmute::<Handle, unsafe extern "system" fn($($arg),*) -> Code>(symbol)
                        },)*
                    })
                }
            }

            #[cfg(not(windows))]
            fn load() -> Option<Self> {
                None
            }
        }
    };
}

api! {
    init = c"cuInit": fn(u32);
    device_get = c"cuDeviceGet": fn(*mut i32, i32);
    device_name = c"cuDeviceGetName": fn(*mut c_char, i32, i32);
    ctx_retain = c"cuDevicePrimaryCtxRetain": fn(*mut Handle, i32);
    ctx_set = c"cuCtxSetCurrent": fn(Handle);
    ctx_sync = c"cuCtxSynchronize": fn();
    mem_info = c"cuMemGetInfo_v2": fn(*mut usize, *mut usize);
    alloc = c"cuMemAlloc_v2": fn(*mut DevicePtr, usize);
    free = c"cuMemFree_v2": fn(DevicePtr);
    upload = c"cuMemcpyHtoD_v2": fn(DevicePtr, *const c_void, usize);
    download = c"cuMemcpyDtoH_v2": fn(*mut c_void, DevicePtr, usize);
    memset = c"cuMemsetD32_v2": fn(DevicePtr, u32, usize);
    module_load = c"cuModuleLoadDataEx": fn(*mut Handle, *const c_void, u32, *mut i32, *mut *mut c_void);
    module_function = c"cuModuleGetFunction": fn(*mut Handle, Handle, *const c_char);
    launch = c"cuLaunchKernel": fn(Handle, u32, u32, u32, u32, u32, u32, u32, Handle, *mut *mut c_void, *mut *mut c_void);
    error_name = c"cuGetErrorName": fn(Code, *mut *const c_char);
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(Api::load).as_ref()
}

fn check(api: &Api, code: Code, what: &str) -> Result<(), EngineError> {
    if code == 0 {
        return Ok(());
    }
    let mut name = std::ptr::null();
    // SAFETY: при успехе драйвер отдаёт указатель на свою постоянную строку.
    let name = unsafe {
        if (api.error_name)(code, &mut name) == 0 && !name.is_null() {
            CStr::from_ptr(name).to_string_lossy().into_owned()
        } else {
            code.to_string()
        }
    };
    Err(EngineError::Unsupported(format!("CUDA, {what}: {name}")))
}

/// Аргумент ядра.
#[derive(Clone, Copy)]
pub enum Arg {
    Ptr(DevicePtr),
    U(u32),
    F(f32),
}

/// Первая видеокарта NVIDIA и её контекст.
pub struct Device {
    api: &'static Api,
    context: Handle,
    pub name: String,
}

// SAFETY: контекст CUDA можно делать текущим в любом потоке; перед каждым обращением это
// и делается (`current`).
unsafe impl Send for Device {}
unsafe impl Sync for Device {}

impl Device {
    pub fn open() -> Result<Self, EngineError> {
        let api = api().ok_or_else(|| {
            EngineError::Unsupported(bflink_i18n::tr("нет nvcuda.dll: нужна видеокарта NVIDIA с драйвером").into())
        })?;
        let (mut index, mut context) = (0, std::ptr::null_mut());
        let mut name = [0 as c_char; 128];
        // SAFETY: все указатели ведут на локальные переменные нужного размера.
        unsafe {
            check(api, (api.init)(0), bflink_i18n::tr("запуск"))?;
            check(api, (api.device_get)(&mut index, 0), bflink_i18n::tr("выбор карты"))?;
            check(
                api,
                (api.device_name)(name.as_mut_ptr(), name.len() as i32, index),
                bflink_i18n::tr("имя карты"),
            )?;
            check(api, (api.ctx_retain)(&mut context, index), bflink_i18n::tr("контекст"))?;
        }
        // SAFETY: драйвер завершает строку нулём в пределах буфера.
        let name = unsafe { CStr::from_ptr(name.as_ptr()) };
        let device = Self {
            api,
            context,
            name: name.to_string_lossy().into_owned(),
        };
        device.current()?;
        Ok(device)
    }

    /// Делает контекст текущим для вызывающего потока.
    pub fn current(&self) -> Result<(), EngineError> {
        // SAFETY: контекст получен от драйвера и не освобождается.
        check(
            self.api,
            unsafe { (self.api.ctx_set)(self.context) },
            bflink_i18n::tr("контекст"),
        )
    }

    /// Свободная видеопамять в байтах.
    pub fn free_memory(&self) -> Result<usize, EngineError> {
        let (mut free, mut total) = (0, 0);
        // SAFETY: указатели на локальные переменные.
        check(
            self.api,
            unsafe { (self.api.mem_info)(&mut free, &mut total) },
            bflink_i18n::tr("память"),
        )?;
        Ok(free)
    }

    pub fn synchronize(&self) -> Result<(), EngineError> {
        // SAFETY: без аргументов.
        check(self.api, unsafe { (self.api.ctx_sync)() }, bflink_i18n::tr("ожидание"))
    }

    /// Компилирует PTX; текст ошибки компилятора попадает в сообщение.
    pub fn compile(&self, ptx: &str) -> Result<Module<'_>, EngineError> {
        let source = CString::new(ptx).map_err(|e| EngineError::Model(e.to_string()))?;
        let mut log = vec![0u8; 16 * 1024];
        // CU_JIT_ERROR_LOG_BUFFER = 5, CU_JIT_ERROR_LOG_BUFFER_SIZE_BYTES = 6
        let mut options = [5i32, 6];
        let mut values = [log.as_mut_ptr().cast::<c_void>(), log.len() as *mut c_void];
        let mut module = std::ptr::null_mut();
        // SAFETY: массивы параметров одной длины, буфер журнала заявленного размера.
        let code = unsafe {
            (self.api.module_load)(
                &mut module,
                source.as_ptr().cast(),
                options.len() as u32,
                options.as_mut_ptr(),
                values.as_mut_ptr(),
            )
        };
        if let Err(e) = check(self.api, code, bflink_i18n::tr("компиляция ядер")) {
            let end = log.iter().position(|&b| b == 0).unwrap_or(log.len());
            return Err(EngineError::Unsupported(format!(
                "{e}\n{}",
                String::from_utf8_lossy(&log[..end])
            )));
        }
        Ok(Module {
            device: self,
            handle: module,
        })
    }

    pub fn alloc(&self, bytes: usize) -> Result<Buffer, EngineError> {
        let mut ptr = 0;
        // SAFETY: указатель на локальную переменную.
        check(
            self.api,
            unsafe { (self.api.alloc)(&mut ptr, bytes.max(4)) },
            bflink_i18n::tr("выделение видеопамяти"),
        )?;
        Ok(Buffer {
            api: self.api,
            context: self.context,
            ptr,
            bytes,
        })
    }

    pub fn upload<T: Copy>(&self, to: DevicePtr, from: &[T]) -> Result<(), EngineError> {
        if from.is_empty() {
            return Ok(());
        }
        // SAFETY: читается ровно содержимое среза; `T` — числа без внутренних указателей.
        check(
            self.api,
            unsafe { (self.api.upload)(to, from.as_ptr().cast(), std::mem::size_of_val(from)) },
            bflink_i18n::tr("загрузка в видеопамять"),
        )
    }

    /// Дожидается всех запущенных ядер и копирует результат.
    pub fn download(&self, to: &mut [f32], from: DevicePtr) -> Result<(), EngineError> {
        // SAFETY: пишется ровно в срез.
        check(
            self.api,
            unsafe { (self.api.download)(to.as_mut_ptr().cast(), from, std::mem::size_of_val(to)) },
            bflink_i18n::tr("чтение из видеопамяти"),
        )
    }

    pub fn zero(&self, at: DevicePtr, words: usize) -> Result<(), EngineError> {
        // SAFETY: вызывающий передаёт буфер не меньше `words` чисел по 4 байта.
        check(
            self.api,
            unsafe { (self.api.memset)(at, 0, words) },
            bflink_i18n::tr("обнуление"),
        )
    }
}

pub struct Buffer {
    api: &'static Api,
    context: Handle,
    pub ptr: DevicePtr,
    pub bytes: usize,
}

// SAFETY: это адрес в видеопамяти и постоянные дескрипторы драйвера.
unsafe impl Send for Buffer {}
unsafe impl Sync for Buffer {}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: память выделена в этом контексте и освобождается один раз.
        unsafe {
            (self.api.ctx_set)(self.context);
            (self.api.free)(self.ptr);
        }
    }
}

pub struct Module<'a> {
    device: &'a Device,
    handle: Handle,
}

#[derive(Clone, Copy)]
pub struct Kernel(Handle);

// SAFETY: дескриптор функции действителен, пока жив контекст.
unsafe impl Send for Kernel {}
unsafe impl Sync for Kernel {}

impl Module<'_> {
    pub fn kernel(&self, name: &str) -> Result<Kernel, EngineError> {
        let name = CString::new(name).map_err(|e| EngineError::Model(e.to_string()))?;
        let mut function = std::ptr::null_mut();
        // SAFETY: модуль загружен, имя оканчивается нулём.
        check(
            self.device.api,
            unsafe { (self.device.api.module_function)(&mut function, self.handle, name.as_ptr()) },
            bflink_i18n::tr("поиск ядра"),
        )?;
        Ok(Kernel(function))
    }
}

impl Device {
    /// Ставит ядро в очередь: `grid` блоков по `block` потоков.
    ///
    /// # Safety
    /// Аргументы должны совпадать с объявлением ядра, а адреса и размеры — не выводить
    /// ядро за пределы выделенных буферов.
    pub unsafe fn launch(
        &self,
        kernel: Kernel,
        grid: [u32; 2],
        block: u32,
        args: &[Arg],
    ) -> Result<(), EngineError> {
        if grid.contains(&0) {
            return Ok(());
        }
        let mut values: Vec<u64> = args
            .iter()
            .map(|a| match *a {
                Arg::Ptr(p) => p,
                Arg::U(v) => u64::from(v),
                Arg::F(v) => u64::from(v.to_bits()),
            })
            .collect();
        // младшие байты лежат первыми (x86), поэтому 32-битный аргумент читается с начала
        let mut pointers: Vec<*mut c_void> = values
            .iter_mut()
            .map(|v| std::ptr::from_mut(v).cast())
            .collect();
        // SAFETY: `pointers` живут до конца вызова, драйвер копирует значения сразу.
        let code = unsafe {
            (self.api.launch)(
                kernel.0,
                grid[0],
                grid[1],
                1,
                block,
                1,
                1,
                0,
                std::ptr::null_mut(),
                pointers.as_mut_ptr(),
                std::ptr::null_mut(),
            )
        };
        check(self.api, code, bflink_i18n::tr("запуск ядра"))
    }
}

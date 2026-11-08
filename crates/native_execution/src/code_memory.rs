//! Память для кода своего генератора (`x86_code`): страницы берутся у системы для записи,
//! в них кладутся байты программы и адреса функций среды выполнения, потом страницы
//! становятся «только чтение и выполнение». Писать и выполнять одновременно нельзя — так
//! ошибка в программе не может переписать код.

/// Страницы с готовым кодом. Освобождаются вместе со значением.
pub(crate) struct ExecutableMemory {
    start: *mut u8,
    size: usize,
}

impl ExecutableMemory {
    /// Кладёт программу в новую память: `bytes`, адреса функций среды в `slots`
    /// (`(смещение, адрес)`) и адрес начала, прибавленный к словам `absolute`.
    pub(crate) fn new(
        bytes: &[u8],
        slots: &[(usize, u64)],
        absolute: &[usize],
    ) -> Result<ExecutableMemory, String> {
        let size = bytes.len().max(1).next_multiple_of(PAGE_SIZE);
        let start = system::allocate(size).ok_or("the system gave no memory for code")?;
        let mut memory = ExecutableMemory { start, size };
        let writable = memory.writable_bytes();
        writable[..bytes.len()].copy_from_slice(bytes);
        for (offset, address) in slots {
            writable[*offset..*offset + 8].copy_from_slice(&address.to_le_bytes());
        }
        let base = start as u64;
        for offset in absolute {
            let mut word = [0; 8];
            word.copy_from_slice(&writable[*offset..*offset + 8]);
            let address = u64::from_le_bytes(word) + base;
            writable[*offset..*offset + 8].copy_from_slice(&address.to_le_bytes());
        }
        if !system::make_executable(start, size) {
            return Err("the system did not allow running the code".to_string());
        }
        Ok(memory)
    }

    pub(crate) fn address(&self, offset: usize) -> *const u8 {
        self.start.wrapping_add(offset)
    }

    #[allow(unsafe_code)]
    fn writable_bytes(&mut self) -> &mut [u8] {
        // SAFETY: `[start, start + size)` — страницы, которые только что дала система для
        // чтения и записи; ими владеет только это значение, и они ещё не стали кодом.
        unsafe { std::slice::from_raw_parts_mut(self.start, self.size) }
    }
}

impl Drop for ExecutableMemory {
    fn drop(&mut self) {
        system::release(self.start, self.size);
    }
}

const PAGE_SIZE: usize = 4096;

#[cfg(all(unix, not(target_os = "macos"), not(flick_check_windows)))]
#[allow(unsafe_code)]
mod system {
    use std::ffi::c_void;

    unsafe extern "C" {
        fn mmap(
            address: *mut c_void,
            length: usize,
            protection: i32,
            flags: i32,
            descriptor: i32,
            offset: i64,
        ) -> *mut c_void;
        fn mprotect(address: *mut c_void, length: usize, protection: i32) -> i32;
        fn munmap(address: *mut c_void, length: usize) -> i32;
    }

    const PROT_READ: i32 = 1;
    const PROT_WRITE: i32 = 2;
    const PROT_EXEC: i32 = 4;
    const MAP_PRIVATE: i32 = 2;
    const MAP_ANONYMOUS: i32 = 0x20;

    pub(super) fn allocate(size: usize) -> Option<*mut u8> {
        // SAFETY: новое анонимное отображение без адреса — система сама выбирает место и
        // ничего существующего не трогает.
        let address = unsafe {
            mmap(
                std::ptr::null_mut(),
                size,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        (address as isize != -1 && !address.is_null()).then_some(address.cast())
    }

    pub(super) fn make_executable(start: *mut u8, size: usize) -> bool {
        // SAFETY: `[start, start + size)` — отображение из `allocate`.
        unsafe { mprotect(start.cast(), size, PROT_READ | PROT_EXEC) == 0 }
    }

    pub(super) fn release(start: *mut u8, size: usize) {
        // SAFETY: отображение из `allocate`; код в нём больше не выполняется (им владел
        // `CompiledProgram`, который освобождается).
        unsafe {
            munmap(start.cast(), size);
        }
    }
}

#[cfg(any(windows, flick_check_windows))]
#[allow(unsafe_code)]
mod system {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn VirtualAlloc(
            address: *mut c_void,
            size: usize,
            allocation_type: u32,
            protection: u32,
        ) -> *mut c_void;
        fn VirtualProtect(
            address: *mut c_void,
            size: usize,
            protection: u32,
            old_protection: *mut u32,
        ) -> i32;
        fn VirtualFree(address: *mut c_void, size: usize, free_type: u32) -> i32;
    }

    const MEM_COMMIT: u32 = 0x1000;
    const MEM_RESERVE: u32 = 0x2000;
    const MEM_RELEASE: u32 = 0x8000;
    const PAGE_READWRITE: u32 = 0x04;
    const PAGE_EXECUTE_READ: u32 = 0x20;

    pub(super) fn allocate(size: usize) -> Option<*mut u8> {
        // SAFETY: новая память без адреса — система сама выбирает место.
        let address = unsafe {
            VirtualAlloc(
                std::ptr::null_mut(),
                size,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        (!address.is_null()).then_some(address.cast())
    }

    pub(super) fn make_executable(start: *mut u8, size: usize) -> bool {
        let mut old = 0;
        // SAFETY: `[start, start + size)` — память из `allocate`.
        unsafe { VirtualProtect(start.cast(), size, PAGE_EXECUTE_READ, &mut old) != 0 }
    }

    pub(super) fn release(start: *mut u8, _size: usize) {
        // SAFETY: память из `allocate`; код в ней больше не выполняется.
        unsafe {
            VirtualFree(start.cast(), 0, MEM_RELEASE);
        }
    }
}

#[cfg(not(any(windows, flick_check_windows, all(unix, not(target_os = "macos")))))]
mod system {
    pub(super) fn allocate(_size: usize) -> Option<*mut u8> {
        None
    }

    pub(super) fn make_executable(_start: *mut u8, _size: usize) -> bool {
        false
    }

    pub(super) fn release(_start: *mut u8, _size: usize) {}
}

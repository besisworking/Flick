//! Загрузка драйвера Vulkan во время работы: `vkGetInstanceProcAddr` и `vkCreateInstance`.

use std::ffi::c_void;

use crate::vulkan::{CreateInstance, GetInstanceProcAddr};

/// Обе функции загрузчика Vulkan; ошибка — словами, если драйвера нет.
pub fn load() -> Result<(GetInstanceProcAddr, CreateInstance), String> {
    let get_instance_proc_address = open_loader()?;
    // SAFETY: `vkGetInstanceProcAddr` с пустым экземпляром отдаёт глобальные функции.
    let create =
        unsafe { get_instance_proc_address(std::ptr::null_mut(), c"vkCreateInstance".as_ptr()) };
    if create.is_null() {
        return Err("the Vulkan loader has no `vkCreateInstance`".to_string());
    }
    // SAFETY: подпись `vkCreateInstance` — из спецификации.
    let create = unsafe { std::mem::transmute::<*const c_void, CreateInstance>(create) };
    Ok((get_instance_proc_address, create))
}

#[cfg(windows)]
fn open_loader() -> Result<GetInstanceProcAddr, String> {
    use std::ffi::c_char;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryA(name: *const c_char) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *const c_void;
    }
    // SAFETY: имена кончаются нулём; библиотека не выгружается до конца процесса.
    let library = unsafe { LoadLibraryA(c"vulkan-1.dll".as_ptr()) };
    if library.is_null() {
        return Err("Vulkan is not installed (`vulkan-1.dll` was not found)".to_string());
    }
    let address = unsafe { GetProcAddress(library, c"vkGetInstanceProcAddr".as_ptr()) };
    if address.is_null() {
        return Err("`vulkan-1.dll` has no `vkGetInstanceProcAddr`".to_string());
    }
    // SAFETY: подпись — из спецификации Vulkan.
    Ok(unsafe { std::mem::transmute::<*const c_void, GetInstanceProcAddr>(address) })
}

#[cfg(unix)]
fn open_loader() -> Result<GetInstanceProcAddr, String> {
    let names = [c"libvulkan.so.1", c"libvulkan.so", c"libvulkan.1.dylib"];
    for name in names {
        // SAFETY: имя кончается нулём; библиотека не выгружается до конца процесса.
        let library = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if library.is_null() {
            continue;
        }
        let address = unsafe { libc::dlsym(library, c"vkGetInstanceProcAddr".as_ptr()) };
        if address.is_null() {
            continue;
        }
        // SAFETY: подпись — из спецификации Vulkan.
        return Ok(unsafe { std::mem::transmute::<*mut c_void, GetInstanceProcAddr>(address) });
    }
    Err("Vulkan is not installed (`libvulkan.so.1` was not found)".to_string())
}

#[cfg(not(any(windows, unix)))]
fn open_loader() -> Result<GetInstanceProcAddr, String> {
    Err("Vulkan is not supported on this system".to_string())
}

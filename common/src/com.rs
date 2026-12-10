//! CoTaskMemFree as Windows 7 has it.
//!
//! The `windows` crates declare `CoTaskMemFree` against `combase.dll`, which Windows 8 introduced; Windows 7's
//! `ole32.dll` exports the same function. A plain `#[link(name = "ole32")]` does not help: the linker finds the
//! `windows` crate's import first (same symbol name, different DLL), so the lookup is done at run time instead.
use core::ffi::c_void;
use std::sync::OnceLock;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

type Free = unsafe extern "system" fn(*const c_void);

fn free_fn() -> Option<Free> {
    static FREE: OnceLock<Option<Free>> = OnceLock::new();
    *FREE.get_or_init(|| unsafe {
        let dll: Vec<u16> = "ole32.dll".encode_utf16().chain([0]).collect();
        let lib = GetModuleHandleW(dll.as_ptr());
        if lib.is_null() {
            return None;
        }
        GetProcAddress(lib, c"CoTaskMemFree".as_ptr() as *const u8).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, Free>(f))
    })
}

/// Frees a block the shell allocated with CoTaskMemAlloc (a PWSTR from GetDisplayName, an ITEMIDLIST...).
/// Takes `Option` like the `windows` crate's `CoTaskMemFree`, so call sites read the same.
///
/// # Safety
/// `pv` must come from a COM task allocator and must not be used afterwards.
pub unsafe fn co_task_mem_free(pv: Option<*const c_void>) {
    if let (Some(p), Some(f)) = (pv, free_fn()) {
        unsafe { f(p) }
    }
}

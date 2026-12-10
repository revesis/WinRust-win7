//! DPI on Windows 7: no per-monitor awareness and no `GetDpiForSystem` (Windows 10 1607), so the system DPI comes from
//! the screen device context and the newer calls are looked up only where they exist.
use std::sync::OnceLock;
use windows_sys::Win32::{
    Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC, LOGPIXELSX},
    System::LibraryLoader::{GetModuleHandleW, GetProcAddress},
};

/// The system DPI (96 at 100 % scaling). GetDpiForSystem where it exists, else the screen DC's LOGPIXELSX.
pub fn system_dpi() -> i32 {
    type GetDpi = unsafe extern "system" fn() -> u32;
    static FN: OnceLock<Option<GetDpi>> = OnceLock::new();
    let f = *FN.get_or_init(|| unsafe {
        let dll: Vec<u16> = "user32.dll".encode_utf16().chain([0]).collect();
        let lib = GetModuleHandleW(dll.as_ptr());
        if lib.is_null() {
            return None;
        }
        GetProcAddress(lib, c"GetDpiForSystem".as_ptr() as *const u8).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, GetDpi>(f))
    });
    if let Some(f) = f {
        return unsafe { f() } as i32;
    }
    unsafe {
        let dc = GetDC(std::ptr::null_mut());
        if dc.is_null() {
            return 96;
        }
        let dpi = GetDeviceCaps(dc, LOGPIXELSX as i32);
        ReleaseDC(std::ptr::null_mut(), dc);
        dpi
    }
}

/// `SetThreadDpiAwarenessContext`: returns the previous context (to pass back to restore), 0 when the system has no such call.
pub fn set_thread_dpi_awareness(ctx: isize) -> isize {
    type SetCtx = unsafe extern "system" fn(isize) -> isize;
    static FN: OnceLock<Option<SetCtx>> = OnceLock::new();
    let f = *FN.get_or_init(|| unsafe {
        let dll: Vec<u16> = "user32.dll".encode_utf16().chain([0]).collect();
        let lib = GetModuleHandleW(dll.as_ptr());
        if lib.is_null() {
            return None;
        }
        GetProcAddress(lib, c"SetThreadDpiAwarenessContext".as_ptr() as *const u8).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, SetCtx>(f))
    });
    match f {
        Some(f) => unsafe { f(ctx) },
        None => 0,
    }
}

//! The icon font: a Lucide subset (`assets/icons.ttf`, built by `scripts/make-icon-font.py`) that is loaded into the
//! process privately and stands in for Segoe MDL2 Assets / Segoe Fluent Icons where Windows has neither — Windows 7.
//!
//! Every WinRust window draws its icons as private-use characters of the Segoe icon font (see `style::icon_face()`). On
//! Windows 7 those codepoints exist in no installed font, so they came out as empty boxes and dots. `face()` therefore
//! loads the bundled subset with `AddFontMemResourceEx`: it is private to the process, nothing is installed system-wide,
//! and it leaves with the process. `wide()` translates the Segoe codepoints to the subset's own ones on the way to
//! `DrawTextW`, so the strings in the code stay as they are — the Segoe codepoint is the key everywhere.
use std::{
    ffi::c_void,
    sync::OnceLock,
};
use windows_sys::Win32::Graphics::Gdi::AddFontMemResourceEx;

include!("iconfont_map.rs");

/// The family name of the bundled font: the generator renames the TTF, so it can never be confused with a real Lucide.
pub const FACE: &str = "WinRust Icons";
/// The subset, compiled in: 31 kB is cheaper than one more file the installer has to place and keep up to date.
const TTF: &[u8] = include_bytes!("../../assets/icons.ttf");

static BUNDLED: OnceLock<bool> = OnceLock::new();

/// The icon font this process draws with. Always a name `CreateFontW` can be given: the Segoe one when Windows has it,
/// else the bundled subset (loaded on first use, `style::segoe_icon_face()` as a last resort when even that fails).
pub(crate) fn face() -> &'static str {
    if *BUNDLED.get_or_init(load) { FACE } else { crate::style::segoe_icon_face() }
}

/// True when the icon glyphs come from the bundled font, so their codepoints have to be translated.
pub fn bundled() -> bool {
    crate::style::icon_face() == FACE
}

/// A glyph size for the icon font: the bundled subset draws its strokes thinner than Segoe's glyphs at the same size,
/// so it gets a little more room to look equally solid.
pub fn icon_px(px: i32) -> i32 {
    if bundled() { px * 9 / 8 } else { px }
}

/// `s` with its icon codepoints translated to the bundled font's (nothing else changes; borrowed when the Segoe fonts are
/// the ones in use, which is every Windows that has them).
pub fn text(s: &str) -> std::borrow::Cow<'_, str> {
    if !bundled() {
        return std::borrow::Cow::Borrowed(s);
    }
    std::borrow::Cow::Owned(s.chars().map(translate).collect())
}

/// `s` as a NUL-terminated UTF-16 buffer for the `...W` calls, icon codepoints translated to the bundled font's.
pub fn wide(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = text(s).encode_utf16().collect();
    v.push(0);
    v
}

/// Loads the subset privately; false = not loaded (Windows has Segoe, or GDI refused the font).
fn load() -> bool {
    if crate::style::has_segoe_icons() {
        return false;
    }
    // straight from the compiled-in bytes: no file on disk for another program to swap under the elevated bar (a font
    // parser fed by someone else's data), and the buffer is 'static, so GDI may keep it as long as it likes
    let mut count = 0u32;
    let handle = unsafe { AddFontMemResourceEx(TTF.as_ptr() as *const c_void, TTF.len() as u32, std::ptr::null(), &mut count) };
    !handle.is_null()
}

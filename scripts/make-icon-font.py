#!/usr/bin/env python3
"""Builds assets/icons.ttf: the Lucide glyphs for the icon codepoints this shell draws, renamed to "WinRust Icons".

Why: the bar, the panels and every other WinRust window draw icons as private-use characters of Segoe MDL2 Assets /
Segoe Fluent Icons (see `icon_face()` in common/src/style.rs). Windows 7 has neither, so on Windows 7 those glyphs came
out as boxes and dots. The bundled subset is loaded privately by common/src/iconfont.rs (AddFontResourceEx, FR_PRIVATE)
and used only when both Segoe icon fonts are missing; the Segoe codepoints stay the key, so no call site changed.

This also writes common/src/iconfont_map.rs — the table of "Segoe codepoint -> Lucide codepoint" that
iconfont::translate() applies when the bundled font is the one in use.

    python scripts/make-icon-font.py [--source <lucide.ttf>]

Without --source the upstream font is downloaded once into %TEMP%\\lucide.ttf (Lucide is ISC licensed; the subset keeps
its glyph outlines, so assets/icons.LICENSE.txt ships next to it).

Add an icon: put the Segoe codepoint and the Lucide name in MAP below and run this again.
"""
import argparse
import io
import os
import sys
import tempfile
import urllib.request

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FONT_OUT = os.path.join(ROOT, "assets", "icons.ttf")
MAP_OUT = os.path.join(ROOT, "common", "src", "iconfont_map.rs")
FAMILY = "WinRust Icons"
URL = "https://unpkg.com/lucide-static@1.89.0/font/lucide.ttf"

# Segoe MDL2 Assets / Fluent codepoint (what the code draws) -> Lucide icon name.
MAP = {
    # --- the bar itself, its tooltips and its flyouts ------------------------------------------------
    0xE700: "menu",             # Start menu header
    0xE701: "wifi",
    0xE702: "bluetooth",
    0xE704: "radio-tower",      # mobile hotspot
    0xE706: "sun-medium",       # brightness
    0xE708: "moon",             # night light / hibernate
    0xE709: "plane",            # airplane mode
    0xE70D: "chevron-down",
    0xE70E: "chevron-up",
    0xE711: "x",
    0xE713: "settings",
    0xE719: "shopping-bag",     # store
    0xE721: "search",
    0xE72E: "lock",
    0xE73E: "check",
    0xE740: "move",             # position and size
    0xE74F: "volume-x",         # muted
    0xE765: "keyboard",
    0xE767: "volume-2",
    0xE768: "play",
    0xE769: "pause",
    0xE76C: "ellipsis",         # "+N more" badge
    0xE774: "languages",
    0xE775: "keyboard",         # input language
    0xE776: "accessibility",
    0xE777: "rotate-ccw",       # restart / reset
    0xE790: "palette",          # theme and colors
    0xE7C4: "layout-grid",      # task view
    0xE7E8: "power",            # shut down
    0xE7F0: "captions",         # live captions
    0xE7F4: "monitor",          # project / windows and notifications
    0xE839: "cable",            # wired network
    0xE83E: "battery-charging",
    0xE83F: "battery",
    0xE892: "skip-back",
    0xE893: "skip-forward",
    0xE8A9: "panel-bottom",     # buttons on the bar
    0xE8B7: "folder",
    0xE8F1: "bookmark",         # saved looks
    0xE945: "leaf",             # energy saver
    0xE993: "volume-1",
    0xE994: "volume-2",
    0xE995: "volume-2",
    # --- explorer, settings, task manager, search ---------------------------------------------------
    0xE70F: "pencil",
    0xE710: "plus",
    0xE712: "ellipsis",
    0xE714: "video",
    0xE718: "pin",
    0xE71A: "play",
    0xE72A: "arrow-right",
    0xE72B: "arrow-left",
    0xE72C: "rotate-cw",
    0xE737: "layers-2",
    0xE74A: "arrow-down-narrow-wide",
    0xE74B: "arrow-down-wide-narrow",
    0xE753: "cloud",            # OneDrive
    0xE756: "square-terminal",
    0xE771: "palette",
    0xE77F: "clipboard-paste",
    0xE787: "calendar",
    0xE7A7: "undo-2",
    0xE7B3: "eye-off",          # hidden items
    0xE7BA: "scale",            # rules
    0xE7C3: "file",
    0xE7EF: "shield",           # run as administrator
    0xE80A: "layout-grid",
    0xE81C: "history",
    0xE838: "search",
    0xE894: "ellipsis",
    0xE895: "shield-check",
    0xE896: "download",
    0xE897: "book-open",
    0xE8A5: "file-plus",
    0xE8AC: "pencil-line",
    0xE8BB: "settings",
    0xE8C6: "scissors",
    0xE8C8: "copy",
    0xE8CB: "arrow-up-down",
    0xE8CE: "hard-drive",
    0xE8D2: "arrow-down-a-z",
    0xE8D6: "music-4",
    0xE8EA: "folder",
    0xE8EF: "calculator",
    0xE8F4: "folder-plus",
    0xE8FD: "arrow-up",
    0xE915: "clock-3",
    0xE91B: "eye",
    0xE921: "search",
    0xE943: "square-terminal",
    0xE946: "gauge",
    0xE9D2: "activity",
    0xE9D9: "list",
    0xE9F5: "settings-2",
    0xEA18: "shield",
    0xEA37: "list-tree",
    0xEA86: "puzzle",
    0xEC4A: "rocket",
    0xEDA2: "chart-pie",
}


def source_font(path):
    if not path:
        path = os.path.join(tempfile.gettempdir(), "lucide.ttf")
    if not os.path.isfile(path):
        print("downloading", URL)
        with urllib.request.urlopen(URL, timeout=60) as r:
            data = r.read()
        with open(path, "wb") as f:
            f.write(data)
    return path


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--source", help="the upstream lucide.ttf (downloaded when missing)")
    args = ap.parse_args()
    try:
        from fontTools import subset
        from fontTools.ttLib import TTFont
    except ImportError:
        sys.exit("needs fonttools: python -m pip install fonttools")

    font = TTFont(source_font(args.source), fontNumber=0)
    rev = {name: cp for cp, name in font.getBestCmap().items()}
    missing = sorted({n for n in MAP.values() if n not in rev})
    if missing:
        sys.exit("lucide has no such icons: " + ", ".join(missing))
    lucide_cp = {segoe: rev[name] for segoe, name in MAP.items()}
    if len(set(lucide_cp.values())) != len(set(lucide_cp)):
        pass  # two Segoe glyphs may share one Lucide icon (volume-2 says it twice): the subset keeps one copy

    # the upstream font ships a GSUB fontTools refuses to parse (and icons need no layout): drop it before subsetting
    for table in ("GSUB", "GPOS", "GDEF"):
        if table in font:
            del font[table]

    # subset: only the glyphs we mapped, the cmap keeps the codepoints the mapping points at
    opts = subset.Options()
    opts.layout_features = []
    opts.glyph_names = False
    opts.hinting = True
    opts.legacy_kern = False
    opts.drop_tables += ["GSUB", "GPOS", "GDEF", "kern", "DSIG", "LTSH", "VDMX", "hdmx"]
    opts.name_IDs = ["*"]
    opts.name_legacy = True
    opts.name_languages = ["*"]
    opts.notdef_outline = True
    opts.recommended_glyphs = True
    sub = subset.Subsetter(options=opts)
    sub.populate(unicodes=list(set(lucide_cp.values())))
    sub.subset(font)

    # a name of our own: the subset is not "lucide", and Windows must never mix it up with an installed lucide
    name = font["name"]
    for rec in list(name.names):
        if rec.nameID in (1, 3, 4, 6, 16, 18, 20, 21, 22):
            name.removeNames(nameID=rec.nameID, platformID=rec.platformID, platEncID=rec.platEncID, langID=rec.langID)
    for name_id, value in [
        (1, FAMILY),
        (2, "Regular"),
        (3, "WinRust Icons; subset of Lucide (ISC)"),
        (4, FAMILY),
        (6, FAMILY.replace(" ", "") + "-Regular"),
        (16, FAMILY),
        (17, "Regular"),
    ]:
        name.setName(value, name_id, 3, 1, 0x409)  # Windows, Unicode BMP, en-US
        name.setName(value, name_id, 1, 0, 0)      # Mac Roman, for older GDI paths

    os.makedirs(os.path.dirname(FONT_OUT), exist_ok=True)
    font.save(FONT_OUT)

    # the table paint() needs: Segoe codepoint -> Lucide codepoint
    lines = [
        "// Generated by scripts/make-icon-font.py — do not edit. Regenerate after changing the MAP there.",
        "//",
        "// Segoe MDL2 Assets codepoint (what the drawing code writes) -> the codepoint of the same icon in the bundled",
        "// \"WinRust Icons\" subset (assets/icons.ttf). Only used when that font is the one loaded.",
        "",
        "/// The icon behind a Segoe codepoint in the bundled font, or the character itself when it has no icon there.",
        "pub(crate) fn translate(c: char) -> char {",
        "    match c as u32 {",
    ]
    for segoe in sorted(lucide_cp):
        lines.append(f"        0x{segoe:04X} => '\\u{{{lucide_cp[segoe]:x}}}',")
    lines += ["        _ => c,", "    }", "}", ""]
    with open(MAP_OUT, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(lines))

    print(f"{FONT_OUT}: {len(set(lucide_cp.values()))} glyphs, {os.path.getsize(FONT_OUT)} bytes")
    print(f"{MAP_OUT}: {len(lucide_cp)} codepoints")


if __name__ == "__main__":
    main()

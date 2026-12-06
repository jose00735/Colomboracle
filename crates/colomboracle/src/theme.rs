//! Spider-Man-inspired palette (colours only; no logos or names). Mirrors
//! `extension/theme.css`; keep both in sync.

use cpui::{Color, Theme};

pub const SPIDER_RED: u32 = 0xD7263D;
pub const SPIDER_RED_DEEP: u32 = 0x9E1B2B;
pub const SPIDER_BLUE: u32 = 0x1F3A93;
pub const SPIDER_BLUE_NIGHT: u32 = 0x0C1633;
pub const SPIDER_BLUE_INK: u32 = 0x16224A;
pub const WEB_LINE: u32 = 0x2A3A6B;
pub const LENS_WHITE: u32 = 0xF5F7FF;
pub const OK: u32 = 0x2EB872;
pub const WARN: u32 = 0xF2B134;

pub fn dark() -> Theme {
    let mut t = Theme::dark().with_accent(Color::hex(SPIDER_RED));
    t.background = Color::hex(SPIDER_BLUE_NIGHT);
    t.surface = Color::hex(SPIDER_BLUE_INK);
    t.muted = Color::hex(0x1B2A57);
    t.muted_foreground = Color::hex(0xB9C2E0);
    t.foreground = Color::hex(LENS_WHITE);
    t.border = Color::hex(WEB_LINE);
    t.border_strong = Color::hex(0x3B4F8C);
    t.accent = Color::hex(SPIDER_RED);
    t.accent_hover = Color::hex(0xC21F35);
    t.accent_active = Color::hex(SPIDER_RED_DEEP);
    t.accent_foreground = Color::hex(LENS_WHITE);
    t.secondary = Color::hex(SPIDER_BLUE);
    t.secondary_foreground = Color::hex(LENS_WHITE);
    t.success = Color::hex(OK);
    t.warning = Color::hex(WARN);
    t.ring = Color::hex(LENS_WHITE);
    t.selection = Color::hex(SPIDER_BLUE);
    t
}

pub fn light() -> Theme {
    let mut t = Theme::light().with_accent(Color::hex(SPIDER_RED));
    t.accent_hover = Color::hex(0xC21F35);
    t.accent_active = Color::hex(SPIDER_RED_DEEP);
    t.secondary = Color::hex(SPIDER_BLUE);
    t.secondary_foreground = Color::hex(LENS_WHITE);
    t.ring = Color::hex(SPIDER_BLUE);
    t
}

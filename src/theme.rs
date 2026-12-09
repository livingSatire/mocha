//! Catppuccin Mocha palette (MIT — https://github.com/catppuccin/catppuccin)
//! as named constants, role mapping, and config overrides.
//!
//! Role mapping: keywords Mauve, functions Blue, types Yellow, strings Green,
//! numbers/constants Peach, operators Sky, macros/attributes Teal, errors Red,
//! warnings Yellow, info/hints Sapphire, cursor/active accents Rosewater,
//! comments/line numbers Overlay0, default text Text, secondary Subtext0,
//! selection Surface0, inactive selection Surface1, borders/gutters Crust
//! (as a foreground colour — the editor background itself is never painted).

use std::collections::HashMap;

use ratatui::style::Color;

pub const BASE: Color = Color::Rgb(0x1e, 0x1e, 0x2e);
pub const MANTLE: Color = Color::Rgb(0x18, 0x18, 0x25);
pub const CRUST: Color = Color::Rgb(0x11, 0x11, 0x1b);
pub const SURFACE0: Color = Color::Rgb(0x31, 0x32, 0x44);
pub const SURFACE1: Color = Color::Rgb(0x45, 0x47, 0x5a);
pub const OVERLAY0: Color = Color::Rgb(0x6c, 0x70, 0x86);
pub const TEXT: Color = Color::Rgb(0xcd, 0xd6, 0xf4);
pub const SUBTEXT0: Color = Color::Rgb(0xa6, 0xad, 0xc8);
pub const MAUVE: Color = Color::Rgb(0xcb, 0xa6, 0xf7);
pub const BLUE: Color = Color::Rgb(0x89, 0xb4, 0xfa);
pub const YELLOW: Color = Color::Rgb(0xf9, 0xe2, 0xaf);
pub const GREEN: Color = Color::Rgb(0xa6, 0xe3, 0xa1);
pub const PEACH: Color = Color::Rgb(0xfa, 0xb3, 0x87);
pub const SKY: Color = Color::Rgb(0x89, 0xdc, 0xeb);
pub const TEAL: Color = Color::Rgb(0x94, 0xe2, 0xd5);
pub const RED: Color = Color::Rgb(0xf3, 0x8b, 0xa8);
pub const SAPPHIRE: Color = Color::Rgb(0x74, 0xc7, 0xec);
pub const ROSEWATER: Color = Color::Rgb(0xf5, 0xe0, 0xdc);

/// Parse "#rrggbb" into a ratatui colour.
pub fn hex_color(s: &str) -> Option<Color> {
    let h = s.trim().strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&h[0..2], 16).ok()?;
    let g = u8::from_str_radix(&h[2..4], 16).ok()?;
    let b = u8::from_str_radix(&h[4..6], 16).ok()?;
    Some(Color::Rgb(r, g, b))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Theme {
    pub base: Color,
    pub mantle: Color,
    pub crust: Color,
    pub surface0: Color,
    pub surface1: Color,
    pub overlay0: Color,
    pub text: Color,
    pub subtext0: Color,
    pub mauve: Color,
    pub blue: Color,
    pub yellow: Color,
    pub green: Color,
    pub peach: Color,
    pub sky: Color,
    pub teal: Color,
    pub red: Color,
    pub sapphire: Color,
    pub rosewater: Color,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            base: BASE,
            mantle: MANTLE,
            crust: CRUST,
            surface0: SURFACE0,
            surface1: SURFACE1,
            overlay0: OVERLAY0,
            text: TEXT,
            subtext0: SUBTEXT0,
            mauve: MAUVE,
            blue: BLUE,
            yellow: YELLOW,
            green: GREEN,
            peach: PEACH,
            sky: SKY,
            teal: TEAL,
            red: RED,
            sapphire: SAPPHIRE,
            rosewater: ROSEWATER,
        }
    }
}

impl Theme {
    /// Defaults with overrides applied. Keys are palette names
    /// ("mauve", "surface0", …); invalid values are ignored.
    pub fn from_overrides(overrides: &HashMap<String, String>) -> Self {
        let mut t = Theme::default();
        for (key, val) in overrides {
            let Some(c) = hex_color(val) else { continue };
            match key.to_ascii_lowercase().as_str() {
                "base" => t.base = c,
                "mantle" => t.mantle = c,
                "crust" => t.crust = c,
                "surface0" => t.surface0 = c,
                "surface1" => t.surface1 = c,
                "overlay0" => t.overlay0 = c,
                "text" => t.text = c,
                "subtext0" => t.subtext0 = c,
                "mauve" => t.mauve = c,
                "blue" => t.blue = c,
                "yellow" => t.yellow = c,
                "green" => t.green = c,
                "peach" => t.peach = c,
                "sky" => t.sky = c,
                "teal" => t.teal = c,
                "red" => t.red = c,
                "sapphire" => t.sapphire = c,
                "rosewater" => t.rosewater = c,
                _ => {}
            }
        }
        t
    }

    // Role accessors (the mapping described in the module docs).
    pub fn keyword_color(&self) -> Color {
        self.mauve
    }
    pub fn function_color(&self) -> Color {
        self.blue
    }
    pub fn type_color(&self) -> Color {
        self.yellow
    }
    pub fn string_color(&self) -> Color {
        self.green
    }
    pub fn number_color(&self) -> Color {
        self.peach
    }
    pub fn operator_color(&self) -> Color {
        self.sky
    }
    pub fn macro_color(&self) -> Color {
        self.teal
    }
    pub fn error_color(&self) -> Color {
        self.red
    }
    pub fn warning_color(&self) -> Color {
        self.yellow
    }
    pub fn info_color(&self) -> Color {
        self.sapphire
    }
    pub fn cursor_color(&self) -> Color {
        self.rosewater
    }
    pub fn comment_color(&self) -> Color {
        self.overlay0
    }
    pub fn selection_bg(&self) -> Color {
        self.surface0
    }
    pub fn inactive_selection_bg(&self) -> Color {
        self.surface1
    }
    pub fn border_color(&self) -> Color {
        self.crust
    }
    pub fn sidebar_bg(&self) -> Color {
        self.mantle
    }
    pub fn status_bg(&self) -> Color {
        self.mantle
    }
    pub fn default_text(&self) -> Color {
        self.text
    }
    pub fn secondary_text(&self) -> Color {
        self.subtext0
    }

    /// Map a tree-sitter highlight capture name (e.g. "keyword.control",
    /// "string.special", "type.builtin") to a role colour.
    pub fn capture_color(&self, capture: &str) -> Color {
        let c = capture;
        if c.starts_with("error") {
            self.error_color()
        } else if c.contains("warning") {
            self.warning_color()
        } else if c.contains("hint") || c.contains("info") {
            self.info_color()
        } else if c.starts_with("comment") {
            self.comment_color()
        } else if c.starts_with("keyword") {
            self.keyword_color()
        } else if c.starts_with("string") {
            self.string_color()
        } else if c.starts_with("number") || c.starts_with("constant") {
            self.number_color()
        } else if c.starts_with("type") || c.starts_with("namespace") || c.starts_with("module") {
            self.type_color()
        } else if c.starts_with("function") || c.starts_with("method") {
            self.function_color()
        } else if c.starts_with("macro") || c.starts_with("attribute") {
            self.macro_color()
        } else if c.starts_with("operator") {
            self.operator_color()
        } else if c.starts_with("punctuation") {
            self.secondary_text()
        } else if c.starts_with("label") {
            self.operator_color()
        } else if c.starts_with("variable.builtin") || c.starts_with("variable.parameter") {
            self.secondary_text()
        } else {
            self.default_text()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_constants_exact() {
        assert_eq!(BASE, Color::Rgb(0x1e, 0x1e, 0x2e));
        assert_eq!(MANTLE, Color::Rgb(0x18, 0x18, 0x25));
        assert_eq!(CRUST, Color::Rgb(0x11, 0x11, 0x1b));
        assert_eq!(ROSEWATER, Color::Rgb(0xf5, 0xe0, 0xdc));
        assert_eq!(SAPPHIRE, Color::Rgb(0x74, 0xc7, 0xec));
        let t = Theme::default();
        assert_eq!(t.mauve, MAUVE);
        assert_eq!(t.keyword_color(), MAUVE);
        assert_eq!(t.cursor_color(), ROSEWATER);
        assert_eq!(t.selection_bg(), SURFACE0);
        assert_eq!(t.inactive_selection_bg(), SURFACE1);
        assert_eq!(t.border_color(), CRUST);
    }

    #[test]
    fn hex_parsing() {
        assert_eq!(hex_color("#cba6f7"), Some(MAUVE));
        assert_eq!(hex_color(" #89B4FA "), Some(BLUE));
        assert_eq!(hex_color("cba6f7"), None);
        assert_eq!(hex_color("#xyz123"), None);
        assert_eq!(hex_color("#12345"), None);
        assert_eq!(hex_color(""), None);
    }

    #[test]
    fn overrides_applied_and_junk_ignored() {
        let mut m = HashMap::new();
        m.insert("mauve".to_string(), "#ff0000".to_string());
        m.insert("bogus".to_string(), "#00ff00".to_string());
        m.insert("blue".to_string(), "not-a-color".to_string());
        let t = Theme::from_overrides(&m);
        assert_eq!(t.mauve, Color::Rgb(0xff, 0, 0));
        assert_eq!(t.blue, BLUE); // invalid value ignored
    }

    #[test]
    fn capture_mapping() {
        let t = Theme::default();
        assert_eq!(t.capture_color("keyword.control"), MAUVE);
        assert_eq!(t.capture_color("function.call"), BLUE);
        assert_eq!(t.capture_color("type.builtin"), YELLOW);
        assert_eq!(t.capture_color("string.special"), GREEN);
        assert_eq!(t.capture_color("constant.numeric"), PEACH);
        assert_eq!(t.capture_color("operator"), SKY);
        assert_eq!(t.capture_color("macro"), TEAL);
        assert_eq!(t.capture_color("comment"), OVERLAY0);
        assert_eq!(t.capture_color("error"), RED);
        assert_eq!(t.capture_color("variable"), TEXT);
    }
}

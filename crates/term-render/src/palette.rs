//! Terminal color themes (Dark / Light) and xterm-256 / 24-bit RGB resolution.

use vt100::Color;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub const fn dim(self) -> Self {
        Self {
            r: (self.r as u16 * 2 / 3) as u8,
            g: (self.g as u16 * 2 / 3) as u8,
            b: (self.b as u16 * 2 / 3) as u8,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub default_fg: Rgb,
    pub default_bg: Rgb,
    pub cursor: Rgb,
    pub ansi: [Rgb; 16],
}

/// Catppuccin-Mocha-inspired dark terminal palette.
pub const DARK: Palette = Palette {
    default_fg: Rgb::new(0xcd, 0xd6, 0xf4),
    default_bg: Rgb::new(0x1e, 0x1e, 0x2e),
    cursor: Rgb::new(0xf5, 0xe0, 0xdc),
    ansi: [
        Rgb::new(0x45, 0x47, 0x5a), // 0 black
        Rgb::new(0xf3, 0x8b, 0xa8), // 1 red
        Rgb::new(0xa6, 0xe3, 0xa1), // 2 green
        Rgb::new(0xf9, 0xe2, 0xaf), // 3 yellow
        Rgb::new(0x89, 0xb4, 0xfa), // 4 blue
        Rgb::new(0xcb, 0xa6, 0xf7), // 5 magenta
        Rgb::new(0x94, 0xe2, 0xd5), // 6 cyan
        Rgb::new(0xba, 0xc2, 0xde), // 7 white
        Rgb::new(0x58, 0x5b, 0x70), // 8 bright black
        Rgb::new(0xf3, 0x8b, 0xa8), // 9 bright red
        Rgb::new(0xa6, 0xe3, 0xa1), // 10 bright green
        Rgb::new(0xf9, 0xe2, 0xaf), // 11 bright yellow
        Rgb::new(0x89, 0xb4, 0xfa), // 12 bright blue
        Rgb::new(0xcb, 0xa6, 0xf7), // 13 bright magenta
        Rgb::new(0x94, 0xe2, 0xd5), // 14 bright cyan
        Rgb::new(0xa6, 0xad, 0xc8), // 15 bright white
    ],
};

/// Catppuccin-Latte-inspired light terminal palette.
pub const LIGHT: Palette = Palette {
    default_fg: Rgb::new(0x4c, 0x4f, 0x69),
    default_bg: Rgb::new(0xef, 0xf1, 0xf5),
    cursor: Rgb::new(0xdc, 0x8a, 0x78),
    ansi: [
        Rgb::new(0x5c, 0x5f, 0x77), // 0 black
        Rgb::new(0xd2, 0x0f, 0x39), // 1 red
        Rgb::new(0x40, 0xa0, 0x2b), // 2 green
        Rgb::new(0xdf, 0x8e, 0x1d), // 3 yellow
        Rgb::new(0x1e, 0x66, 0xf5), // 4 blue
        Rgb::new(0x88, 0x39, 0xef), // 5 magenta
        Rgb::new(0x17, 0x92, 0x99), // 6 cyan
        Rgb::new(0xac, 0xb0, 0xbe), // 7 white
        Rgb::new(0x6c, 0x6f, 0x85), // 8 bright black
        Rgb::new(0xd2, 0x0f, 0x39), // 9 bright red
        Rgb::new(0x40, 0xa0, 0x2b), // 10 bright green
        Rgb::new(0xdf, 0x8e, 0x1d), // 11 bright yellow
        Rgb::new(0x1e, 0x66, 0xf5), // 12 bright blue
        Rgb::new(0x88, 0x39, 0xef), // 13 bright magenta
        Rgb::new(0x17, 0x92, 0x99), // 14 bright cyan
        Rgb::new(0xbc, 0xc0, 0xcc), // 15 bright white
    ],
};

pub const fn theme(dark: bool) -> &'static Palette {
    if dark { &DARK } else { &LIGHT }
}

/// Resolves a `vt100::Color` into concrete RGB using `palette`. O(1).
pub fn resolve(color: Color, default: Rgb, palette: &Palette) -> Rgb {
    match color {
        Color::Default => default,
        Color::Idx(i) => match i {
            0..=15 => palette.ansi[i as usize],
            16..=231 => {
                let idx = i - 16;
                let r = cube_component(idx / 36);
                let g = cube_component((idx % 36) / 6);
                let b = cube_component(idx % 6);
                Rgb::new(r, g, b)
            }
            232..=255 => {
                let v = 8 + (i - 232) * 10;
                Rgb::new(v, v, v)
            }
        },
        Color::Rgb(r, g, b) => Rgb::new(r, g, b),
    }
}

const fn cube_component(level: u8) -> u8 {
    if level == 0 { 0 } else { 55 + level * 40 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_256_and_rgb() {
        assert_eq!(
            resolve(Color::Default, DARK.default_fg, &DARK),
            DARK.default_fg
        );
        assert_eq!(
            resolve(Color::Idx(196), DARK.default_fg, &DARK),
            Rgb::new(255, 0, 0)
        );
        assert_eq!(
            resolve(Color::Idx(232), DARK.default_fg, &DARK),
            Rgb::new(8, 8, 8)
        );
        assert_eq!(
            resolve(Color::Rgb(1, 2, 3), DARK.default_fg, &DARK),
            Rgb::new(1, 2, 3)
        );
    }
}

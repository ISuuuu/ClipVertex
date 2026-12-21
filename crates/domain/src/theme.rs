/// Single Source of Truth theme palette & alpha math (1:1 port of v3.9.0 ThemePalette.cs)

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

    pub const fn with_alpha(self, a: u8) -> Rgba {
        Rgba {
            r: self.r,
            g: self.g,
            b: self.b,
            a,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub fn to_f32_tuple(self) -> (f32, f32, f32, f32) {
        (
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
            self.a as f32 / 255.0,
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PaletteSpec {
    pub is_light: bool,
    pub canvas: Rgb,
    pub header: Rgb,
    pub surface: Rgb,
    pub surface_hover: Rgb,
    pub border: Rgb,
    pub text_primary: Rgb,
    pub text_secondary: Rgb,
    pub accent: Rgb,
    pub code_bg: Rgb,
    pub code_text: Rgb,
    pub input_bg: Rgb,
    pub code_key: Rgb,
    pub code_str: Rgb,
    pub code_brace: Rgb,
    pub code_num: Rgb,
    pub link: Rgb,
    pub warning: Rgb,
    pub success: Rgb,
    pub danger: Rgb,
    pub favorite: Rgb,
}

pub const DARK_SPEC: PaletteSpec = PaletteSpec {
    is_light: false,
    canvas: Rgb::new(0x0E, 0x10, 0x15),
    header: Rgb::new(0x13, 0x16, 0x1D),
    surface: Rgb::new(0x19, 0x1D, 0x26),
    surface_hover: Rgb::new(0x22, 0x28, 0x34),
    border: Rgb::new(0x2B, 0x31, 0x40),
    text_primary: Rgb::new(0xF3, 0xF5, 0xF9),
    text_secondary: Rgb::new(0x98, 0xA2, 0xB3),
    accent: Rgb::new(0x3B, 0x82, 0xF6),
    code_bg: Rgb::new(0x11, 0x14, 0x1B),
    code_text: Rgb::new(0xA7, 0xF3, 0xD0),
    input_bg: Rgb::new(0x13, 0x16, 0x1E),
    code_key: Rgb::new(0x7D, 0xD3, 0xFC),
    code_str: Rgb::new(0xFD, 0xBA, 0x74),
    code_brace: Rgb::new(0x94, 0xA3, 0xB8),
    code_num: Rgb::new(0xD8, 0xB4, 0xFE),
    link: Rgb::new(0x60, 0xA5, 0xFA),
    warning: Rgb::new(0xFB, 0xBF, 0x24),
    success: Rgb::new(0x34, 0xD3, 0x99),
    danger: Rgb::new(0xF8, 0x71, 0x71),
    favorite: Rgb::new(0xFB, 0x71, 0x85),
};

pub const LIGHT_SPEC: PaletteSpec = PaletteSpec {
    is_light: true,
    canvas: Rgb::new(0xF2, 0xF4, 0xF8),
    header: Rgb::new(0xF8, 0xFA, 0xFC),
    surface: Rgb::new(0xFF, 0xFF, 0xFF),
    surface_hover: Rgb::new(0xEB, 0xF0, 0xF7),
    border: Rgb::new(0xDC, 0xE2, 0xEC),
    text_primary: Rgb::new(0x11, 0x18, 0x27),
    text_secondary: Rgb::new(0x5B, 0x64, 0x74),
    accent: Rgb::new(0x25, 0x63, 0xEB),
    code_bg: Rgb::new(0xF4, 0xF6, 0xFA),
    code_text: Rgb::new(0x0F, 0x76, 0x6E),
    input_bg: Rgb::new(0xEA, 0xEE, 0xF5),
    code_key: Rgb::new(0x03, 0x69, 0xA1),
    code_str: Rgb::new(0xB4, 0x53, 0x09),
    code_brace: Rgb::new(0x64, 0x74, 0x8B),
    code_num: Rgb::new(0x7C, 0x3A, 0xED),
    link: Rgb::new(0x1D, 0x4E, 0xD8),
    warning: Rgb::new(0xB4, 0x53, 0x09),
    success: Rgb::new(0x05, 0x96, 0x69),
    danger: Rgb::new(0xDC, 0x26, 0x26),
    favorite: Rgb::new(0xE1, 0x1D, 0x48),
};

pub const AURORA_SPEC: PaletteSpec = PaletteSpec {
    is_light: false,
    canvas: Rgb::new(0x0D, 0x14, 0x13),
    header: Rgb::new(0x11, 0x1B, 0x19),
    surface: Rgb::new(0x16, 0x23, 0x20),
    surface_hover: Rgb::new(0x1F, 0x31, 0x2D),
    border: Rgb::new(0x29, 0x3F, 0x3A),
    text_primary: Rgb::new(0xEE, 0xF8, 0xF5),
    text_secondary: Rgb::new(0x8D, 0xB0, 0xA5),
    accent: Rgb::new(0x10, 0xB9, 0x81),
    code_bg: Rgb::new(0x0F, 0x18, 0x16),
    code_text: Rgb::new(0x6E, 0xE7, 0xB7),
    input_bg: Rgb::new(0x12, 0x1C, 0x1A),
    code_key: Rgb::new(0x5E, 0xEA, 0xD4),
    code_str: Rgb::new(0xFC, 0xD3, 0x4D),
    code_brace: Rgb::new(0x94, 0xB0, 0xA7),
    code_num: Rgb::new(0xA5, 0xB4, 0xFC),
    link: Rgb::new(0x34, 0xD3, 0x99),
    warning: Rgb::new(0xFB, 0xBF, 0x24),
    success: Rgb::new(0x34, 0xD3, 0x99),
    danger: Rgb::new(0xF8, 0x71, 0x71),
    favorite: Rgb::new(0xFB, 0x71, 0x85),
};

pub const SUNSET_SPEC: PaletteSpec = PaletteSpec {
    is_light: false,
    canvas: Rgb::new(0x14, 0x0F, 0x14),
    header: Rgb::new(0x1A, 0x14, 0x1A),
    surface: Rgb::new(0x22, 0x1A, 0x22),
    surface_hover: Rgb::new(0x2E, 0x23, 0x2E),
    border: Rgb::new(0x3C, 0x2E, 0x3C),
    text_primary: Rgb::new(0xFB, 0xF3, 0xF5),
    text_secondary: Rgb::new(0xB6, 0x9A, 0xA8),
    accent: Rgb::new(0xF9, 0x73, 0x16),
    code_bg: Rgb::new(0x16, 0x11, 0x16),
    code_text: Rgb::new(0xFD, 0xBA, 0x74),
    input_bg: Rgb::new(0x1B, 0x15, 0x1B),
    code_key: Rgb::new(0xFD, 0xA4, 0xAF),
    code_str: Rgb::new(0xFD, 0xE0, 0x47),
    code_brace: Rgb::new(0xB0, 0x9A, 0xA8),
    code_num: Rgb::new(0xD8, 0xB4, 0xFE),
    link: Rgb::new(0xFB, 0x92, 0x3C),
    warning: Rgb::new(0xFB, 0xBF, 0x24),
    success: Rgb::new(0x34, 0xD3, 0x99),
    danger: Rgb::new(0xFB, 0x71, 0x85),
    favorite: Rgb::new(0xF4, 0x3F, 0x5E),
};

pub const OCEAN_SPEC: PaletteSpec = PaletteSpec {
    is_light: false,
    canvas: Rgb::new(0x0C, 0x12, 0x1A),
    header: Rgb::new(0x10, 0x18, 0x23),
    surface: Rgb::new(0x16, 0x21, 0x2F),
    surface_hover: Rgb::new(0x1F, 0x2E, 0x41),
    border: Rgb::new(0x29, 0x3B, 0x52),
    text_primary: Rgb::new(0xF0, 0xF7, 0xFF),
    text_secondary: Rgb::new(0x90, 0xA6, 0xBF),
    accent: Rgb::new(0x0E, 0xA5, 0xE9),
    code_bg: Rgb::new(0x0E, 0x15, 0x1F),
    code_text: Rgb::new(0x7D, 0xD3, 0xFC),
    input_bg: Rgb::new(0x11, 0x1A, 0x26),
    code_key: Rgb::new(0x67, 0xE8, 0xF9),
    code_str: Rgb::new(0xFD, 0xBA, 0x74),
    code_brace: Rgb::new(0x94, 0xA8, 0xC0),
    code_num: Rgb::new(0xC4, 0xB5, 0xFD),
    link: Rgb::new(0x38, 0xBD, 0xF8),
    warning: Rgb::new(0xFB, 0xBF, 0x24),
    success: Rgb::new(0x34, 0xD3, 0x99),
    danger: Rgb::new(0xF8, 0x71, 0x71),
    favorite: Rgb::new(0xFB, 0x71, 0x85),
};

pub fn get_spec(theme_mode: &str) -> PaletteSpec {
    if theme_mode.eq_ignore_ascii_case("Light") {
        LIGHT_SPEC
    } else if theme_mode.eq_ignore_ascii_case("Aurora") {
        AURORA_SPEC
    } else if theme_mode.eq_ignore_ascii_case("Sunset") {
        SUNSET_SPEC
    } else if theme_mode.eq_ignore_ascii_case("Ocean") {
        OCEAN_SPEC
    } else {
        DARK_SPEC
    }
}

pub fn is_light_theme(theme_mode: &str) -> bool {
    theme_mode.eq_ignore_ascii_case("Light")
}

/// 0% transparency = 1.0 fully opaque; prevent bogus <= 0.001 values from clamping to 0.15 (85% transparency)
pub fn normalize_window_opacity(raw: f64) -> f64 {
    if !raw.is_finite() || raw <= 0.001 {
        1.0
    } else {
        raw.clamp(0.15, 1.0)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ComputedAlphas {
    pub canvas_alpha: u8,
    pub header_alpha: u8,
    pub card_alpha: u8,
}

pub fn compute_alphas(backdrop_material: &str, raw_opacity: f64) -> ComputedAlphas {
    let op = normalize_window_opacity(raw_opacity);
    let is_mica = backdrop_material.eq_ignore_ascii_case("Mica");
    let is_acrylic = backdrop_material.eq_ignore_ascii_case("Acrylic");

    if is_mica || is_acrylic {
        let base_alpha = (op * 255.0).round() as i32;
        let canvas_a = if is_acrylic {
            (base_alpha - 60).clamp(38, 255) as u8
        } else {
            (base_alpha - 25).clamp(72, 255) as u8
        };
        let header_a = (canvas_a as i32 + 24).clamp(64, 255) as u8;
        let card_a = (canvas_a as i32 + 42).clamp(118, 255) as u8;
        ComputedAlphas {
            canvas_alpha: canvas_a,
            header_alpha: header_a,
            card_alpha: card_a,
        }
    } else {
        let canvas_a = (op * 255.0).round().clamp(38.0, 255.0) as u8;
        let header_a = ((op * 0.96).min(1.0) * 255.0).round().clamp(45.0, 255.0) as u8;
        let card_a = ((op + 0.08).min(1.0) * 255.0).round().clamp(96.0, 255.0) as u8;
        ComputedAlphas {
            canvas_alpha: canvas_a,
            header_alpha: header_a,
            card_alpha: card_a,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(c: Rgb) -> f64 {
        fn linear(v: u8) -> f64 {
            let s = v as f64 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
    }

    fn contrast_ratio(a: Rgb, b: Rgb) -> f64 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn all_themes_meet_text_and_semantic_contrast_floors() {
        for (name, spec) in [
            ("Dark", DARK_SPEC),
            ("Light", LIGHT_SPEC),
            ("Aurora", AURORA_SPEC),
            ("Sunset", SUNSET_SPEC),
            ("Ocean", OCEAN_SPEC),
        ] {
            let primary = contrast_ratio(spec.text_primary, spec.surface);
            let secondary = contrast_ratio(spec.text_secondary, spec.surface);
            let link = contrast_ratio(spec.link, spec.surface);
            let warning = contrast_ratio(spec.warning, spec.surface);
            assert!(
                primary >= 7.0,
                "{name} text_primary contrast too low: {primary:.2}"
            );
            assert!(
                secondary >= 4.5,
                "{name} text_secondary contrast too low: {secondary:.2}"
            );
            assert!(link >= 4.5, "{name} link contrast too low: {link:.2}");
            assert!(
                warning >= 4.5,
                "{name} warning contrast too low: {warning:.2}"
            );
        }
    }
}

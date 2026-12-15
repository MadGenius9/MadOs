//! Shared look of the MadOS GTK apps (ADR-012).
//!
//! The desktop theme lives in `product/product.toml` (`[theme]`); this turns
//! it into GTK CSS that every MadOS app loads before its own rules, so the
//! apps match the desktop whichever GTK theme is underneath (Breeze under
//! Plasma, Adwaita elsewhere). Plain strings: no GTK dependency here.

use crate::Product;

fn rgb(hex: &str) -> Option<[f64; 3]> {
    let h = hex.strip_prefix('#').filter(|h| h.len() == 6)?;
    let c = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok().map(f64::from);
    Some([c(0)?, c(2)?, c(4)?])
}

fn luminance(c: [f64; 3]) -> f64 {
    let ch = |v: f64| {
        let s = v / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * ch(c[0]) + 0.7152 * ch(c[1]) + 0.0722 * ch(c[2])
}

/// `accent`, darkened just enough for white text on it (WCAG 4.5:1); the
/// same rule as scripts/theme.py uses for the desktop's selection colour.
pub fn accent_for_white_text(accent: &str) -> String {
    let Some(c) = rgb(accent) else {
        return accent.to_string();
    };
    let mut t = 0.0;
    loop {
        let d = c.map(|v| (v * (1.0 - t)).round());
        if 1.05 / (luminance(d) + 0.05) >= 4.5 || t >= 1.0 {
            return format!("#{:02x}{:02x}{:02x}", d[0] as u8, d[1] as u8, d[2] as u8);
        }
        t += 0.02;
    }
}

/// Base GTK CSS for MadOS apps: window surfaces, text, accent, focus glow.
pub fn base_css(product: &Product) -> String {
    let t = &product.theme;
    let b = &product.branding;
    let strong = accent_for_white_text(&b.accent);
    format!(
        r#"
        window, window.background {{ background-color: {surface}; color: {text}; }}
        * {{ font-family: "{ui_font}", sans-serif; }}
        .dim-label {{ color: {text_dim}; opacity: 1; }}
        .card {{ background-color: {surface_alt}; border: 1px solid {border}; border-radius: 12px; }}
        stacksidebar, stacksidebar list {{ background-color: {background}; }}
        stacksidebar row {{ border-radius: 8px; margin: 1px 6px; color: {text_dim}; }}
        stacksidebar row:selected {{ background-color: alpha({accent}, 0.22); color: {text};
                                     box-shadow: inset 3px 0 0 {accent}; }}
        button.suggested-action {{ background: {strong}; color: white; border: none;
                                   box-shadow: 0 0 12px alpha({accent}, 0.45); }}
        button.suggested-action:hover {{ box-shadow: 0 0 16px alpha({glow}, 0.45); }}
        button.suggested-action:disabled {{ opacity: 0.45; box-shadow: none; }}
        switch:checked {{ background-color: {accent}; }}
        levelbar block.filled {{ background-color: {accent}; }}
        scale highlight {{ background: linear-gradient(to right, {accent}, {accent2}); }}
        *:focus-visible {{ outline-color: alpha({glow}, 0.8); }}
        "#,
        surface = t.surface,
        surface_alt = t.surface_alt,
        background = t.background,
        border = t.border,
        text = t.text,
        text_dim = t.text_dim,
        glow = t.glow,
        ui_font = t.ui_font,
        accent = b.accent,
        accent2 = b.accent_secondary,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_uses_theme_colours() {
        let p = Product::embedded();
        let css = base_css(&p);
        assert!(css.contains(&p.theme.surface));
        assert!(css.contains(&p.branding.accent));
        assert!(css.contains(&p.theme.ui_font));
        assert!(!css.contains("{surface}"));
    }

    #[test]
    fn accent_for_white_text_matches_theme_script() {
        // scripts/theme.py selection() gives the same for the product accent.
        assert_eq!(accent_for_white_text("#7c5cff"), "#7758f5");
        assert_eq!(accent_for_white_text("#000000"), "#000000");
        assert_eq!(accent_for_white_text("nonsense"), "nonsense");
    }
}

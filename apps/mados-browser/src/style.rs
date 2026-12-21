//! The browser's look: the shared MadOS app style (ADR-012) plus its own
//! tab strip, address bar, new-tab page and AI panel, all from the product
//! theme in product.toml.

use mados_core::Product;

pub fn css(product: &Product) -> String {
    let base = mados_core::style::base_css(product);
    let t = &product.theme;
    let (accent, accent2) = (&product.branding.accent, &product.branding.accent_secondary);
    let strong = mados_core::style::accent_for_white_text(accent);
    format!(
        r#"{base}
        notebook.browser-tabs > header {{ background: {background}; border: none; box-shadow: none; padding: 4px 6px 0 6px; }}
        notebook.browser-tabs > header > tabs > tab {{ border-radius: 10px 10px 0 0; padding: 4px 6px 4px 10px; margin: 0 2px;
            min-height: 28px; background: transparent; color: {text_dim}; border: none; box-shadow: none; outline: none; }}
        notebook.browser-tabs > header > tabs > tab:hover {{ background: alpha({surface_alt}, 0.7); color: {text}; }}
        notebook.browser-tabs > header > tabs > tab:checked {{ background: {surface}; color: {text};
            box-shadow: inset 0 2px 0 {accent}; }}
        notebook.browser-tabs > stack {{ background: {surface}; }}
        .tab-title {{ min-width: 60px; }}
        .tab-close {{ min-width: 18px; min-height: 18px; padding: 0; border-radius: 999px; }}
        .tab-private {{ color: {accent2}; font-weight: 700; }}
        .toolbar {{ padding: 6px 8px; border-bottom: 1px solid {border}; background: {surface}; }}
        .toolbar button.flat {{ min-width: 30px; min-height: 30px; border-radius: 8px; }}
        entry.address {{ background: {surface_alt}; color: {text}; border-radius: 999px; min-height: 34px;
            border: 1px solid {border}; padding: 0 12px; box-shadow: none; caret-color: {accent2}; }}
        entry.address:focus-within {{ border-color: {accent}; box-shadow: 0 0 0 2px alpha({accent}, 0.35); }}
        entry.address.insecure image.left {{ color: #ffb86b; }}
        entry.address.secure image.left {{ color: {accent2}; }}
        progressbar.page-progress {{ min-height: 2px; }}
        progressbar.page-progress trough, progressbar.page-progress progress {{ min-height: 2px; border: none; }}
        progressbar.page-progress progress {{ background: linear-gradient(to right, {accent}, {glow}); }}
        progressbar.page-progress trough {{ background: transparent; }}
        popover.suggestions > contents {{ padding: 6px; background: {surface_alt}; border: 1px solid {border}; border-radius: 12px; }}
        popover.suggestions list {{ background: transparent; }}
        popover.suggestions row {{ border-radius: 8px; padding: 6px 8px; }}
        popover.suggestions row:selected {{ background: alpha({accent}, 0.30); }}
        .suggest-url {{ color: {text_dim}; font-size: 0.9em; }}
        .startpage {{ background: radial-gradient(circle at 50% 0%, alpha({accent}, 0.18), {surface} 60%); }}
        .start-title {{ font-size: 2.2em; font-weight: 800; color: {text}; }}
        .start-title .bolt {{ color: {glow}; }}
        entry.start-search {{ font-size: 1.2em; min-height: 48px; border-radius: 999px; padding: 0 18px;
            background: {surface_alt}; border: 1px solid alpha({accent}, 0.55); color: {text};
            box-shadow: 0 0 24px alpha({glow}, 0.12); }}
        entry.start-search:focus-within {{ border-color: {accent2}; }}
        button.tile {{ background: alpha({surface_alt}, 0.85); border: 1px solid {border}; border-radius: 14px;
            padding: 10px 12px; min-width: 150px; }}
        button.tile:hover {{ border-color: {accent}; box-shadow: 0 0 14px alpha({accent}, 0.3); }}
        .tile-host {{ font-weight: 700; }}
        .tile-title {{ color: {text_dim}; font-size: 0.9em; }}
        .start-note {{ color: {text_dim}; font-size: 0.9em; }}
        .bar {{ padding: 8px 12px; background: {surface_alt}; border-bottom: 1px solid {border}; }}
        .bar.permission {{ box-shadow: inset 3px 0 0 {accent}; }}
        .bar entry {{ min-height: 30px; }}
        .ai-panel {{ background: {background}; border-left: 1px solid {border}; padding: 12px; }}
        .ai-title {{ font-weight: 800; font-size: 1.1em; }}
        .ai-title .spark {{ color: {accent2}; }}
        .ai-note {{ color: {text_dim}; font-size: 0.85em; }}
        .ai-question {{ font-weight: 700; color: {text}; margin-top: 8px; }}
        .ai-answer {{ background: alpha(white, 0.04); border-radius: 12px; padding: 10px 12px;
            border-left: 3px solid {accent2}; }}
        .ai-answer.problem {{ border-left-color: #ff6b6b; }}
        .ai-answer.note {{ border-left-color: alpha(white, 0.4); }}
        button.chip {{ border-radius: 999px; padding: 2px 10px; background: alpha(white, 0.07); border: none;
            box-shadow: none; color: {text}; }}
        button.chip:hover {{ background: alpha({accent}, 0.35); }}
        button.ai-toggle:checked {{ background: alpha({accent}, 0.35); }}
        button.accent {{ background: {strong}; color: white; border: none; border-radius: 10px; }}
        .download-row {{ padding: 6px 4px; min-width: 300px; }}
        .private-badge {{ background: alpha({accent2}, 0.18); color: {accent2}; border-radius: 999px; padding: 2px 10px;
            font-weight: 700; font-size: 0.85em; }}
        "#,
        background = t.background,
        surface = t.surface,
        surface_alt = t.surface_alt,
        border = t.border,
        text = t.text,
        text_dim = t.text_dim,
        glow = t.glow,
    )
}

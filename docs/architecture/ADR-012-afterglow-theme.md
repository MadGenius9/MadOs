# ADR-012: Afterglow — MadOS's own look, with a lightning wallpaper

- **Status:** Accepted; implemented. Verified locally: product validation,
  config validation of the staged theme (colour contrast, fonts installed,
  every generated file present and consistent), unit tests of the GTK style
  and the session theme check. **Verified in a VM** (CI run #95 on PR 20):
  the full smoke test passed with `theme=ok` (colour scheme applied, Ask
  button and lightning wallpaper in the layout, no QML errors), and the
  screenshots show the top bar, Ask button, dock, glowing window frame and
  storm wallpaper. The lightning animation itself was not recorded.
- **Date:** 2026-12-15

## Context

Until now MadOS looked like stock Plasma with a MadOS wallpaper and accent
colour. The owner asked for a look that is clearly its own and "not an
everyday OS". Three directions were drawn (A *Afterglow*: dark, violet and
cyan glow; B *Paper Punk*: light, ink and paper; C *Mad Lab*: terminal
green). Afterglow was chosen, with four animated lighting variants (laser
grid, light beams, neon glow, lightning); **lightning** was chosen.

## Decision

The look is built entirely from upstream Plasma's supported levers, all
generated from `product/product.toml` (`[branding]` + new `[theme]` table)
by `scripts/theme.py` (called from `scripts/stage-system.py`):

- **Colour scheme** `<Id>Afterglow.colors` (deep violet-black surfaces, light
  text, violet selection, cyan `[WM] frame` so the active window outline
  glows), set as the default by the look-and-feel package
  `org.mados.desktop`, with `AccentColor`, fonts, icons (Breeze Dark) and
  splash screen. Text contrast is checked by validation (≥ 4.5:1); white
  text on the accent uses a slightly darker accent (`#7758f5`, 4.67:1).
- **Window frames**: Breeze decoration settings in `/usr/share/mados/xdg/breezerc`
  (outline, rounded corners, cyan shadow, left-aligned titles).
- **Fonts**: Inter (UI) and JetBrains Mono (terminal), Fedora packages
  `rsms-inter-fonts` and `jetbrains-mono-fonts-all`.
- **Layout** (first desktop start): a thin top bar (app menu, an *Ask*
  button in the middle that opens the Ask bar, tray and clock) and a
  floating, centred dock with Files, Firefox, Konsole, Discover and Settings.
- **Ask button**: a small Plasma applet (`org.mados.askbutton`) that starts
  the Ask bar's desktop entry through Plasma's `apps` data engine (KIO
  launcher, no shell command).
- **Lightning wallpaper**: a Plasma wallpaper plugin (`org.mados.lightning`)
  in QML: a still storm sky with two pre-rendered bolts that strike every
  6–16 s with a short flicker and flash. It stops when a window is
  maximised or full screen, when animations are turned off (Plasma's
  animation speed set to instant) and can be switched off in the wallpaper
  settings ("Animate lightning"). The still image is also the lock screen,
  login and fallback wallpaper. `effect = "none"` in `[theme]` uses
  Plasma's plain image wallpaper instead.
- **Konsole**: a matching colour scheme and default profile.
- **MadOS apps** (Settings, Ask bar, first-run) share GTK CSS from
  `mados_core::style::base_css`, using the same theme values, and prefer
  GTK's dark variant.

`madosctl session-check` reports `theme=ok` when Plasma applied the colour
scheme, the layout has the Ask button and lightning wallpaper, and
plasmashell logged no QML errors for the MadOS plugins.

## Consequences

- Nothing upstream is patched or forked: a later Plasma can still change a
  lever's behaviour, which the smoke test's `theme` check catches.
- These are defaults (`kdedefaults`), so users can change any of them in
  Plasma's System Settings.
- The animated wallpaper costs a little GPU while the desktop is visible; it
  pauses whenever a window covers the screen.
- The artwork (sky, bolts, logo) is original and generated from SVG in
  `product/assets/`.

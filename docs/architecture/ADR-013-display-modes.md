# ADR-013: Screen resolution and scale, with keep-or-undo

- **Status:** Accepted; implemented. Verified with unit tests (planning a
  change, moving neighbouring screens, scale steps, the assistant's keep
  and go-back paths, rules), and against a **real KWin 6.8** (the
  `--virtual` backend in a container of the Fedora 44 base image): reading
  the screen, changing and restoring the scale through the protocol;
  Settings' Display page and the Ask bar changing the scale, keeping it,
  and going back by themselves after 15 seconds. Changing the resolution is
  unit-tested and **verified in a VM** (CI run #99 on PR 21, full smoke
  test passed): through the assistant a scale change reached KWin and went
  back on Cancel, and a resolution change (1280 × 800 to another of the 26
  modes QEMU's screen offers) went back by itself when it was not kept
  (`display=ok`); the screenshot shows the Settings Display page.
- **Date:** 2026-12-15

## Context

MadOS Settings showed the connected outputs but sent people to KDE's
settings to change the resolution or make things bigger. The owner asked for
display resolution and scaling "with undo": a resolution the screen cannot
show can leave it black, and the user must never be stuck there.

## Decision

- **Owner:** the compositor (KWin) owns the screens. A new crate,
  `mados-display`, talks to it through KDE's output protocols
  (`kde_output_device_v2` to read screens and modes, and
  `kde_output_management_v2` to apply a configuration), the interface KDE's
  own display settings (libkscreen, kscreen-doctor) use. KWin does not
  restrict these protocols to privileged clients, applies a configuration
  at once and saves it for the next login. No privileges, no commands, no
  reimplementation: the protocol files are vendored unchanged from
  plasma-wayland-protocols (MIT-CMU) and bindings are generated with
  `wayland-scanner` (pure Rust `wayland-client`).
- **What can change:** per screen, the resolution (from the modes the screen
  reports, keeping the refresh rate when possible), the refresh rate, and the
  scale (50–300%; Settings offers 100–300% in 25% steps). Screens to the
  right of or below a changed screen move with its new size. Arrangement,
  rotation and turning screens off stay in KDE's settings.
- **Keep or undo:** every change returns a snapshot of all screens from
  before it. Settings asks "Keep these display settings?" with a 15-second
  countdown (`mados_display::KEEP_SECONDS`); "Go Back", closing the question
  or the countdown restore the snapshot. The assistant makes the change
  only after the usual confirmation, then answers with a second
  confirmation ("Keep it?"); Confirm keeps it, Cancel goes back at once, and
  a timer in mados-ai goes back by itself after 15 seconds.
- **Assistant:** four new intents with policy rows: `DisplayStatus`
  (read-only), `SetDisplayScale { percent }`, `ChangeDisplayScale { bigger }`
  (one step of the Settings list) and `SetResolution { width, height }`
  (0 × 0 = the screen's recommended resolution). The rules understand "make
  the text bigger", "everything is too big", "scale 150%", "set the
  resolution to 1920x1080", "1080p", "use the recommended resolution" and
  "my screen looks blurry"; the brain's schema has the same four.
- The sysfs output list in `mados_api::display` is removed; brightness stays
  there (logind).

## Consequences

- If Settings or mados-ai stops during the 15 seconds, the change stays
  (KWin has already saved it). KDE's own display settings have the same
  limit.
- The protocol is KDE's; another compositor would need another backend in
  `mados-display`.
- `madosctl session-check` checks the whole path in the VM: a scale change
  through the assistant reaches KWin and goes back on Cancel, and a
  resolution change goes back by itself when it is not kept.

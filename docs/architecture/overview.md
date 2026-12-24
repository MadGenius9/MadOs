# MadOS architecture overview

MadOS is a desktop operating system for x86_64 UEFI laptops. Version 0.1
reuses Linux and proven open-source infrastructure, and builds MadOS-owned
system services and applications on top. Over time the visible experience
(shell, settings, login, assistant) becomes MadOS-owned. Upstream components
are **not** presented as MadOS technology.

## Layers

```
┌────────────────────────────────────────────────────────────────────┐
│ MadOS applications        mados-settings (GTK 4)   madosctl (CLI)  │  MadOS-owned
│                           mados-ask (Ask bar, Meta+Space)          │
│                           mados-ai (assistant service, user)       │
├────────────────────────────────────────────────────────────────────┤
│ MadOS system API (D-Bus)  org.mados.System1   (mados-daemon, root) │  MadOS-owned
│                           org.mados.Assistant1 (mados-ai, user)    │
│ Policy                    polkit actions org.mados.*               │
├────────────────────────────────────────────────────────────────────┤
│ Bootstrap desktop         KDE Plasma 6 (Wayland), KWin, Plasma     │  upstream
│ (temporary, ADR-002)      Login Manager, Konsole, Dolphin, Firefox │  (Fedora Kinoite)
├────────────────────────────────────────────────────────────────────┤
│ Platform services         systemd, logind, D-Bus, polkit,          │  upstream
│                           NetworkManager, BlueZ, PipeWire, Flatpak │
│                           SELinux, Mesa, Wayland                   │
├────────────────────────────────────────────────────────────────────┤
│ Image / update            bootc + OSTree (A/B deployments,         │  upstream
│                           rollback), built by podman+image-builder │
├────────────────────────────────────────────────────────────────────┤
│ Boot / kernel             shim + GRUB (Secure Boot capable),       │  upstream
│                           Linux kernel, linux-firmware             │  (Fedora 44)
└────────────────────────────────────────────────────────────────────┘
```

## Upstream dependencies (honest inventory)

| Function | Component | Source | MadOS role |
|---|---|---|---|
| Kernel, firmware, drivers | Linux, linux-firmware, Mesa | Fedora 44 | none (reused) |
| Boot | shim, GRUB2, bootupd | Fedora | none (reused) |
| Image & updates | bootc, OSTree | Fedora | MadOS image is a bootc container |
| Image building | podman, osbuild image-builder | Fedora/osbuild | driven by `scripts/` |
| Init, sessions | systemd, logind | Fedora | MadOS units and markers |
| IPC, authorization | D-Bus (dbus-broker), polkit | Fedora | MadOS interfaces and actions |
| Networking | NetworkManager | Fedora | used by mados-ai (Wi-Fi radio) |
| Bluetooth | BlueZ | Fedora | used by Settings (power, search, pairing) and mados-ai |
| Power management | UPower, tuned-ppd (power-profiles API), PowerDevil | Fedora / KDE | read and set by MadOS Settings (`mados_api::power`) |
| Audio | PipeWire, WirePlumber | Fedora | volume/mute via `mados-audio` (PulseAudio-compatible API) |
| Desktop session | KDE Plasma 6, KWin, Plasma Login Manager | Fedora Kinoite | temporary bootstrap; MadOS defaults applied |
| Terminal | Konsole | KDE | used as-is in 0.1 |
| File manager | Dolphin | KDE | used as-is in 0.1 |
| Web engine | WebKitGTK 6.0 (with bubblewrap sandbox) | WebKit/Fedora | embedded by MadOS Browser ([ADR-014](ADR-014-browser.md)) |
| Second browser | Firefox | Mozilla/Fedora | kept as-is for DRM video and Chrome-only sites |
| Apps | Flatpak, Flathub, KDE Discover | Flathub/KDE | Flathub on by default; Discover is the app store ([ADR-007](ADR-007-app-store.md)) |
| Security | SELinux (enforcing) | Fedora | kept enabled |
| Notifications, Night Light | Plasma notification server, KWin Night Light | KDE | Do Not Disturb and Night Light settings written in KDE's own config keys, applied live with KConfig's change signal ([ADR-010](ADR-010-quiet-and-night-light.md)) |
| Keyring | KWallet / ksecretd (freedesktop Secret Service) | KDE | stores the assistant's API key (ADR-009) |
| Language model (opt-in) | Claude, Anthropic Messages API | Anthropic (online) | interprets requests when the user turns the AI brain on (ADR-009) |

## MadOS components

| Component | 0.1 status | Implementation |
|---|---|---|
| **mados-core** | implemented | `crates/mados-core`: product metadata, system information, logging, stable names |
| **mados-audio** | implemented | `crates/mados-audio`: output and input devices, default device, volume, mute and a change watcher through the user's sound server; separate crate so root services and tools (madosctl) never link audio libraries |
| **mados-display** | implemented | `crates/mados-display`: screens, modes, resolution, refresh rate and scale through KWin's KDE output protocols (Wayland client, bindings generated from the vendored protocol files), with snapshots to go back (ADR-013); used by Settings, mados-ai and madosctl |
| **mados-api** | implemented | `crates/mados-api`: D-Bus contracts and client proxies; `network` (NetworkManager), `bluetooth` (BlueZ), `display` (backlight via logind) and `accounts` (AccountsService) clients; `mock-system-services` example for UI work |
| **mados-daemon** (system service; part of *mados-permissions*) | implemented | `services/mados-daemon`: `org.mados.System1`; polkit-checked power actions via logind; bootc status; system part of "Free up space" (ADR-011) |
| **mados-permissions** | partial | polkit actions in `system/templates/org.mados.system.policy`, enforced in mados-daemon; assistant policy in `services/mados-ai/src/policy.rs` |
| **mados-ai** | partial (architecture, rule-based provider, opt-in Claude provider) | `services/mados-ai`; see [ADR-003](ADR-003-mados-ai.md) and [ADR-009](ADR-009-ai-brain.md) (AI brain: off by default, user's own Anthropic API key in the keyring, offline rules as fallback) |
| **mados-browser** | implemented | `apps/mados-browser` (GTK 4 + WebKitGTK): the default web browser; tabs, private windows, history and bookmarks, downloads, tracker blocking, and an Ask panel that sends the page to `org.mados.Assistant1.AskAboutPage` only when asked and only with the AI brain on; see [ADR-014](ADR-014-browser.md) |
| **mados-ask** (Ask bar) | implemented | `apps/mados-ask` (GTK 4): Meta+Space anywhere opens a bar that talks to `org.mados.Assistant1` (Ask/Confirm/Cancel only); the shortcut is a kglobalaccel desktop-file default; see [ADR-008](ADR-008-ask-bar.md) |
| **mados-settings** | partial | `apps/mados-settings` (GTK 4); see "Settings" below |
| **mados-about** | implemented | the About page of mados-settings (`mados-settings --page=about`), `madosctl about` |
| **mados-update** | partial | check/install/roll back via mados-daemon + Settings; signed publishing in CI (first publish verified, run #107) and signature policy in the image; automatic rollback of updates that fail the boot health check (greenboot + `madosctl health-check`); see [ADR-004](ADR-004-updates.md) |
| **mados-session** | partial | Plasma session + MadOS defaults from `scripts/stage-system.py`: the Afterglow look (ADR-012: colour scheme, window frames, fonts, top bar with Ask button, floating dock, lightning wallpaper plugin) generated by `scripts/theme.py`; dev autologin |
| **mados-shell** | not started | Plasma is the shell until M9; see [ADR-002](ADR-002-desktop-bootstrap.md) |
| **mados-files** | not started | Dolphin is used |
| **mados-terminal** | not started | Konsole is used |
| **mados-first-run** | implemented (welcome) | `apps/mados-first-run`: shown once per user at first login (XDG autostart + marker in `~/.config/mados/`), also in the app menu; replaces KDE's Welcome Center at first login (its kded autostart is off by default, `/usr/share/mados/xdg/kded5rc`); account setup/onboarding flow is M6 |

There are deliberately no empty directories for components that do not exist yet.

## Repository layout

```
product/            product.toml (single source of truth) + placeholder artwork
crates/             shared Rust libraries (mados-core, mados-api)
services/           long-running services (mados-daemon, mados-ai)
apps/               user-facing programs (mados-settings, madosctl)
system/rootfs/      files copied verbatim into the image (units, D-Bus, polkit…)
system/templates/   files rendered with product values at stage time
system/variants/    per-variant overlays (dev)
image/              Containerfile, config.env, installer/ (ISO)
scripts/            build tooling (stage-system.py, build-*.sh, vm.py, …)
tests/config/       static configuration validation
tests/smoke/        VM smoke test and its self-test
docs/               architecture (ADRs), development, hardware, security
```

## System API

All MadOS GUI applications and the assistant change system state **only**
through D-Bus interfaces of services that own that state. No GUI runs a shell
or a privileged command.

`org.mados.System1` (system bus, `/org/mados/System1`, mados-daemon, root):

| Member | Kind | Authorization |
|---|---|---|
| `GetSystemInfo() → s` (JSON `SystemInfo`) | method | none (read-only, non-sensitive) |
| `GetUpdateStatus() → s` (JSON `UpdateStatus`) | method | none (read-only) |
| `PowerOff()`, `Reboot()` | method | polkit `org.mados.system.power`, subject = calling bus name |
| `CheckForUpdate() → s` (JSON `UpdateStatus` incl. `cached_update`) | method | polkit `org.mados.system.updates.check` |
| `StartUpdate()`, `StartRollback()` | method (background job) | polkit `org.mados.system.updates.apply` (admin) |
| `UpdateJobFinished(s operation, b success, s message)` | signal | — |
| `GetCleanupStatus() → s` (JSON `cleanup::Report`: old system logs, crash reports, unused Flatpak runtimes, what is kept) | method | none (read-only) |
| `FreeUpSpace(as items) → s` (JSON `cleanup::Outcome`) | method | polkit `org.mados.system.cleanup` (admin); only the three system item names |
| `Busy` (b) | property | none |
| `Version` (s), `ApiLevel` (u) | property | none |

Errors: `org.mados.System1.Error.NotAuthorized`, `…Error.Failed`, `…Error.Busy`
(another update/rollback job, or cleanup, is running), `…Error.InvalidArgs`
(an unknown cleanup item). `ApiLevel` is 3.

`org.mados.Assistant1` (session bus, `/org/mados/Assistant1`, mados-ai, user):
`Ask(s) → s`, `Confirm(s) → s`, `Cancel(s)`, properties `Provider` and `Local`
(true when requests are processed on the device). Replies are
JSON `AssistantReply` (`crates/mados-api/src/lib.rs`); an answer may carry
`actions`, follow-ups already held as pending requests of the caller (the
health check's fixes, ADR-003, or files that were found, ADR-015). The opt-in AI brain
(ADR-009): `GetBrainStatus() → s`, `SaveApiKey(s) → s`, `ForgetApiKey() → s`,
`SetBrainEnabled(b) → s` (JSON `BrainStatus`); the key goes to the user's
keyring (Secret Service, KWallet on Plasma).
Clients: Settings → Assistant and the Ask bar (`mados-ask`, Meta+Space,
ADR-008), each on one connection, since confirmations are bound to the caller.

`org.mados.Settings` (session bus, `/org/mados/Settings`, mados-settings):
the GApplication's `org.freedesktop.Application` interface with one action,
`show-page(s)` (page name, e.g. `network`). The assistant opens pages
through it; `--page=NAME` uses it too, so a running window switches page.
D-Bus activation (`mados-settings.service`, user) starts Settings when it
is not running.

Service boundaries for other areas (planned; until then the owning upstream
service's own D-Bus API is used directly, which already enforces polkit):

| Area | Owner today | MadOS API plan |
|---|---|---|
| Wi-Fi, networking | NetworkManager D-Bus | **done for status, radio and joining networks** (scan, list, connect with password; saved profiles reused): `mados_api::network` is the single client used by Settings and mados-ai (NM polkit applies to the user: `wifi.scan`, `network-control`, `settings.modify.*`) |
| Bluetooth | BlueZ D-Bus | **done for status, adapter power, search, pairing, connect and forget**: `mados_api::bluetooth`, shared by Settings and mados-ai. BlueZ needs no polkit for these; its D-Bus policy lets the logged-in user call it. For pairing, Settings serves its own `org.bluez.Agent1` (`mados_api::bluetooth::Agent`) on its connection and registers it as a *non-default* agent: BlueZ sends a pairing to the agent of the connection that called `Pair`, so PIN/passkey prompts for pairings started in Settings appear in Settings, while pairings started by remote devices keep going to the desktop's default agent (KDE bluedevil). The agent answers only for the device the user is pairing |
| Audio | PipeWire (`pipewire-pulse`) | **done for device choice, volume and mute of outputs and inputs**: `mados-audio` uses PipeWire's PulseAudio-compatible client API (libpulse) as the user; WirePlumber stores the chosen defaults and moves streams; profiles and per-app volume stay in KDE |
| Displays, brightness | KWin (KDE output protocols), logind `SetBrightness` | **done for resolution, refresh rate, scale and brightness** ([ADR-013](ADR-013-display-modes.md)): `mados-display` reads screens and applies changes through `kde_output_device_v2`/`kde_output_management_v2` as the user, with keep-or-undo in Settings and mados-ai; backlight through `mados_api::display` (logind). Arrangement and rotation stay in KDE |
| Power, reboot, shutdown | **org.mados.System1** → logind | done |
| Battery, power mode, idle timeouts | UPower, power-profiles API (tuned-ppd), PowerDevil | **done**: `mados_api::power` reads the battery from UPower, switches profiles through the power-profiles API (its polkit action `org.freedesktop.UPower.PowerProfiles.switch-profile`, allowed for the active session), and writes the user's own PowerDevil idle timeouts (`~/.config/powerdevilrc`, the keys KDE's power module writes) before asking PowerDevil to reload over the session bus; no privileges involved |
| Updates | **org.mados.System1** → bootc | **done**: status, check, stage, rollback (progress reporting later) |
| Do Not Disturb, Night Light | Plasma notification server (`plasmanotifyrc`), KWin (`kwinrc` `[NightColor]`, `org.kde.KWin.NightLight`) | **done**: `mados_api::dnd` and `mados_api::night_light`, shared by Settings and mados-ai, write the user's own KDE keys and send KConfig's `ConfigChanged` so Plasma and KWin reload live; live state from `Inhibited` and KWin's Night Light properties; no privileges involved ([ADR-010](ADR-010-quiet-and-night-light.md)) |
| Storage info | mados-core (unprivileged statvfs) | done |
| Free up space | the user's files (trash, previews, caches); journald, systemd-coredump and Flatpak for system files | **done** ([ADR-011](ADR-011-free-up-space.md)): `mados_api::cleanup`, shared by Settings → Storage and mados-ai: a closed list of items, sized first, cleaned after the user agrees. The user's items are deleted as the user; system items through **org.mados.System1** `FreeUpSpace` (polkit `org.mados.system.cleanup`, admin), which runs `journalctl --vacuum-time=14d` and `flatpak uninstall --system --unused`. The rollback deployment is always kept |
| Health check | `mados_api::health`, reading the owners above plus systemd's failed units (system and user managers) | **done**: shared by Settings → Health check and mados-ai; the only change it makes itself is systemd `RestartUnit` of a unit that is failed right now, authorized by systemd (polkit `org.freedesktop.systemd1.manage-units` for system services, none for the user's own) |
| System info | mados-core / org.mados.System1 | done |
| User session | logind | — |
| User accounts | AccountsService D-Bus | **read-only list done**: `mados_api::accounts`; changes later (AccountsService enforces polkit) |

Complex results are JSON strings with a `schema` field so the wire format can
evolve without changing D-Bus signatures.

## Naming

User-visible strings come from `product/product.toml` only (enforced by
`tests/config/validate.py`). Technical identifiers — crate and binary names,
D-Bus names (`org.mados.*`), polkit action ids, paths like `/usr/lib/mados` —
use the codename and are **stable API**; renaming the product does not rename
them. A future rename of technical identifiers would be a deliberate,
versioned API migration.

## Settings

Categories (sidebar order): About, Health check, Network & Wi-Fi, Bluetooth, Display,
Sound, Notifications, Power, Storage, Users, Applications, Updates, Assistant, Privacy.

Implemented with real data/actions in 0.1: **About**, **Health check**
(`mados_api::health`, shared with the assistant: low disk space on writable
filesystems, nearly full memory, a busy processor, low or worn battery,
offline or no internet, an update waiting for a restart or undone, failed
system and user services; each finding in plain English with a fix button
where one is safe, asking first: free up space (low disk), open the right page, Wi-Fi on through
NetworkManager, restart through mados-daemon, start a failed service again
through systemd `RestartUnit`, which authorizes system services with its own
polkit action), **Network & Wi-Fi**
(NetworkManager status, devices, addresses; Wi-Fi radio switch; scanning,
listing and joining open, WPA/WPA2/WPA3 Personal and Enhanced Open networks
with a password prompt, all authorized by NetworkManager's polkit; a profile
created for a failed attempt is deleted so a wrong password is not kept;
hidden and enterprise networks still delegated to KDE),
**Bluetooth** (BlueZ adapter power; paired devices with connect, disconnect
and forget; searching for nearby devices and pairing with PIN code, passkey,
code confirmation and type-on-keyboard prompts; paired devices are trusted so
they reconnect; advanced options still delegated to KDE), **Display** (resolution, refresh rate and scale per screen through KWin, each
change kept only when the user keeps it within 15 seconds, ADR-013; backlight slider through logind `SetBrightness`; Night Light off, sunset to
sunrise or always on, with a warmth slider previewed live by KWin, ADR-010;
arrangement and rotation still delegated to KDE), **Notifications** (Do Not Disturb on or
off, for how long, and turning on automatically for full-screen apps and
screen sharing, ADR-010; per-app rules still delegated to KDE), **Sound** (choose the output and input device, volume and mute
of each device via `mados-audio`, updated live as devices come and go;
profiles and per-app volume still delegated to KDE),
**Users** (read-only list from AccountsService with administrator/standard
roles; account changes still delegated to KDE), **Applications** (installed
apps from desktop entries: system image, system and user Flatpaks;
"Get Apps", "Browse Games" and "Get Steam" open Discover, ADR-007),
**Storage** (disk usage; "Free up space": trash, picture previews, app
cache files unused for 30 days, system logs older than two weeks, crash
reports and unused Flatpak runtimes, each with its size and a tick box,
cleaned after a question with the amounts; system items need an
administrator password; the previous system version is always kept,
ADR-011), **Power** (battery charge, state, time left and health from
UPower; power mode through the power-profiles API; dim, screen-off and sleep
timeouts plugged in and on battery, saved as the user's PowerDevil settings;
restart/shut down through mados-daemon; lid and power-button actions still
delegated to KDE), **Updates**
(status, check, install, roll back, restart — through mados-daemon),
**Assistant**, **Privacy** (assistant provider and where requests are
processed, read from the running assistant). Every category now shows real data. Within each page, what MadOS Settings
cannot do yet is stated explicitly and, where KDE has a module, an "Open in
KDE System Settings" button (a real, working control) is offered. No control
pretends to change state.

## Logging

MadOS services log to stderr; under systemd, journald stores them with the
unit's `SyslogIdentifier` (`mados-daemon`, `mados-ai`, `mados-boot-report`)
and a priority parsed from `sd-daemon` prefixes (`mados_core::log`). Services
log state changes and failures, not routine reads. Use
`journalctl -t mados-daemon` etc. `MADOS_DEBUG=1` enables debug lines.

## Boot markers

`mados-boot-report.service` (after `graphical.target`) writes
`MADOS_BOOT_OK …`, `MADOS_SESSION_OK|NONE …` and, at shutdown,
`MADOS_SHUTDOWN` to the journal and console. Development images mirror the
console to the serial port so tests detect a successful boot from a systemd
target rather than from screenshots. See [testing.md](../development/testing.md).

## Decisions

- [ADR-001](ADR-001-base-system.md) — Base system and image build (Fedora Kinoite + bootc + image-builder)
- [ADR-002](ADR-002-desktop-bootstrap.md) — KDE Plasma as temporary bootstrap desktop
- [ADR-003](ADR-003-mados-ai.md) — Assistant architecture and safety model
- [ADR-004](ADR-004-updates.md) — Transactional updates and rollback
- [ADR-005](ADR-005-ui-toolkit.md) — GTK 4 + Rust for MadOS system applications
- [ADR-006](ADR-006-account-labels.md) — Account database labels on installed systems (restorecon at boot)
- [ADR-007](ADR-007-app-store.md) — App store: KDE Discover with Flathub on by default
- [ADR-008](ADR-008-ask-bar.md) — Ask bar on Meta+Space (KDE global shortcut, assistant over D-Bus)
- [ADR-009](ADR-009-ai-brain.md) — Opt-in AI brain: Claude interprets requests, user's own API key in the keyring, offline fallback
- [ADR-010](ADR-010-quiet-and-night-light.md) — Do Not Disturb and Night Light through KDE's own settings and change signal
- [ADR-011](ADR-011-free-up-space.md) — Free up space: a closed list of safe cleanups, sized first, confirmed with the amounts
- [ADR-012](ADR-012-afterglow-theme.md) — Afterglow: MadOS's own look from upstream Plasma levers, with a lightning wallpaper
- [ADR-013](ADR-013-display-modes.md) — Screen resolution and scale through KWin's output protocols, with keep-or-undo
- [ADR-014](ADR-014-browser.md) — MadOS Browser on WebKitGTK, with tracker blocking and asking the assistant about a page
- [ADR-015](ADR-015-apps-and-files.md) — Open apps, find files and install apps by asking, through the user's service manager

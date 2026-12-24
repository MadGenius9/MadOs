# ADR-003: Assistant (mados-ai) architecture and safety model

- **Status:** Accepted (0.1 architecture; providers pluggable)
- **Date:** 2026-10-06

## Context

MadOS will include an assistant that can answer questions about the system
and perform actions ("Turn Bluetooth on", "How much battery is left?",
"Install Discord"). A language model must never become a path to arbitrary
command execution or root access, and cloud/local model providers must be
swappable.

## Decision

```
request text
   │  provider (rules today; local/cloud model later) — interpretation only
   ▼
Intent  (closed Rust enum, strict JSON; unknown intents/fields rejected)
   │  policy: capability registry with fixed risk level per intent
   ▼
Execute (read-only) │ Confirm (state change) │ Unsupported │ Deny
   │                        │ user confirms in UI (single use, same caller, 2 min TTL)
   ▼                        ▼
system APIs over D-Bus: org.mados.System1 (polkit), NetworkManager, BlueZ, logind
```

- **mados-ai runs as the user**, unprivileged, on the session bus. It has no
  capability the user does not already have; privileged operations are
  authorized again by polkit in the owning service, against the user.
- **No command intent executes.** `Intent::RunCommand` exists only so such
  requests are recognised and refused. There is no shell, `exec` or generic
  D-Bus passthrough in the executor.
- **Providers only interpret.** Output from any provider is parsed with
  `Intent::from_provider_json`, which rejects unknown intents, extra fields
  and invalid values (control characters, out-of-range numbers).
- **Every state change needs explicit confirmation** in 0.1, even when polkit
  would allow it silently. Confirmations are single-use, bound to the D-Bus
  caller that asked, and expire after 2 minutes.
- **Honesty:** unimplemented capabilities answer "not available in this
  development build" rather than pretending.

### Capabilities in 0.1

| Capability | Intent | Risk | Implemented via |
|---|---|---|---|
| system.info | SystemInfo | read-only | mados-core |
| power.battery | BatteryStatus | read-only | `/sys/class/power_supply` |
| system.diagnose | DiagnosePerformance | read-only | `/proc` load, memory, top RSS |
| system.health | HealthCheck | read-only | `mados_api::health` (disk, memory, processor, battery, network, updates, failed services); each finding's fix is offered as a reply action, see below |
| system.service.restart | RestartService { unit, user } | privileged | systemd `RestartUnit` on the system or user manager (systemd's polkit `manage-units` for system services); only a `.service` that is failed when it runs |
| network.status | NetworkStatus | read-only | NetworkManager (radio, connections, connectivity) |
| bluetooth.status | BluetoothStatus | read-only | BlueZ (adapter power, paired and connected devices) |
| settings.open | OpenSettings { page } | read-only (shows a window) | `show-page` action of `org.mados.Settings` via `org.freedesktop.Application.ActivateAction`; page from a closed enum; D-Bus activation starts Settings when needed |
| power.off / power.reboot | PowerOff / Reboot | privileged | org.mados.System1 (polkit) |
| network.wifi.set | SetWifi | settings | NetworkManager `WirelessEnabled` |
| bluetooth.set | SetBluetooth | settings | BlueZ `Adapter1.Powered` |
| bluetooth.connect / bluetooth.disconnect | ConnectDevice / DisconnectDevice | settings | BlueZ `Device1.Connect` / `Disconnect`, paired devices only, matched by name or kind ("headphones") |
| display.brightness.set | SetBrightness | settings | logind `Session.SetBrightness` |
| sound.volume.set / sound.mute.set | SetVolume / SetMuted | settings | `mados-audio` (user's sound server) |
| notifications.dnd.status / display.night_light.status | DoNotDisturbStatus / NightLightStatus | read-only | `mados_api::dnd` / `mados_api::night_light` (ADR-010) |
| notifications.dnd.set | SetDoNotDisturb { enabled, minutes } | settings | Plasma's `plasmanotifyrc` + KConfig change signal; `minutes` 0 = until turned off, at most 7 days (ADR-010) |
| display.night_light.set | SetNightLight { mode } | settings | KWin's `kwinrc` `[NightColor]` + KConfig change signal; mode from a closed enum: off, schedule, always_on (ADR-010) |
| updates.check | CheckUpdates | read-only | org.mados.System1 `CheckForUpdate` (polkit updates.check) |
| storage.cleanup.status | CleanupStatus | read-only | `mados_api::cleanup` scan (the user's trash and caches; `org.mados.System1.GetCleanupStatus` for system items); offers the cleanup as a reply action (ADR-011) |
| storage.cleanup | FreeUpSpace { items } | privileged | items from a closed enum; sized first and narrowed to what holds something, then asked with the amounts; the user's items deleted as the user, system items through `org.mados.System1.FreeUpSpace` (polkit admin) (ADR-011) |
| updates.install | InstallUpdate | privileged | org.mados.System1 `StartUpdate` (confirmation + polkit admin auth); waits for `UpdateJobFinished` |
| files.search | FindFile { query } | read-only | names, folders and dates in the home folder, never contents (ADR-015) |
| files.open, files.show | OpenFile, ShowInFolder { path } (only offered by the assistant) | read-only (shows a window) | `kde-open` in a unit of the user's systemd; `org.freedesktop.FileManager1` |
| apps.open | OpenApp { name } | read-only (shows a window) | installed desktop entries; `kstart` in a unit of the user's systemd |
| apps.install | InstallApp { name }, InstallStoreApp { id } (only offered by the assistant) | privileged, confirmed | `flatpak search`, then `flatpak install` from Flathub in a unit of the user's systemd (ADR-015) |
| system.command | RunCommand | forbidden | always denied |

Opening a Settings page needs no confirmation: it changes nothing, and the
page asks before any change it makes. The assistant starts no program for
it; the session bus activates Settings. "Connect to Wi-Fi" opens the Network
page rather than joining from the assistant, because choosing a network and
typing its password belong there.

Wi-Fi, Bluetooth, brightness and update actions go through the shared
`mados_api` clients and `org.mados.System1`; they are tested against mock
NetworkManager/BlueZ/logind services and a simulated bootc on private buses,
and are **unverified on real hardware**.

### Health check fixes (reply actions)

"What's wrong with my computer?" answers with the findings of
`mados_api::health` in plain English. A finding may carry a `Fix`, a closed
enum in `mados_api::health` (open a Settings page, turn Wi-Fi on, restart to
finish an update, start a failed service again, free up space). The assistant
maps each fix onto an existing intent (`OpenSettings`, `SetWifi`, `Reboot`,
`RestartService`, `FreeUpSpace`; for the last one it sizes the cleanup first
and offers "Free up 1.6 GiB" with the amounts in its question, or nothing
when nothing can be freed), runs it through the normal policy, and holds it as a
pending request of the caller. The reply lists them in `actions` (label,
request id, and the question to ask first, absent only for read-only ones).
A client runs one with `Confirm(request_id)` after asking that question, so
a fix is confirmed exactly like a typed request: bound to the caller, single
use, expiring after 2 minutes. `actions` is omitted when empty, so older
clients see the same replies as before.

## Providers

`~/.config/mados/assistant.toml`: `provider = "rules"` (default) or
`"claude"`, the opt-in AI brain ([ADR-009](ADR-009-ai-brain.md)). Possible
later providers: a local model (e.g. llama.cpp-compatible runtime).
Requirements for adding one:

1. Implement `provider::Provider` returning `Option<Intent>` via
   `Intent::from_provider_json` (structured output / tool schema derived from
   the `Intent` enum).
2. Credentials come from the user's keyring (Secret Service) at runtime —
   never from this repository, the image, or plain-text config.
3. Report `is_local()` truthfully: it is published as the `Local` property of
   `org.mados.Assistant1` and shown in Settings → Privacy ("Where requests
   are processed"). Requests leaving the device require an explicit user
   opt-in setting (M5).

## Consequences

- Natural-language coverage of the offline rules is limited to keyword
  rules; the opt-in Claude provider (ADR-009) understands everyday sentences.
- Adding a capability means: new `Intent` variant → capability row → executor
  arm → tests. The compiler enforces exhaustiveness.

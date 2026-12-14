# ADR-010: Do Not Disturb and Night Light through KDE's own settings

- **Status:** Accepted; implemented. Verified with unit tests, against mock
  KWin Night Light and Plasma notification services on a private session
  bus, headless (GTK Broadway) in Settings and the Ask bar, and **in a VM**
  (CI image job on PR 18, smoke step `quiet`: `dnd=ok night_light=ok`; the
  real Plasma and KWin reloaded on KConfig's change signal, and KWin
  reported Night Light available on the VM's virtio display).
- **Date:** 2026-12-14

## Context

Do Not Disturb (no notification pop-ups or sounds) and Night Light (warmer
screen colours in the evening) are daily-driver basics that users expect to
reach from Settings and by asking ("do not disturb for an hour", "turn on
night light"). Both already exist in the desktop MadOS runs on (ADR-002):

- **Do Not Disturb** belongs to Plasma's notification server
  (libnotificationmanager in plasma-workspace 6.8). Its state is the user's
  `~/.config/plasmanotifyrc`, `[DoNotDisturb] Until=<local date-time>`;
  "until turned off" is stored as one year ahead and the applet treats
  anything more than 100 days ahead as open-ended. The same group holds
  `WhenFullscreen`, `WhenScreenSharing` and `WhenScreensMirrored`.
  `org.freedesktop.Notifications` exposes the resulting state as the
  `Inhibited` property (which also covers apps that asked for quiet).
- **Night Light** belongs to KWin 6.8. Its settings are `[NightColor]` in
  `~/.config/kwinrc` (`Active`, `Mode` = `Constant` or `DarkLight`,
  `NightTemperature` 1000–6500 K, default 4500 K); `DarkLight` follows the
  sunset/sunrise schedule of knighttime. KWin publishes live state and
  `preview(kelvin)`/`stopPreview()` on `org.kde.KWin.NightLight` at
  `/org/kde/KWin/NightLight`.

Both read their files through KConfig with a `KConfigWatcher`: when a
program writes the file and sends KConfig's change signal
(`org.kde.kconfig.notify.ConfigChanged` on the session bus, path
`/<file name>`, argument `a{saay}` group → keys), the running notification
server and compositor reload at once. This is what KDE's own System
Settings modules do.

## Decision

- **MadOS writes KDE's own keys and sends KDE's own change signal.**
  `mados_api::dnd` and `mados_api::night_light` (shared by Settings and
  mados-ai) read and write those keys in the user's files through
  `mados_api::kconfig` (the minimal KConfig reader/writer that PowerDevil's
  idle settings already used, now shared; written atomically) and then
  emit `ConfigChanged`. No private D-Bus API of Plasma or KWin is called to
  change state, and no new service or privilege is involved: these are the
  user's own files, changed as the user.
- **Live state is read, not assumed.** Settings and the assistant read
  `Inhibited` and KWin's Night Light properties to say what is happening
  right now (e.g. "an app asked for quiet", "the display can't change
  colours" when KWin reports Night Light unavailable, as on many VMs).
- **Warmth preview** uses KWin's `preview`/`stopPreview` while the slider
  moves; the chosen value is saved after the slider rests (1.2 s).
- **Assistant:** four new intents (ADR-003 rule): `DoNotDisturbStatus` and
  `NightLightStatus` (read-only), `SetDoNotDisturb { enabled, minutes }`
  (`minutes` 0 = until turned off, at most 7 days; must be 0 when turning
  off) and `SetNightLight { mode }` with `mode` from a closed enum
  (`off`, `schedule`, `always_on`). Both setters are risk **settings** and
  ask first; the question says when quiet ends ("…for 2 hours (until
  11:31)?"). The offline rules and the AI brain's tool schema produce the
  same intents.
- **Settings:** a new **Notifications** page (Do Not Disturb switch, how
  long, turn on automatically for full-screen apps and screen sharing) and a
  **Night Light** section on the Display page (Off / Sunset to sunrise /
  Always on, warmth slider, a link to KDE's sunset/sunrise times). Per-app
  notification rules stay in KDE's module, offered as a button.

## Alternatives considered

- **Calling `org.freedesktop.Notifications` inhibition** (`Inhibit`):
  inhibitions end with the caller's connection, so a quiet hour set by the
  assistant would end when the request finishes, and the applet would show
  it as an app's request, not the user's setting.
- **KWin's scripting or private D-Bus setters:** none exist for Night Light
  settings in 6.8 beyond preview; KDE's own module writes `kwinrc`.
- **Our own colour-temperature or notification daemon:** reimplements mature
  upstream infrastructure (CLAUDE.md).

## Consequences

- If a future Plasma renames these keys, MadOS's pages stop matching KDE's;
  the mock tests pin the format we rely on, and the VM smoke test checks
  that the real session reacts.
- Schedule details (location, custom times, transition length) stay in
  KDE's module; MadOS links to it.
- The `quiet` smoke step accepts `night_light=ok-nocolour` when KWin
  reports Night Light unavailable on the VM's virtual display: the setting
  is then checked as saved, not as applied to the screen.

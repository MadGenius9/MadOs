# MadOS

> **MadOS** is a working codename. Version **0.1.0-dev**: early development.
> Not for daily use. Not for physical hardware yet.

MadOS is a desktop operating system for x86_64 UEFI laptops. It is built on
the Linux kernel and Fedora's proven infrastructure (systemd, Wayland, Mesa,
PipeWire, NetworkManager, BlueZ, SELinux, bootc/OSTree), with MadOS-owned
system services and applications on top. The long-term goal is an OS with its
own shell, settings, assistant and update experience. In 0.1 the desktop is
KDE Plasma (Fedora Kinoite) as a temporary bootstrap, and this README says so.

## Current status

![MadOS 0.1.0-dev desktop at first login, captured by the CI smoke test (run #8)](docs/images/desktop-ci-run8.jpg)

*First login of a development image in QEMU/KVM, captured by CI run #8: MadOS wallpaper, MadOS first-run window, KDE Plasma panel (the temporary bootstrap desktop).*

| Area | Status |
|---|---|
| Bootable container image (bootc, Fedora 44 Kinoite base) | **builds in CI** (GitHub Actions job `image`): components compile against Fedora 44, `bootc container lint` passes. Cannot be built in the bootstrap dev environment (Fedora servers blocked) |
| qcow2 disk image via image-builder | **builds in CI** |
| **Apps, audio, MadOS services in the booted VM** | **verified in CI run #7 in the development user's own session** (run #5 had shown the same inside KDE's first-boot wizard session): Konsole, Dolphin, Firefox and MadOS Settings each started and claimed their D-Bus names; sound card + PipeWire default sink present; `org.mados.System1` (real `bootc status`) and `org.mados.Assistant1` answered on the real buses; SELinux **enforcing**; network, clean reboot and shutdown. Run #5 was marked failed only because `mcelog.service` (Intel-only) failed on an AMD CI host; run #6 verified it is now skipped (no failed units) |
| **MadOS identity at boot** | **verified (runs #4, #5)**: systemd banner "Welcome to MadOS 0.1.0-dev!", KDE's first-boot screen shows "Powered by MadOS" (os-release branding) |
| **Boots in QEMU/KVM (UEFI)** | **verified in CI run #2**: `MADOS_BOOT_OK` 57 s after power-on (version 0.1.0-dev, Fedora kernel 7.2.8-200.fc44), `graphical.target` reached with **no failed units**, an active **Wayland KDE session** (KDE's first-boot wizard, found out in run #6), network up (DHCP 10.0.2.15), clean **reboot** to a second successful boot, clean **shutdown** (QEMU exit 0) |
| **Development user's desktop** | **verified in CI runs #7 and #8**: Plasma Login Manager logs `mados` in (`MADOS_SESSION_OK type=wayland class=user desktop=KDE user=mados`, about 70 s after power-on); the desktop shows the MadOS wallpaper and, at first login, the MadOS first-run window, while KDE's Welcome Center ("Welcome to Fedora!", seen in run #7) stays closed (`first_run=running kde_welcome=absent`, run #8). Fedora 44 KDE uses **Plasma Login Manager**, not SDDM; the sessions in runs #2–#5 belonged to KDE's first-boot wizard (`plasma-setup` user) |
| Installer ISO (`bootc-generic-iso`) | **verified in a VM (CI run #19)**: the ISO builds, an unattended Anaconda install (test kickstart on an `OEMDRV` disk) completes in 393 s, and the installed system passes the full smoke test: no failed units, **SELinux enforcing**, autologin of `mados`, apps, audio, MadOS first-run window, MadOS defaults, services, network, reboot, shutdown. An interactive install through the installer's text UI (default layout: plain XFS `/`) passes the same full smoke test (CI run #45). Real hardware is untested (M8). Fixed on the way: `autovt@.service` (#9), text-login default target (#12), SELinux disabled by the installer's `selinux=0` (#13), `/etc/.pwd.lock` mislabelled by Anaconda (#15). Account-file labels after install fixed (ADR-006, verified runs #31–#36) |
| MadOS components (Rust) | 64 unit/integration tests: D-Bus policy tests on a private bus; mock NetworkManager/BlueZ/AccountsService/logind; fake and simulated bootc; real PulseAudio server |
| MadOS Settings (GTK 4) | every category has a real page (About, Health check, Network & Wi-Fi, Bluetooth, Display with Night Light, Sound, Notifications, Power, Storage with Free up space, Users, Applications, Updates, Assistant, Privacy); verified headless against mocks/real test servers, not yet inside the VM |
| AI brain (opt-in Claude, ADR-009) | implemented: Settings → Assistant turns it on with the user's own Anthropic API key, kept in the keyring; everyday sentences become the same confirm-first actions; offline rules answer when it can't. Verified against a mock keyring and a mock Anthropic API, a real gnome-keyring and KDE's ksecretd; **unverified with a real API key** |
| Ask bar (Meta+Space, ADR-008) | implemented: `mados-ask` opens on Meta+Space (KDE global shortcut) and talks to the assistant, with Confirm/Cancel for changes; verified headless against the real assistant and mock Bluetooth/Wi-Fi; **verified in a VM (CI run #70)**: Meta+Space pressed on the VM's keyboard opened the bar in the real Plasma session 18.8 s into the check (`MADOS_ASK opened=ok`, first press) |
| Health check ("What's wrong with my computer?") | implemented: Settings → Health check, the assistant and the Ask bar report low disk space, nearly full memory, a busy processor, low or worn battery, being offline or without internet, an update waiting for a restart or undone, and failed system or user services, in plain English, with a one-click fix where one is safe (open the right page, turn Wi-Fi on, restart for an update, start a failed service again); fixes always ask first. Verified with unit tests and against mock systemd/UPower/NetworkManager; **verified in a VM (CI image job on PR 17)**: asked "What's wrong with my computer?" in the real session, the assistant answered with the health check (`checkup=ok`, no findings on a healthy VM). The fixes themselves are verified against mocks only |
| Do Not Disturb and Night Light (ADR-010) | implemented: Settings → Notifications (Do Not Disturb, for how long, automatically for full-screen apps and screen sharing) and Settings → Display → Night Light (off, sunset to sunrise, always on, warmth slider with live preview); the assistant and Ask bar understand "Do not disturb for 1 hour", "Turn on Night Light" and questions about both, and ask first. Writes KDE's own settings and tells Plasma and KWin to reload. Verified with unit tests, against mock KWin/Plasma services and headless in Settings and the Ask bar; **verified in a VM (CI image job on PR 18)**: in the real Plasma session the assistant turned Do Not Disturb on and off (Plasma's `Inhibited` followed) and Night Light on and off (KWin's Night Light `enabled` followed): `dnd=ok night_light=ok` |
| Free up space (ADR-011) | implemented: Settings → Storage → Free up space, the assistant, the Ask bar ("Free up space", "Empty the trash") and the Health check's low-disk fix look first and show what can go and how much it frees: trash, picture previews, app cache files unused for 30 days, system logs older than 14 days, crash reports and apps' unused shared runtimes. Nothing is removed until you confirm; system items need an administrator password. Documents, apps and the previous system version (for undoing an update) are never touched. Verified with unit and D-Bus policy tests, real Flatpak 1.18 output in a Fedora 44 container, and headless in Settings and the Ask bar; **verified in a VM (CI image job on PR 19)**: the real daemon scanned the system items and the assistant emptied a test file from the trash after confirming (`cleanup=ok`). Cleaning system items (admin password) is verified with unit and D-Bus tests only |
| Screen resolution and scale (ADR-013) | implemented: Settings → Display → Screens sets the resolution, refresh rate and scale (100–300%) of each screen; the assistant and Ask bar understand "make the text bigger", "scale 150%", "set the resolution to 1920x1080" and "use the recommended resolution". Every change asks "Keep these display settings?" and goes back by itself after 15 seconds, so a resolution the screen can't show never leaves you stuck. Changes go to KWin through KDE's output protocols, as KDE's own settings do. Verified with unit tests and against a real KWin 6.8 (virtual screen): Settings and the Ask bar changed the scale, kept it, and went back by themselves; **verified in a VM (CI run #99, `display=ok`)**: a scale change through the assistant went back on Cancel and a resolution change went back by itself when not kept |
| Web browser (ADR-014) | implemented: MadOS Browser (WebKitGTK) is the default browser: tabs, private windows, history and bookmark suggestions in the address bar, find, zoom, downloads, permission prompts, session restore, tracker and third-party-cookie blocking with a per-site switch, and "✦ Ask": questions about the open page answered by the AI brain (only when asked, only with the brain on, never from private windows). The Ask bar understands "open youtube.com" and "search the web for …". Firefox stays installed for DRM video. Verified with unit tests and headless in the cloud container (start page, browsing, suggestions, a download, the Ask panel against a mock assistant, `--self-test`); **verified in a VM (CI run #113, `browser_engine=ok browser_ask=ok`)**: the engine and tracker blocker work in the real session and "search the web for …" opens the browser through the assistant. Asking about a page is unverified with a real API key |
| Apps and files by asking (ADR-015) | implemented: the assistant and Ask bar open installed apps ("open Steam"), find files by name, type and date ("find the PDF from yesterday") and open them or show their folder, and install apps from Flathub after asking ("install Discord"), with a notification at the end. **Verified in a VM (CI run #134, `app_open=ok file_open=ok store_find=ok store_install=ok`)**: KWrite and a found file opened, and a small app was installed from Flathub, all through the assistant |
| Afterglow look (ADR-012) | **verified in a VM (CI run #95, `theme=ok`)**: MadOS's own dark look with violet and cyan glow: colour scheme, glowing window frames, Inter and JetBrains Mono fonts, a top bar with an Ask button, a floating dock, and an animated lightning wallpaper that pauses behind maximised or full-screen windows and can be turned off. Also checked by config validation (contrast, fonts, generated files) and unit tests; the animation itself is not captured by the smoke test |
| App store (Discover + Flathub, ADR-007) | **verified in a VM (CI run #51)**: `store=ok flathub=ok`, no failed units, no new SELinux denials. Flathub is added as a system remote at first boot (tested in the Fedora 44 Kinoite container: remote added offline, Steam/Heroic/Lutris listed), Fedora's own Flatpak remote is off, `steam-devices` installed; first-run window and Settings → Applications open Discover (start page, Games, Steam). Installing an app through Discover has not been tested automatically |
| VM tooling + smoke test | verified: harness self-test (real kernel, TCG) and the MadOS image (KVM) in CI |
| Physical hardware | **untested — do not install** |

### What works (verified)

- **The installer ISO installs MadOS into a VM** (CI run #19): the ISO
  builds, an unattended Anaconda install completes, and the installed system
  passes the same smoke test as the disk image, with SELinux enforcing
  ([screenshot](docs/images/installed-ci-run19.jpg)).
- **The MadOS image builds and boots** (GitHub Actions runs #2, #5–#8,
  QEMU/KVM, UEFI): graphical target with no failed units, SELinux enforcing,
  autologin of the development user into a Wayland Plasma session with the
  MadOS wallpaper and the MadOS first-run window (runs #7, #8), network, clean reboot and shutdown — detected by
  MadOS's own boot markers, not screenshots. Run #7 also verified, in that
  session, that the terminal, file manager, browser and MadOS Settings
  start, that audio hardware and a PipeWire sink are present, and that
  MadOS's system service and assistant work on the real system.
- **Automatic rollback** (run #54): an update that fails the boot health
  check (greenboot + `madosctl health-check`) is retried and then rolled
  back; `make rollback-test` staged a deliberately broken update in a VM and
  the VM returned to the working version by itself.
- **Updates** (run #127): `make update-test` let a VM find, download and
  install the newest published signed image through MadOS's update service,
  boot it, and go back. An unsigned image was refused.
- `make build`, `make test`: fmt/clippy clean, 57 Rust tests, 174 static
  configuration checks, reproducibility check of generated files, QEMU
  harness self-test.
- `madosctl about` / Settings → About: real version, kernel, CPU, memory,
  GPU, storage, hostname, architecture, session, build ID (gracefully
  "Unavailable" when absent).
- Assistant: "How much battery is left?", "Why is my laptop running
  slowly?", "Check for updates" answered from real data; "Turn Bluetooth on",
  "Set the volume to 30%", "Install updates" ask for confirmation first;
  "Is Wi-Fi on?" and "Is Bluetooth on?" answered from NetworkManager and
  BlueZ; "Connect my mouse" / "Disconnect my headphones" (paired devices,
  found by name or kind) ask first; "Open Wi-Fi settings" shows that page of
  MadOS Settings, starting it if needed (mock NetworkManager/BlueZ and a mock
  Settings app on a private bus; page switching checked in a live GTK
  window); "sudo rm -rf /" is refused. With the opt-in AI brain on (mock
  Anthropic API and mock keyring on a private bus), "it's too loud, make it
  a bit quieter" asks "Set the volume to 30%?" and runs only after Confirm;
  without internet the offline rules answer. Settings → Assistant → mados-ai →
  org.mados.System1 verified end to end with a simulated bootc.
- `org.mados.System1`: power and update actions are polkit-gated against the
  caller; update/rollback jobs run one at a time and report completion
  (private-bus tests, fake `bootc` executable).
- Settings pages driven headless: Network & Wi-Fi and Bluetooth (mock
  NetworkManager/BlueZ; switches always show the service's real state,
  refusals shown as "Not authorized."; Wi-Fi scan, network list, joining
  open, saved and password-protected networks, a wrong password asking
  again and not being kept; Bluetooth search, pairing through each kind of
  prompt (PIN code, passkey, confirm a code, type a code on a keyboard),
  cancel, wrong PIN, connect, disconnect and forget), Sound (real PulseAudio test server
  with simulated outputs and microphones, cross-checked with `pactl`:
  choosing the default device, volume and mute per device, live updates
  when devices appear or change), Display (sysfs; brightness via logind,
  mock-tested), Power (mock UPower, power-profiles service and PowerDevil:
  battery on a laptop and none on a desktop VM, switching the power mode and
  a refusal reverting it, screen and sleep timeouts written to
  `powerdevilrc` and PowerDevil asked to reload), Users (mock AccountsService), Applications (desktop entries),
  Updates (check → install → pending restart, simulated bootc), Privacy
  (read from the running assistant).
- First-run welcome window: shown once per user, then never again.

### Implemented but unverified

On the booted image: the state-changing actions of MadOS services (the smoke
test only exercises read-only calls) against the *real* polkit, logind, NetworkManager, BlueZ,
AccountsService, PipeWire, UPower, tuned-ppd, PowerDevil and bootc.

### Not implemented yet

Account setup during install, `bootc upgrade` from the published images
verified on an installed system, hidden and
enterprise (802.1X) Wi-Fi networks, display
modes and adding users in MadOS Settings (each page says so and opens the
KDE module), a local (on-device) language model, MadOS shell, file manager and
terminal (Dolphin and Konsole are used).

## Build

```sh
make setup     # checks prerequisites; installs nothing
make build     # MadOS components
make test      # lint + tests + config validation + harness self-test
make image     # bootable container image (root podman; needs Fedora network access)
make disk      # out/mados-<version>-<build>.qcow2
make iso       # EXPERIMENTAL installer ISO
```

Details, requirements and what each step does: [docs/development/building.md](docs/development/building.md).

## Boot it in a VM

```sh
make vm        # newest out/*.qcow2 in QEMU with UEFI (KVM if available)
make smoke     # automated boot/session/network/reboot/shutdown test
make vm-iso    # boot the installer ISO against a scratch disk in out/vm/
```

The VM never writes to the built image (copy-on-write overlay in `out/vm/`).
Development images log in automatically as `mados`; the password for
`sudo` is in `out/dev-credentials.txt`.

## Warnings

- **VM only.** Do not install MadOS on a physical machine, and do not point
  any MadOS tool at a real disk. Physical hardware testing is milestone M8.
- Development images have **autologin** and a serial console enabled
  ([docs/security.md](docs/security.md)). Never expose them to untrusted
  networks.
- Signed update images are published to `ghcr.io/madgenius9/mados:dev` by
  every passing `master` CI run. Images built before 2026-12-22 cannot
  update from Settings: run `sudo bootc upgrade` once on them and restart
  ([docs/development/publishing.md](docs/development/publishing.md)).

## Roadmap

M0 repository ✔ · M1 bootable VM image ✔ (qcow2; ISO experimental) ·
M2 branded desktop · M3 system services · M4 Settings · M5 assistant ·
M6 installer · M7 update/rollback · M8 physical hardware · M9 custom shell ·
M10 beta. Details: [docs/roadmap.md](docs/roadmap.md).

## Documentation

- [Architecture overview](docs/architecture/overview.md) and ADRs in `docs/architecture/`
- [Building](docs/development/building.md) · [Testing](docs/development/testing.md)
- [Hardware support](docs/hardware/support.md) · [Security](docs/security.md)
- [CLAUDE.md](CLAUDE.md) — guide for AI-assisted development sessions

## Upstream

MadOS 0.1 is a Fedora derivative. Linux, Fedora, KDE Plasma, Firefox, bootc,
osbuild and the other components listed in the
[architecture overview](docs/architecture/overview.md#upstream-dependencies-honest-inventory)
are developed by their respective projects and are not MadOS technology.

## License

MadOS source code: Apache-2.0 ([LICENSE](LICENSE)). Placeholder artwork in
`product/assets/`: CC0. Upstream components keep their own licenses.

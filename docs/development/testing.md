# Testing MadOS

| Layer | Command | Where it runs | What it proves |
|---|---|---|---|
| Lint | `make test-lint` | anywhere | `cargo fmt`, `clippy -D warnings` |
| Unit + integration | `make test-unit` | anywhere | product metadata, sysinfo (fixture trees), bootc status parsing, intent parsing, policy table, confirmation flow, strict provider JSON; **D-Bus integration** on a private `dbus-daemon`: power actions refused without authorization, polkit subject is the caller |
| Static config | `make test-config` | anywhere | product.toml schema, no hard-coded product name, Containerfile ends with `bootc container lint`, os-release merge keeps Fedora compatibility keys, unit hardening (`NoNewPrivileges`, absolute `ExecStart`, `SyslogIdentifier`), `systemd-analyze verify`, XML well-formedness, polkit `allow_any` never `yes`, D-Bus activation files, desktop files, dev-only autologin, no credentials, shellcheck |
| Reproducibility | `sh scripts/repro-check.sh` | anywhere | the staged tree is byte-identical across two builds from the same inputs (`SOURCE_DATE_EPOCH`) |
| Harness self-test | `make test-harness` | needs QEMU + OVMF (KVM optional), cpio, file, static busybox | boots a real Linux kernel with a busybox initramfs that emits the MadOS markers; proves the QEMU/UEFI invocation, serial capture, QMP screenshots and shutdown detection |
| Image build | `make image disk` | Fedora network access + root podman | the image builds and passes `bootc container lint` |
| VM smoke | `make smoke` | needs a built disk; KVM strongly recommended | see below |
| Rollback | `make rollback-test` | needs a built dev disk; KVM strongly recommended | a deliberately broken update is rolled back automatically (see below) |
| Update | `make update-test` | needs a built dev disk and network access to ghcr.io; KVM strongly recommended | an installed system updates itself from the published signed images and goes back (see below) |

`make test` runs lint, unit, config and harness layers.

## VM smoke test

`tests/smoke/vm_smoke.py` boots the newest `out/*.qcow2` (through a
copy-on-write overlay) and checks:

1. **boot** — `MADOS_BOOT_OK` on the serial console, written by
   `mados-boot-report.service` *after `graphical.target`*.
2. **units** — `systemctl is-system-running --wait` state and the list of
   failed units carried in the marker; any failed unit fails the test.
   - **selinux** — the marker's `selinux=` field must be `enforcing`.
   - **labels** — the marker's `labels=` field must be `ok`: `/etc/passwd`,
     `group`, `shadow`, `gshadow` and `.pwd.lock` carry the SELinux types
     the policy expects (otherwise it lists `file:type` pairs).
   - **health** — `greenboot=green` (this boot passed greenboot's health
     check, including `madosctl health-check`) and `grub=ok`
     (`/boot/grub2/grub.cfg` counts boots, which the automatic rollback
     needs; ADR-004).
3. **session** — `MADOS_SESSION_OK`: logind reports an active Wayland/X11 user
   session owned by the development user `mados` (`--expect-user`; dev images
   autologin through Plasma Login Manager). A session of any other user —
   e.g. KDE's first-boot wizard, which runs as `plasma-setup` — fails.
   `make smoke` requires it.
   - **apps** — `MADOS_APPS`: the dev-only user unit
     `mados-session-check.service` runs `madosctl session-check` in the
     session; it launches Konsole, Dolphin, Firefox and MadOS Settings and
     records `ok` when each claims its D-Bus name (it reached its main loop),
     `running` when it stayed alive without one (reported as weaker),
     `exited`/`missing`/`failed` otherwise. `make smoke` requires the report.
   - **audio** — same marker: `audio=ok` means the kernel found a sound card
     (`/proc/asound/cards`) and WirePlumber has a default sink
     (`wpctl inspect @DEFAULT_AUDIO_SINK@`).
   - **sound** — same marker: `sound=ok` means `mados-settings --check-sound`,
     run as the session's user, made the Settings sound page's calls against
     the real PipeWire: it listed an output and an input, set each as the
     default (the current one, so nothing changes) and changed the input's
     volume and mute, saw the change, then put them back. Otherwise it names
     the step that failed (e.g. `no-input`, `volume-refused`).
   - **services** — same marker: `daemon=ok` (org.mados.System1 answered
     `GetSystemInfo` on the real system bus: D-Bus activation, bus policy,
     SELinux and unit hardening all allowed it), `bootc=ok` (real
     `bootc status` through the daemon), `assistant=ok` (org.mados.Assistant1
     answered a read-only request on the session bus).
   - **welcome** — same marker: `first_run=running` (the MadOS first-run
     window opened from XDG autostart) and `kde_welcome=absent` (KDE's
     Welcome Center, which says "Welcome to Fedora!", is turned off through
     `/usr/share/mados/xdg/kded5rc`). Detected from `/proc/<pid>/comm` of the
     user's processes.
   - **defaults** — same marker: `defaults=ok` when, in the running
     `plasmashell`'s `XDG_CONFIG_DIRS` (from `/proc/<pid>/environ`),
     `/usr/share/mados/xdg` comes before every system directory, so Plasma
     reads the MadOS look-and-feel, accent and kded defaults before Fedora's
     `/etc/xdg`. Only Plasma's own per-user `~/.config/kdedefaults` (which
     startplasma prepends, filled from the active look-and-feel) may come
     first; otherwise the marker says `after-<first entry>`.
   - **checkup** — same marker: `checkup=ok` when the assistant, asked
     "What's wrong with my computer?" over the session bus like the Ask bar
     asks, answered with the health check (`system.health`). `checkup_findings=`
     lists the ids of what the check found on the VM (or `none`) and areas it
     could not check as `skipped-AREA`; they are reported, not judged, since a
     busy VM may legitimately be low on memory.
   - **quiet** — same marker (ADR-010): the session check asks the assistant
     "Turn on do not disturb for 10 minutes", confirms, and waits for
     Plasma's `org.freedesktop.Notifications` `Inhibited` to become true,
     then turns it off and waits for false (`dnd=ok`); then "Turn on night
     light" / "Turn off night light" and waits for KWin's Night Light
     `enabled` to follow (`night_light=ok`, or `ok-nocolour` when KWin says
     the virtual display can't change colours). The user's files are
     restored afterwards.
   - **cleanup** — same marker: "Free up space" on the real system.
     `org.mados.System1.GetCleanupStatus` must size old system logs, crash
     reports and unused Flatpak runtimes inside mados-daemon's sandbox (it asks
     Flatpak what is unused and answers "n" at its question), reported as
     `cleanup_found=system_logs:N,crash_reports:N,unused_runtimes:N` for humans.
     Then, if the user's trash is empty, the session check puts a 64 KiB test
     file in it, asks the assistant "Empty the trash", confirms, and checks the
     file is gone (`cleanup=ok`). A trash holding anything else is never
     touched (`cleanup=ok-trash-skipped`, still a pass). Cleaning the system
     items needs an administrator password (polkit), which an unattended test
     cannot give, so they are covered by unit and D-Bus tests instead.
   - **askbar** — the Ask bar's shortcut, end to end (ADR-008). `MADOS_APPS`
     carries `ask_shortcut=meta+space` when kglobalaccel reports Meta+Space
     for `org.mados.Ask.desktop`. The smoke test then presses Meta+Space on
     the VM's virtual keyboard (QMP `send-key`, again every 12 s until
     answered), the session check waits up to 180 s for the bar to claim
     `org.mados.Ask` on the session bus, and boot-report relays
     `MADOS_ASK opened=ok seconds=…`. A screenshot of the open bar is saved
     as `out/smoke/ask-bar.png`.
4. **network** — via qemu-guest-agent: a non-loopback interface has IPv4.
5. **screenshot** — QMP `screendump` to `out/smoke/screen.png` (for humans).
6. **reboot** — guest-agent `guest-shutdown mode=reboot`; requires
   `MADOS_SHUTDOWN` and a second `MADOS_BOOT_OK`.
7. **shutdown** — guest-agent power-off; requires `MADOS_SHUTDOWN` and QEMU
   exiting with status 0.

Missing prerequisites produce **skip**, never **pass**. The result is in
`out/smoke/report.json`; serial and QEMU logs are next to it.

Marker format (contract between `apps/madosctl/src/boot_report.rs` and the
harness):

```
MADOS_BOOT_OK version=0.1.0-dev build=<id> kernel=<release> selinux=enforcing labels=ok state=running failed=none greenboot=green grub=ok
MADOS_SESSION_OK type=wayland class=user desktop=KDE user=mados
MADOS_SESSION_NONE reason=timeout
MADOS_APPS terminal=ok files=ok browser=ok settings=ok audio=ok daemon=ok bootc=ok assistant=ok first_run=running kde_welcome=absent defaults=ok sound=ok ask_shortcut=meta+space checkup=ok checkup_findings=none dnd=ok night_light=ok cleanup=ok cleanup_found=system_logs:0,crash_reports:0,unused_runtimes:0
MADOS_APPS_NONE reason=timeout
MADOS_ASK opened=ok seconds=0.6
MADOS_ASK_NONE reason=timeout
MADOS_SHUTDOWN
```

## Rollback test (`make rollback-test`)

`tests/smoke/rollback_test.py` boots the newest dev `out/*.qcow2` with the
system credential `mados.rollback-test` (SMBIOS type 11). Only then does the
dev-only `mados-rollback-test.service` run (`/usr/libexec/mados/rollback-test`),
and the guest drives the test, reporting `MADOS_ROLLBACK_TEST` lines on the
serial console:

1. **healthy** — first boot: greenboot's health check passed and
   `/boot/grub2/grub.cfg` counts boots.
2. **staged** — `rpm-ostree kargs --append=mados.test_broken_update=1`
   stages a copy of the running deployment whose health check fails (the
   dev-only greenboot check `90-mados-test-broken-update.sh`), playing a
   broken update, and the VM reboots into it (`phase=staged`).
3. **rollback** — greenboot marks those boots red and reboots
   (`GREENBOOT_MAX_BOOT_ATTEMPTS`, 3), then runs `bootc rollback`; the
   good deployment boots again and the guest prints `result=pass` when the
   booted deployment is the good one, the broken one is the rollback, no
   rollback is queued, and the journal shows red boots and the rollback.
   - **restored** — the restored system finishes booting: `greenboot=green`
     and no failed units.
4. **shutdown** — guest-agent power-off; QEMU exits with status 0.

The result is in `out/rollback/report.json`. It takes several boots (about
6–10 minutes with KVM). CI runs it after the smoke test, before publishing.

## Update test (`make update-test`)

`tests/smoke/update_test.py` boots the newest dev `out/*.qcow2` and lets it
update itself from the published channel (`ghcr.io/…:dev`, `--target` for
another). The guest half, `update_guest.sh`, is not part of any image: the VM
gets it as SMBIOS system credentials, with a unit that systemd generates from
them, so published images can be tested unchanged.

1. **offered** — the system follows the channel as an ISO installation does,
   and `CheckForUpdate` on `org.mados.System1` finds the published image.
   - **unsigned-refused** — `bootc switch` to an unsigned image in the same
     repository (the signature object of the update) is refused.
   - **staged** — `StartUpdate` downloads and stages the update.
2. **updated** — the published image booted, greenboot is green, and the first
   image is the rollback; then `bootc rollback`.
3. **undone** — the first image booted again, healthy, and its `StartRollback`
   queues a rollback.
4. **shutdown** — the guest powers off.

It takes about 3 minutes with KVM and needs the network. CI runs it before
publishing, so an image that cannot update is never published. A manual CI run
with `update_from` set to a published tag runs only this test, starting from
that image. The tag must have the fix of 2026-12-22 (ADR-004). The result is
in `out/update/report.json`.

## Installer ISO test (`make iso-test`)

`tests/smoke/iso_install.py` extracts the installer kernel/initrd from the
newest `out/*.iso` (the ISO is not modified) and boots it with a tiny extra
disk image labelled `OEMDRV` holding an unattended kickstart (Anaconda loads
`ks.cfg` from such a volume automatically). The kickstart installs the
MadOS image embedded in the ISO onto a scratch disk in `out/iso-install/`
and powers off; the installed disk is then booted through the regular smoke
test. Runs in CI on manual runs with `build_iso`. The shipped ISO contains
no unattended path: without an OEMDRV volume, Anaconda is interactive.

`make iso-test-interactive` (`iso_install.py --interactive`) tests that
interactive path: no kickstart, so the ISO's own `interactive-defaults.ks`
applies (bootc payload, boot to the desktop), and
`tests/smoke/anaconda_tui.py` answers Anaconda's text UI over the serial
console (a Unix socket; output is still logged to `serial.log`): whole disk,
user `mados` as administrator with a random per-run password, root locked,
then "begin installation". It refuses screens it does not recognise and
prints the last screen, so a changed installer UI fails clearly instead of
hanging. Its screen logic is checked by `anaconda_tui.py --self-test` (part
of `make test-harness`) against sample screens. Work directory:
`out/iso-install-interactive/`. Also runs in CI with `build_iso`.

## Not yet automated

- Audible playback (the check proves device + sink, not sound output).
- Window mapping on screen (the app check proves D-Bus registration).
- Full image bit-for-bit reproducibility.

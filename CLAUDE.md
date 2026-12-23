# CLAUDE.md — working on MadOS

Read this first. Then read `docs/architecture/overview.md` and the ADRs it
links before changing architecture.

## What MadOS is

A real, bootable x86_64 UEFI desktop operating system (working codename
"MadOS", version in `product/product.toml`). **Not** a web app, Electron
desktop, mockup or simulation. 0.1 = Fedora 44 Kinoite (KDE Plasma, bootc/
OSTree) as base + MadOS-owned services and apps on top:

- `crates/mados-core` — product metadata, real system info, logging, names
- `crates/mados-api` — D-Bus contracts (`org.mados.System1`, `org.mados.Assistant1`)
- `services/mados-daemon` — root system service; polkit-checked actions
- `services/mados-ai` — user assistant; text → `Intent` → policy → APIs
- `apps/mados-settings` — GTK 4 settings app (includes About)
- `apps/madosctl` — CLI; also emits boot markers for smoke tests
- `apps/mados-first-run` — welcome window shown once per user at first login
- `apps/mados-ask` — Ask bar: Meta+Space anywhere opens a bar that talks to the assistant (ADR-008)
- `apps/mados-browser` — web browser on WebKitGTK; Ask panel sends a page to the assistant only on request (ADR-014)
- `crates/mados-audio` — sound devices, volume/mute via the user's sound server (libpulse)
- `crates/mados-display` — screens: resolution, refresh rate, scale via KWin's output protocols (ADR-013)
- `image/` — Containerfile (bootc), `config.env`, `installer/` (ISO)
- `system/` — files installed into the image (`rootfs/`, `templates/`, `variants/dev/`)
- `scripts/` — build tooling; `tests/config`, `tests/smoke` — validation and VM tests

## Current milestone

M1 (bootable VM image) is verified for the qcow2 path and the installer ISO;
M6's VM install is proven. CI run #19 (QEMU/KVM, UEFI) built the image, the
qcow2 and the ISO; both the qcow2 and a system installed unattended from the
ISO (OEMDRV kickstart) pass the full smoke test: no failed units, SELinux
enforcing, autologin of the dev user `mados` into Wayland Plasma, apps,
audio, MadOS first-run window (KDE's Welcome Center is off), MadOS defaults,
services, network, reboot, shutdown. An interactive install through the
text UI passes the same smoke test (run #45). Real hardware (M8) is untested.

Lessons that are easy to break again:
- Fedora 44 KDE uses Plasma Login Manager, not SDDM: configure it in
  `/etc/plasmalogin.conf.d/`. KDE's first-boot wizard runs as user
  `plasma-setup`; the smoke test checks the session belongs to `mados`.
- Anaconda picks multi-user.target for text installs (`xconfig --startxonboot`),
  copies a `selinux=` boot option to the installed system (never boot the
  installer with `selinux=0`; it uses `enforcing=0`), and leaves
  account files (`.pwd.lock`, `shadow`, `gshadow`) mislabelled; systemd-tmpfiles
  may not relabel to `shadow_t`, so `mados-account-labels.service` runs
  restorecon (ADR-006, the one unit without `NoNewPrivileges`).
- The installer defaults to plain XFS with only `/` (`/etc/anaconda/conf.d`):
  Fedora's btrfs default broke systemd-remount-fs and a `/home` partition
  cannot mount on bootc (/home -> var/home). Anaconda's output on serial
  goes through the journal (prompt lines held back; anaconda_tui.py).
- The boot report prints SELinux denials as `MADOS_AVC`; smoke markers are
  matched as complete lines.
- `bootc upgrade`/`rollback` run in transient units (`systemd-run`), never in
  mados-daemon's sandbox, which breaks them (ADR-004); `make update-test`
  updates a VM from the published images.
- Updates: the base image is pinned by digest (`make update-base`); CI
  publishes to ghcr.io only signed (podman sigstore signing, not `cosign
  sign`, whose v3 default bundle format containers/image may not read). Never commit a
  private key; the public key in `image/keys/` turns on signature
  enforcement (ADR-004, docs/development/publishing.md).

The cloud development environment can build the image (through its egress
proxy) but not the disk or ISO (no partition support in its kernel, no KVM),
so the CI `image` job is the reference build; see
`docs/development/building.md`. See `docs/roadmap.md` for status.
image-builder only accepts some blueprint customizations for bootc disks
(see `BOOTC_DISK_CUSTOMIZATIONS` in tests/config/validate.py).

## Commands

```sh
make setup            # prerequisite check (never installs)
make build            # cargo build --workspace --locked
make test             # fmt + clippy -D warnings + cargo test + config validation + VM harness self-test
make test-unit | test-lint | test-config | test-harness
sh scripts/repro-check.sh
make image disk iso   # need root podman + network access to quay.io/Fedora/ghcr.io
make vm | vm-iso | smoke | rollback-test | update-test
python3 scripts/product.py get product.name   # product values for shell code
```

## Rules

### Verify, don't claim
- Never say something works unless you ran it and it passed. Otherwise say
  "implemented, unverified" and why (e.g. no network to Fedora, no KVM).
- Run `make test` before committing. Run `make image disk smoke` when the
  environment allows; report the exact failure point when it doesn't.
- Update `README.md` status tables and `docs/roadmap.md` when status changes.

### Architecture
- Record architectural decisions as ADRs in `docs/architecture/` and update
  `overview.md` when components, interfaces or boundaries change.
- GUIs and the assistant change system state only via D-Bus methods of the
  owning service. **No shell commands from apps.** Services exec only fixed
  absolute paths with fixed arguments.
- Privileged methods authorize the **calling** D-Bus peer with polkit; add a
  polkit action for each new privileged capability.
- The assistant may only produce variants of the closed `Intent` enum. Never
  add an intent that executes arbitrary commands, files or scripts. Every
  state change requires user confirmation. New capability = Intent variant +
  policy row + executor arm + tests.
- Don't reimplement mature upstream infrastructure (kernel, NetworkManager,
  PipeWire, systemd…). Don't describe upstream components as MadOS technology.
- Don't create empty directories for future components.

### Branding and versioning
- Product name, version, vendor, URLs, logo and accent live **only** in
  `product/product.toml` (+ `product/assets/`). Rust reads them through
  `mados_core::Product`; shell through `scripts/product.py`; image files are
  generated by `scripts/stage-system.py`. `tests/config/validate.py` fails on
  hard-coded product names in code strings, `system/` or `image/`.
- Technical identifiers (`org.mados.*`, `/usr/lib/mados`, crate names) are
  stable API; don't rename them casually.
- Crate versions in Cargo.toml are not the product version.

### Code style
- Rust 2021, `cargo fmt` (max width 120), clippy clean with `-D warnings`.
- Services log via `mados_core::log_*` macros (journald priorities); log
  state changes and failures, not routine reads.
- Wire formats: JSON with a `schema` field.
- Blocking work in GTK code goes through `bg::run`.
- Shell: POSIX `sh`, shellcheck clean. Python: stdlib only, ≥ 3.11.
- Match the surrounding code's comment density and idioms.

### Security — never
- Never commit or bake in passwords, API keys, tokens or private keys.
- Never disable SELinux, Secure Boot compatibility or service hardening to
  make something work without an ADR and a prominent note in `docs/security.md`.
- Never give mados-ai root, a shell, or generic D-Bus passthrough.
- Dev-only conveniences (autologin, serial console) must stay in the `dev`
  variant; validation enforces this.

### Host safety — never
- Never modify the developer's host: partitions, EFI system partition,
  bootloader, Secure Boot settings, disk layout.
- Never run `dd`, `wipefs`, `mkfs`, `fdisk`, `parted` (or similar) against
  real block devices. Destructive operations target only image files under
  `out/` or explicitly configured virtual disks.
- Testing is VM-only. Physical installation is milestone M8 and needs its own
  explicit plan and approval.
- Don't silently install host packages; `make setup` reports, the developer
  installs. Image steps announce before using `sudo`.

## Supported platform

x86_64, UEFI, QEMU/KVM (q35 + OVMF) for now. Modern Intel/AMD laptops are the
eventual target (M8). See `docs/hardware/support.md`.

# Building MadOS

## Requirements

Run `make setup` first. It checks everything below and prints the install
command for your distribution. It installs nothing.

| Purpose | Needs |
|---|---|
| Components (`make build`, `make test`) | Rust (stable), GTK 4 and libpulse dev files, Python ≥ 3.11, dbus-daemon, pulseaudio (test server), shellcheck, rsvg-convert, desktop-file-validate; for the harness self-test also cpio, file and a static busybox |
| Image (`make image`, `make disk`, `make iso`) | podman (run as root via sudo), openssl, ~50 GiB free disk, network access to `quay.io`, Fedora mirrors and `ghcr.io` |
| VMs (`make vm`, `make smoke`) | qemu-system-x86_64, qemu-img, OVMF (UEFI firmware), ideally `/dev/kvm` access |

A Fedora workstation or a Fedora VM is the most natural build host; Ubuntu
24.04 works too (it is what CI uses).

## Steps

```sh
make setup        # check prerequisites
make build        # compile MadOS components (debug)
make test         # lint, unit/integration tests, config validation, harness self-test
make image        # podman build -> localhost/mados-dev:<version>     (sudo)
make disk         # image-builder -> out/mados-<version>-<build>.qcow2 (sudo)
make vm           # boot it in QEMU (UEFI); changes go to out/vm/ overlay
make smoke        # automated boot/session/network/reboot/shutdown test
make iso          # EXPERIMENTAL installer ISO -> out/*-installer.iso   (sudo)
make vm-iso       # boot the ISO with a scratch target disk in out/vm/
make clean
```

`MADOS_VARIANT=release make image` builds without development conveniences
(no autologin, no serial console arguments).

### What `make image` does

1. `podman build -f image/Containerfile .` (build args from
   `image/config.env` and `product/product.toml`).
2. Builder stage (`quay.io/fedora/fedora:44`): compiles the Rust workspace
   with `--locked`, then `scripts/stage-system.py` assembles `/staging`: the
   binaries, `system/rootfs`, the variant overlay and all generated branded
   files.
3. Final stage (`FROM quay.io/fedora-ostree-desktops/kinoite` at the digest
   pinned in `BASE_IMAGE_DIGEST`; `make update-base` moves it): installs
   Konsole, Dolphin, Firefox and qemu-guest-agent, copies `/staging`, runs
   `/usr/libexec/mados/image-finalize` (os-release merge, unit presets, the
   update signature policy when `image/keys/update-signing.pub` exists) and
   finally `bootc container lint`.

Publishing signed images (CI only, from `master`): [publishing.md](publishing.md).

### What `make disk` does

Generates `out/build/disk/blueprint.toml` with the development user `mados`
(group `wheel`). The password is `$MADOS_DEV_PASSWORD` or a random one written
to `out/dev-credentials.txt` (mode 0600, git-ignored); `MADOS_DEV_SSH_PUBKEY`
adds an SSH key. It then runs `ghcr.io/osbuild/image-builder-cli` privileged
to produce a qcow2 and writes a `.sha256` next to it.

### Development image conveniences (dev variant only)

- Plasma Login Manager autologin of user `mados` into Plasma (Wayland)
  (`/etc/plasmalogin.conf.d/`; Fedora 44 KDE no longer uses SDDM) — so smoke
  tests can verify the session.
- Kernel arguments `console=tty0 console=ttyS0,115200n8` — boot markers on
  the serial port.

Both are **absent from release builds** and are checked by
`tests/config/validate.py`.

### The installer ISO (experimental)

`make iso` builds an Anaconda installer environment
(`image/installer/Containerfile`, adapted from osbuild's documentation) and
turns it into a `bootc-generic-iso` with the MadOS image embedded as an
offline payload. Known upstream issue: `systemd-remount-fs.service` fails on
Anaconda-installed bootc systems. The qcow2 path is the primary 0.1 artifact.

## Developing the Settings UI without a full system

`mados-api` ships mock NetworkManager, BlueZ, AccountsService, logind,
UPower, power-profiles, systemd and PowerDevil services. On any machine with
`dbus-daemon`:

```sh
addr=$(dbus-daemon --session --print-address=1 --fork)
DBUS_SYSTEM_BUS_ADDRESS=$addr cargo run -p mados-api --example mock-system-services &
DBUS_SYSTEM_BUS_ADDRESS=$addr cargo run -p mados-settings -- --page=network
```

`MOCK_DENY=1` makes the mocks refuse changes, like polkit would.
For `--page=power`, also set `DBUS_SESSION_BUS_ADDRESS=$addr` for Settings
(PowerDevil is on the session bus) and `XDG_CONFIG_HOME` to a scratch folder
(the page writes `powerdevilrc` there); `MOCK_NO_BATTERY=1` serves a desktop
virtual machine instead of a laptop.
`cargo run -p mados-daemon --example dev-system-service` serves the real
`org.mados.System1` implementation with an allow-all authorizer and a
simulated bootc for `--page=updates` and `--page=power` (development only;
examples are never installed in images; run it on its own private bus).
For `--page=sound`, any PulseAudio-compatible server works (set
`PULSE_SERVER`).

## Host safety

- No script writes to a host block device. VMs write only to files in
  `out/vm/` (a copy-on-write overlay over the image, or a scratch target
  disk); `scripts/vm.py` refuses block-device paths.
- `dd`, `wipefs`, `mkfs`, `fdisk` and `parted` are never run against host
  disks. image-builder creates partitions inside its own image files in a
  privileged container.
- Image steps run podman as root (via `sudo`, announced before it happens),
  because image-builder needs a privileged container and root's image store.

## Building in this repository's cloud development environment

The cloud container (Ubuntu 24.04) starts without most prerequisites. Install
them with apt; `make setup` lists them:

```sh
sudo apt-get install libgtk-4-dev libwebkitgtk-6.0-dev libpulse-dev pulseaudio shellcheck \
    librsvg2-bin desktop-file-utils podman qemu-system-x86 qemu-utils ovmf \
    busybox-static cpio file
```

Checked on 2026-12-07:

- `make build` and `make test` pass (the harness self-test runs under TCG;
  there is no `/dev/kvm`).
- The network reaches `quay.io`, `ghcr.io` and the Fedora mirrors, but only
  through an egress proxy on `127.0.0.1` that re-signs TLS. `make image`
  passes when every `podman build` gets `--network=host` and the proxy's CA
  bundle (`/root/.ccr/ca-bundle.crt`) mounted over
  `/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem`, e.g. through a
  `podman` wrapper script placed first on `PATH`. Without that, `dnf` in
  the builder stage cannot connect.
- `make disk` and `make iso` **cannot run there**: the container's kernel
  has no GPT/MBR partition support, so the loop-device partitions
  image-builder creates never appear (`/dev/loop0p4: Can't lookup
  blockdev`). `make smoke` therefore has no disk to boot.

GitHub Actions (`.github/workflows/ci.yml`, job `image`) builds and boots the
image with KVM and is the reference build path.

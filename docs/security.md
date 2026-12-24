# MadOS security model

## Principles

1. **Least privilege.** Only `mados-daemon` runs as root, and only because
   it reads deployment state and calls logind after its own authorization
   check. `mados-ai` and `mados-settings` run as the user.
2. **No shell from the UI or the assistant.** Applications call D-Bus
   methods on the service that owns the state; services run external
   programs only by absolute path with fixed arguments (today: `bootc`,
   `journalctl --vacuum-time=14d` and `flatpak uninstall --system --unused`
   for "Free up space", ADR-011). The assistant opens apps and files and
   installs apps through the user's systemd, with three fixed programs and
   one checked value each ([ADR-015](architecture/ADR-015-apps-and-files.md)).
3. **Authorize the caller, not the service.** `mados-daemon` checks polkit
   with the *calling* D-Bus peer as subject (`system-bus-name`), so polkit
   evaluates the user's identity and session. Tested in
   `services/mados-daemon/tests/dbus_policy.rs`.
4. **The assistant has no privileges of its own.** See
   [ADR-003](architecture/ADR-003-mados-ai.md): closed intent set, explicit
   confirmation for every change, no command execution path.
5. **Keep platform security on.** SELinux stays enforcing; nothing in the
   image build disables it. Secure Boot compatibility is preserved by using
   Fedora's signed shim/GRUB/kernel unchanged.
6. **No secrets in the repository or image.** No passwords, API keys, tokens
   or private keys are committed or baked in. `tests/config/validate.py`
   scans the staged image tree for credential-looking assignments.

7. **Updates must be signed.** CI signs every published image; images
   built with the project public key (`image/keys/update-signing.pub`)
   reject unsigned or wrongly signed updates from `UPDATE_IMAGE_REF`
   ([ADR-004](architecture/ADR-004-updates.md)). The private key exists only
   as the GitHub Actions secrets `MADOS_SIGNING_KEY` and
   `MADOS_SIGNING_PASSPHRASE`; `tests/config/validate.py` fails on any
   private key in the tree. The public key was committed on 2026-12-20;
   images built before that accept unsigned updates (Fedora's default
   policy) until they update to a signed image.

## polkit actions

| Action | Default (any / inactive / active) | Used by |
|---|---|---|
| `org.mados.system.power` | auth_admin_keep / auth_admin_keep / yes | `PowerOff`, `Reboot` (mirrors logind's own defaults) |

| `org.mados.system.updates.check` | auth_admin_keep / auth_admin_keep / yes | `CheckForUpdate` (fetches metadata only) |
| `org.mados.system.updates.apply` | auth_admin / auth_admin / auth_admin_keep | `StartUpdate`, `StartRollback` — validation enforces admin authentication for every case |
| `org.mados.system.cleanup` | auth_admin / auth_admin / auth_admin_keep | `FreeUpSpace` (delete archived system logs older than two weeks and crash dumps, remove unused Flatpak runtimes; ADR-011) — validation enforces admin authentication for every case. Item names outside the closed list are refused before polkit; the rollback deployment is never touched |

## Service hardening

`mados-daemon.service`: `NoNewPrivileges`, `ProtectHome`, `PrivateTmp`,
kernel tunables/modules/logs protection, clock/hostname/control-group
protection, `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK`,
`MemoryDenyWriteExecute`, `SystemCallArchitectures=native`. Its D-Bus policy
lets only root own `org.mados.System1`.

`bootc upgrade` and `bootc rollback` do **not** run in this sandbox. After
polkit admin authorization (`upgrade --check`: the check action) the daemon
starts them with `systemd-run --wait`, with fixed arguments, in a transient
unit without hardening, where SELinux gives bootc its own domain
(`install_t`). bootc has to write set-uid files, SELinux labels, `/sysroot`
and `/boot`; the daemon's sandbox refuses that, and until 2026-12-22 it broke
every update from Settings (ADR-004). The unit ends with the command.

**Still not set** on the daemon: `PrivateNetwork=` and `ProtectSystem=`. They
were left out for bootc and may be possible now; not tried yet.

"Free up space" (ADR-011) adds deletions by the daemon, after polkit
`org.mados.system.cleanup` (administrator): archived journal files through
`journalctl --vacuum-time=14d`, regular files directly in
`/var/lib/systemd/coredump`, and Flatpak runtimes through
`flatpak uninstall --system --unused`. The daemon never deletes anything in
home folders (`ProtectHome=yes` stays): the user's trash and caches are
cleaned by the user's own Settings or assistant process, which never follows
symbolic links while deleting.

`mados-flathub.service` (adds the Flathub remote once, ADR-007):
`NoNewPrivileges`, `ProtectSystem=full` (only `/var` stays writable, for
`/var/lib/flatpak`), `ProtectHome`, `PrivateTmp`, kernel and control-group
protection, `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6`. It runs a
fixed `flatpak remote-add` with a file from the image.

## Web browser (ADR-014)

MadOS Browser renders pages with WebKitGTK, whose web processes run in
WebKit's bubblewrap sandbox; `mados-browser.service` (D-Bus activated, user)
sets `NoNewPrivileges`. Defaults: third-party cookies blocked, intelligent
tracking prevention on, a tracker block list, no automatic pop-ups;
camera, microphone, location, notifications and clipboard reading are asked
per site, other permission requests are denied. Private windows write
nothing to disk. The browser's D-Bus actions `open-url` and `search` (used
by the assistant) open only http/https URLs; `file:`, `javascript:` and
`data:` addresses from other programs are refused or searched as text.

Page text leaves the computer only when the user presses "Ask" in a normal
window with the AI brain on (ADR-009). mados-ai sends it to Claude as
untrusted data (markup escaped, inside `<page>` tags, with a system prompt
that forbids following instructions in it) and returns plain text; a page
cannot make the assistant change anything, because answers about pages
are not intents.

## Apps and files by asking (ADR-015)

The assistant searches file names, folders and dates in the home folder. It
never reads contents, and results are never sent to the AI brain. It opens
documents in their default app but never programs or scripts, which it only
shows in their folder. A path is resolved again just before it is opened and
must still be inside the home folder. The AI brain can name an app or a file
to look for, but it cannot choose a path or an app id. Installs always ask
first, and Flatpak's polkit rules still apply.

## Third-party apps (Flathub)

Flathub is enabled by default as the source of user apps (ADR-007). Its
signing key ships in `/usr/share/mados/flathub.flatpakrepo`, so every
download is verified. Flathub apps are not reviewed by MadOS: they run in
Flatpak's sandbox with the permissions their manifest requests, which
Discover shows before install, along with Flathub's "verified" publisher
mark. Permissions can be tightened per app in KDE System Settings →
Flatpak Permissions. Users can remove the Flathub remote; MadOS does not add
it back.

## Development-only weakenings (prominently documented)

These exist **only in `dev` variant images** (the default for `make image`)
and are verified absent from `release` builds by `tests/config/validate.py`:

| What | Why | Where |
|---|---|---|
| Plasma Login Manager **autologin** of user `mados` | VM smoke test must reach a graphical session without typing a password | `system/templates/plasmalogin-dev-autologin.conf` → `/etc/plasmalogin.conf.d/` |
| Serial console kernel arguments | boot markers for automated tests | `system/variants/dev/usr/lib/bootc/kargs.d/` |
| `/etc/plasma-setup-done` | dev disks get their user at build time, so KDE's first-boot wizard (which creates the first account on release images) is marked done | `system/variants/dev/etc/` |
| `mados-session-check` user unit | launches the default apps once per login and checks audio for the smoke test; runs as the user, starts only fixed program paths | `system/variants/dev/usr/lib/systemd/user/` |
| Development user `mados` in `wheel` with a per-build password | log in to VMs | created by `scripts/build-disk.sh` at disk-build time; password is random unless `MADOS_DEV_PASSWORD` is set, stored only in git-ignored `out/dev-credentials.txt` |
| `qemu-guest-agent` installed | clean reboot/shutdown and network checks from tests | installed in all images; activates only when a virtio guest-agent port exists; Fedora's default config blocks `guest-exec` and file RPCs |

**Installer ISO (experimental):** the installer's *live environment* boots
with SELinux **permissive** (`enforcing=0`). It affects only the installer
environment; the installed system boots with SELinux enforcing, which the
ISO install test checks. Upstream image-builder's recipe uses `selinux=0`
instead, but Anaconda carries a `selinux=` boot option over to the installed
system: CI run #13 installed a system with SELinux **disabled**, which the
smoke test caught. Never use `selinux=0` on the installer command line
(`tests/config/validate.py` enforces this). Anaconda leaves `/etc/.pwd.lock` labelled
`etc_t` instead of `passwd_file_t` when it creates the first user; with SELinux
enforcing that made `rpm-ostreed.service` fail (CI run #15 AVC: `denied {
write } name=".pwd.lock" scontext=init_t tcontext=etc_t`). A
`systemd-tmpfiles` rule fixed that (run #19), but tmpfiles is denied
relabelling `shadow` and `gshadow` to `shadow_t`. Instead of weakening the
policy, `mados-account-labels.service` now runs `restorecon` on the account
database at every boot ([ADR-006](architecture/ADR-006-account-labels.md)).

> **Hardening exception:** `mados-account-labels.service` runs **without
> `NoNewPrivileges=yes`**, because that would block restorecon's transition
> into `setfiles_t` (Fedora's policy has no `nnp_transition` for it). It runs
> one fixed program (`/usr/bin/restorecon`) with fixed arguments, has no
> network (`PrivateNetwork=yes`), and only restores labels the installed
> policy defines. Validation allows this for that unit only.

The boot report includes the account files' SELinux types (`labels=`) and
the smoke test fails on a wrong one. The boot report also prints this boot's SELinux denials
(`MADOS_AVC`); denials seen on unmodified Fedora components (e.g. `tuned`
calling `chcon`, `toolbox` `nnp_transition`) are left to upstream. Revisit (enforcing installer
environment) when the ISO path matures.

**Never use dev images on real hardware or untrusted networks.**

## Long-term requirements

- Signed update images and a signature-enforcing container policy (ADR-004).
- Secure Boot verified on physical hardware (M8).
- Measured boot / TPM-bound disk encryption (post-M8).
- Assistant cloud providers only with explicit opt-in; credentials from the
  user's keyring. Done for the Claude provider
  ([ADR-009](architecture/ADR-009-ai-brain.md)): off by default, the user's
  own API key is stored through the Secret Service (KWallet), never in a
  file or log; only the typed text is sent; the model's answer passes the
  same intent parser, policy and confirmation as the offline rules.

## Reporting

Report security issues privately to the maintainers (see
`product/product.toml` → `urls.bugs` for the project location) rather than in
public issues.

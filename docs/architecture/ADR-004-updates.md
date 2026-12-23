# ADR-004: Transactional updates and rollback

- **Status:** Accepted (strategy); partially implemented in 0.1
- **Date:** 2026-10-06

## Goal

A broken update must never permanently break an installation.

```
running deployment (A) ──bootc upgrade──► new deployment (B) staged
                                            │ reboot
                                            ▼
                          B boots ──fails?──► bootc rollback / pick A in GRUB
                          A is kept as the rollback deployment
```

## Decision

MadOS uses **bootc (OSTree)** deployments (ADR-001):

- The OS (`/usr`) is an immutable image; an update downloads a new container
  image and writes a **new deployment** next to the running one. Nothing in
  the running deployment changes.
- The new deployment becomes the default on the **next boot**; the previous
  one stays installed as the **rollback** deployment and remains selectable
  in the boot menu.
- `/etc` is merged three-way; `/var` (including `/var/home`) is shared and
  not versioned.
- Installed systems follow `UPDATE_IMAGE_REF` (`image/config.env`,
  `ghcr.io/madgenius9/mados`) at their variant's channel tag. CI publishes
  there, signed, once the signing key is set up (see *Signed images* below
  and [publishing.md](../development/publishing.md)).

### In 0.1

| Capability | Status |
|---|---|
| A/B deployments, manual rollback (`sudo bootc rollback`, boot menu) | provided by bootc (upstream) |
| Deployment status in Settings → Updates and `madosctl update-status` | implemented (via mados-daemon) |
| Check for updates from Settings (`CheckForUpdate`, bootc `cachedUpdate`) | **verified in a VM** (`make update-test`); polkit `org.mados.system.updates.check` (active user) |
| Install update from Settings (`StartUpdate` → `bootc upgrade`, staged for next boot, never auto-reboots) | implemented; polkit `org.mados.system.updates.apply` (admin auth); **verified in a VM** against the published images (`make update-test`) |
| Roll back from Settings (`StartRollback` → `bootc rollback`) | same polkit action; **verified in a VM** (`make update-test`) |
| Automatic rollback when a new deployment fails its health check | implemented with greenboot (see *Automatic rollback* below); **verified in a VM, CI run #54** (`make rollback-test`) |
| Published images (CI, `master`, after the smoke test) | verified: CI run #107 pushed `:dev` and `:dev-<build>` signed and verified both through a reject-by-default policy; package is public |
| Signed images / signature policy | implemented: CI signs every push; images built with the public key require signatures for `UPDATE_IMAGE_REF`. Verified against a local registry with Fedora 44's containers/image (skopeo 1.22): signed accepted, unsigned and wrong-key rejected. In a VM, bootc installs the signed image and refuses an unsigned one from the same repository (`make update-test`) |

## Plan

- **M7 (update/rollback):** done in API level 2 — `CheckForUpdate`,
  `StartUpdate`, `StartRollback`, `UpdateJobFinished` signal and `Busy`
  property on `org.mados.System1`; one job at a time; Settings UI. Still
  missing: download progress reporting.
- **Automatic rollback:** done with greenboot (2026-12-11, below). Next: a
  deployment that hangs before the health check runs (see *Limits*).
- **Release channels:** `:dev` (dev variant, every good `master` build)
  exists; release images are tagged with the product version; `:beta` and
  `:stable` come with the release process (M10).

## Signed images (2026-12-08)

**Decision.** CI signs with a project key pair: podman pushes with
`--sign-by-sigstore-private-key` (sigstore signature stored next to the
image, cosign's tag layout). Images built while
`image/keys/update-signing.pub` exists install it as
`/etc/pki/containers/mados-update.pub`, a `registries.d` entry that reads
sigstore attachments for `UPDATE_IMAGE_REF`, and a `sigstoreSigned` /
`matchRepository` rule for that repository merged into Fedora's
`/etc/containers/policy.json` (`merge-containers-policy`, run by
`image-finalize`). bootc pulls through containers/image, which enforces the
policy. Other repositories keep Fedora's default.

**Tags.** `<channel>` moves with every publish and is what installed
systems follow (`dev` for dev images, the product version for release
images; `update_tag` in `scripts/lib.sh`); `<channel>-<build id>` never
moves. The installer ISO points installed systems at `<channel>`.

**Why a key and not keyless (Fulcio/OIDC).** Keyless signing needs no
secret, but a GitHub workflow's certificate identity is a URI, while the
`containers-policy.json` Fulcio rule is documented to match `subjectEmail`;
reports conflict on whether workflow identities verify, and it needs the
Fulcio root shipped and rotated in the image. A key pair works with every
Fedora 44 tool today. Revisit when containers/image documents matching
workflow identities.

**Why podman signing and not `cosign sign`.** cosign 3 writes a new
bundle format by default, and we found no evidence that containers/image
reads it; podman writes the format containers/image verifies (tested), with
one tool fewer in CI.

**Consequences.** The private key is a CI secret only; `make test` fails
on any committed private key. Publishing refuses to push without signing
and verifies each pushed tag with a reject-by-default policy. Key rotation
needs a transition image (publishing.md). The base image is pinned by
digest (`BASE_IMAGE_DIGEST`, `make update-base`) so a base change is a
reviewed, smoke-tested commit; the cost is that base fixes arrive only when
the pin moves.

## Updates from Settings (2026-12-22)

**Problem.** The first test of a real update (`make update-test`, CI run
#117) failed at once: `bootc upgrade --check`, started by `mados-daemon`,
stopped with "Function not implemented". The daemon's
`RestrictSUIDSGID=yes` makes systemd answer `openat2` with ENOSYS, which
bootc needs, and refuses set-uid files, which a system image contains. Its
`NoNewPrivileges=yes` also keeps SELinux from moving bootc into its own
domain (`install_t`), the one allowed to write labels the running policy
does not know yet.

**Decision.** The daemon keeps its sandbox and runs `bootc upgrade
[--check]` and `bootc rollback` in transient units: `systemd-run --quiet
--collect --wait --unit=mados-bootc-… --property=RuntimeMaxSec=… --
/usr/bin/bootc …`. systemd starts bootc as it does in bootc's own update
service. bootc writes to the journal, and the daemon reads its error there.
`systemd-run --pipe` would be simpler, but it hands the caller's pipes to
systemd, which dropped the connection in the VM (CI runs #119 and #125; in
#119 the log shows the SELinux denial).

**Alternatives.** Removing `RestrictSUIDSGID=` and `NoNewPrivileges=` from
the daemon weakens a long-running root service for a command that runs
rarely. Static helper units need three unit files and another way to return
errors.

**Consequence.** Images built before this fix cannot update from Settings
or the assistant. On such a system run `sudo bootc upgrade` once and
restart. CI run #124 did this in a VM from the image of 2026-12-21, with
`bootc upgrade` started by systemd as root and not through `sudo`.

## Automatic rollback (2026-12-11)

**Decision.** Use **greenboot** (Fedora's `greenboot` package, the Rust
rewrite greenboot-rs, upstream), not a MadOS mechanism. Its default checks
(`greenboot-default-health-checks`) are not installed: one requires DNS for
the update repository and would fail every offline boot.

```
update staged ──greenboot-set-rollback-trigger (at shutdown)──► next boot
health check (greenboot-healthcheck.service, before boot-complete.target)
  green ─► boot_success=1, done
  red   ─► boot_counter=3, reboot ─► … ─► counter 0 ─► bootc rollback, reboot
```

- **What is checked.** `/usr/lib/greenboot/check/required.d/50-mados-health.sh`
  runs `madosctl health-check`: mados-daemon starts and answers on the
  system bus (without it Settings cannot install or roll back updates),
  and, when the system boots to the desktop, the login manager
  (`display-manager.service`) becomes active within 120 s.
- **No pointless reboots.** A failed check fails the boot only when `bootc
  status` has a rollback deployment. With nothing to return to (a fresh
  install), rebooting would only repeat the failure, so it is logged and
  the boot is left alone.
- **Attempts.** greenboot's default, `GREENBOOT_MAX_BOOT_ATTEMPTS=3` in
  `/etc/greenboot/greenboot.conf`.
- **GRUB.** greenboot's boot-counting snippet comes in through bootupd's
  static GRUB configuration (`/usr/lib/bootupd/grub2-static/configs.d/
  08_greenboot.cfg`), which only new installs receive. The boot report's
  `grub=` field says whether a system has it; the smoke test requires it.
- **Upstream bug worked around.** greenboot 0.16.6 (Fedora 44) never
  stops `greenboot-set-rollback-trigger.service` at shutdown, so a staged
  update is never recorded and an unhealthy one is not rolled back
  ([greenboot-rs#218](https://github.com/fedora-iot/greenboot-rs/issues/218)).
  The drop-in `greenboot-set-rollback-trigger.service.d/50-mados-stop-at-shutdown.conf`
  adds the two lines of the upstream fix (0.16.7); remove it once Fedora 44
  ships that version.

**Verification.** `make rollback-test` (docs/development/testing.md) stages
a copy of the running deployment whose health check fails, and checks that
the VM returns to the good deployment by itself. CI run #54 (KVM, UEFI): the
broken deployment was marked red on 4 boots, greenboot ran `bootc rollback`,
and the good deployment booted green with no failed units, 272 s after
staging. The smoke test of the same build reported `greenboot=green grub=ok`.

**Limits.**
- A deployment that never reaches the health check (kernel panic, hang in
  early boot) is not counted: greenboot sets the boot counter only after a
  failed check. GRUB's own fallback covers a kernel that does not load;
  otherwise pick the previous entry in the boot menu.
- Systems installed before this change lack the GRUB snippet until bootupd
  updates their static configuration.

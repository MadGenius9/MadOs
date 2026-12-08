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
| Check for updates from Settings (`CheckForUpdate`, bootc `cachedUpdate`) | implemented; polkit `org.mados.system.updates.check` (active user) |
| Install update from Settings (`StartUpdate` → `bootc upgrade`, staged for next boot, never auto-reboots) | implemented; polkit `org.mados.system.updates.apply` (admin auth); verified against a simulated bootc, unverified on a real bootc system |
| Roll back from Settings (`StartRollback` → `bootc rollback`) | implemented; same polkit action; same verification status |
| Automatic rollback when a new deployment fails to boot | not implemented |
| Published images (CI, `master`, after the smoke test) | implemented; waits for the signing key and secrets, unverified on ghcr.io |
| Signed images / signature policy | implemented: CI signs every push; images built with the public key require signatures for `UPDATE_IMAGE_REF`. Verified against a local registry with Fedora 44's containers/image (skopeo 1.22): signed accepted, unsigned and wrong-key rejected. `bootc upgrade` itself is unverified |

## Plan

- **M7 (update/rollback):** done in API level 2 — `CheckForUpdate`,
  `StartUpdate`, `StartRollback`, `UpdateJobFinished` signal and `Busy`
  property on `org.mados.System1`; one job at a time; Settings UI. Still
  missing: download progress reporting and published images to update from.
- **Automatic rollback:** boot-counting with `greenboot`-style health checks
  — the `mados-boot-report` marker (graphical target reached, no failed
  critical units) is the natural health signal; after N failed boots the
  previous deployment is selected.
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

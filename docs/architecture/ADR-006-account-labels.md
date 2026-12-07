# ADR-006: Account database labels on installed systems

- **Status:** Accepted; implemented, unverified on an installed system until the next CI ISO run
- **Date:** 2026-12-07

## Context

An install from the ISO leaves files of the account database with the wrong
SELinux type: Anaconda creates the first user and the written files end up
labelled `etc_t` instead of `passwd_file_t` / `shadow_t`.

- CI run #15: `/etc/.pwd.lock` as `etc_t` made `rpm-ostreed.service` fail
  under enforcing SELinux (`avc: denied { write } … scontext=init_t
  tcontext=etc_t`).
- Run #15's fix was a `systemd-tmpfiles` `z` rule for the account files. It
  fixed `.pwd.lock`, but CI run #19 showed `avc: denied { relabelto }` for
  `shadow` and `gshadow` from `systemd_tmpfiles_t`, so those two kept the
  wrong type. Programs that read or write the shadow files under their own
  confined domains (password changes, for example) expect `shadow_t`.
- A kickstart `%post` relabel (run #14) left no output and did not fix the
  labels, and it would not cover installs made without the MadOS kickstart.

Fedora 44's policy (`selinux-policy-targeted` 44.12, checked with
`sesearch`):

| Rule | Present |
|---|---|
| `systemd_tmpfiles_t` → `shadow_t:file relabelto` | no |
| `type_transition init_t setfiles_exec_t:process setfiles_t` | yes |
| `setfiles_t` → `file_type:file { relabelfrom relabelto }` | yes |
| `init_t` → `setfiles_t:process2 nnp_transition` | **no** |

## Decision

A oneshot system unit, `mados-account-labels.service`, runs
`/usr/bin/restorecon -i -v` on the account database files early at every
boot (before `systemd-tmpfiles-setup.service` and `sysinit.target`). Started
by systemd, restorecon runs as `setfiles_t`, which may set any label the
policy defines. It only restores the labels the installed policy itself
assigns; it is a no-op when they are already right (disk images built with
image-builder) and logs each file it changes. It replaces the tmpfiles rule.

The unit runs **without `NoNewPrivileges=yes`**: with it, the transition
into `setfiles_t` is refused, because the policy has no `nnp_transition` for
it. It also avoids the settings that imply `NoNewPrivileges`. It keeps
`PrivateNetwork=yes`. Config validation allows this exception for this unit
only and requires it to say `NoNewPrivileges=no` explicitly.

`madosctl boot-report` reports the account files' types (`labels=` in
`MADOS_BOOT_OK`), and the smoke test fails when any is wrong, on the qcow2
and on both ISO install paths.

## Alternatives

- **Local SELinux policy module** allowing `systemd_tmpfiles_t` to relabel
  to `shadow_t`: widens a policy-wide domain for one install-time problem.
- **Relabel at install time** (`%post`): did not work (run #14), and misses
  installs that do not use the MadOS kickstart.
- **`/.autorelabel`**: relabels the whole file system and reboots; far more
  than needed.

## Consequences

- One small privileged process at every boot, running a fixed Fedora program
  with fixed arguments (`docs/security.md`).
- Revisit when Anaconda writes correct labels for bootc installs; the unit
  can then be removed.

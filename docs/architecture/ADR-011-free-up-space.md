# ADR-011: Free up space — a closed list of safe cleanups, sized first

- **Status:** Accepted; implemented. Verified with unit tests (user and
  system items on temporary directories, fake `journalctl` and `flatpak`),
  D-Bus tests of `GetCleanupStatus`/`FreeUpSpace` authorization on a
  private bus, Flatpak's real behaviour in a Fedora 44 container (its
  "unused" list and answering "n"), and headless (GTK Broadway) in Settings
  and the Ask bar against the development system service. **Verified in a
  VM** (CI image job on PR 19): in the real Plasma session the daemon
  scanned system logs, crash reports and unused runtimes without problems,
  and asking the assistant "Empty the trash" (confirmed) removed a test
  file from the user's trash (`cleanup=ok`). Cleaning system items needs an
  administrator password, so it is covered by unit and D-Bus tests only.
- **Date:** 2026-12-14

## Context

A full disk is the most common way a computer stops working well: apps fail
to save, updates can't install. The health check (PR 17) already says when
space runs low, but could only open the Storage page. Users expect a "Free
up space" button that removes what is safe to remove and nothing else, and
to be able to ask for it ("my disk is full", "empty the trash").

On MadOS the things that pile up and can go without harm are:

- the user's **trash** (`$XDG_DATA_HOME/Trash`, freedesktop trash spec, what
  Dolphin uses);
- **picture previews** (`$XDG_CACHE_HOME/thumbnails`), made again on demand;
- **app caches** in `$XDG_CACHE_HOME` and Flatpak apps' `~/.var/app/*/cache`;
- **system logs** (journald's archived files in `/var/log/journal`);
- **crash dumps** (`/var/lib/systemd/coredump`);
- **Flatpak runtimes** no installed app needs any more, typically left
  after removing an app (system installation; Discover installs there,
  ADR-007).

The OS image itself is managed by bootc (ADR-004): it keeps the booted and
the rollback deployment, and prunes older ones itself. The rollback
deployment is what makes undoing an update possible.

## Decision

- **A closed set of items, never paths.** `mados_api::cleanup::Item` lists
  the six things above; nothing else can be cleaned, and no caller can pass
  a path, pattern or command. Each item has a plain-English description of
  what it is and why removing it is safe.
- **Look first, then ask with the amounts.** A scan reports, per item, the
  disk space it uses (allocated blocks) and how many files/runtimes it holds.
  Settings and the assistant show that and ask "Free up 1.6 GiB? This will
  empty the trash (1.2 GiB) and …" before anything is deleted. The trash
  question adds that its files can't be brought back.
- **Conservative rules.**
  - App cache: only regular files neither read nor changed for **30 days**
    (both atime and mtime, so files in use stay); symlinks and sockets are
    left alone; app data folders are never treated as cache.
  - System logs: archived journal files older than **2 weeks**, removed with
    journald's own `journalctl --vacuum-time=14d`; active journal files and
    the last two weeks are kept for troubleshooting.
  - Runtimes: exactly what Flatpak itself calls unused. Flatpak has no dry
    run, so the scan runs `flatpak uninstall --system --unused` and answers
    "n" on stdin (C locale), reading the list it prints before its question;
    cleaning runs the same command with `--noninteractive -y`. Pinned
    runtimes are never in that list.
  - Deleting never follows symbolic links (a link in the trash to a folder
    removes the link, not the folder).
- **The previous system version is kept, always.** No item touches bootc
  deployments; the report's `kept` says so ("The previous system version
  (0.1.0, 2026-12-01) is kept so you can undo an update."), and an update
  waiting for a restart is kept too.
- **Who deletes what.** The user's items (trash, previews, cache) are
  deleted by the user's own process (Settings or mados-ai), with no
  privileges. System items go through two new `org.mados.System1` methods
  in mados-daemon (`ApiLevel` 3):
  - `GetCleanupStatus() → s` — JSON `cleanup::Report` of the system items;
    read-only, no authorization (sizes of logs are not sensitive).
  - `FreeUpSpace(as items) → s` — JSON `cleanup::Outcome`. Accepts only the
    three system item names (anything else is `InvalidArgs` before polkit),
    then authorizes the caller with the new polkit action
    `org.mados.system.cleanup` (**administrator**, `auth_admin_keep` for
    the active session: logs belong to every user of the computer). One
    cleanup at a time (`Busy`). The daemon runs only fixed programs with
    fixed arguments (`/usr/bin/journalctl`, `/usr/bin/flatpak`).
- **Assistant (ADR-003 rule: intent + policy row + executor arm + tests).**
  `CleanupStatus` (read-only, `storage.cleanup.status`) answers "how much
  space can I free?" and offers the cleanup as an action; `FreeUpSpace
  { items }` (`storage.cleanup`, privileged: always confirmed) is narrowed
  to the items that hold something before the question is asked, so the
  confirmed request deletes exactly what the question listed. "Empty the
  trash" asks only about the trash. The offline rules and the AI brain's
  schema produce the same intents.
- **Health check:** the low-disk finding's fix is now `Fix::FreeUpSpace`.
  In Settings it opens Storage; in the assistant it becomes a "Free up
  1.6 GiB" action with the question above.
- **Settings → Storage** gets a "Free up space" card: one row per item with
  a tick box, what it is, its size, "Needs an administrator password" for
  system items, and a "Free Up 1.6 GiB" button that follows the ticks.

## Alternatives considered

- **Delete all of `~/.cache`:** frees more, but running apps keep live
  files there; the 30-day rule removes what is clearly abandoned.
- **Remove the rollback deployment** (`rpm-ostree cleanup -r` style): frees
  a lot, but takes away undoing an update, one of MadOS's promises (ADR-004).
- **Compute unused runtimes ourselves, or link libflatpak:** our own rules
  would drift from Flatpak's (extensions, pins, per-user apps); linking
  libflatpak adds a C library to a root service. Asking the `flatpak`
  command and answering "n" uses Flatpak's own logic with no new dependency.
- **Do everything in mados-daemon:** the daemon runs with `ProtectHome=yes`
  and should not reach into home folders; the user's files are the user's.

## Consequences

- Cleaning system items always asks for an administrator password, so the
  VM smoke test (unattended) checks the system scan and the user cleanup
  only; the system clean is covered by unit and D-Bus tests.
- The scan's "n" answer relies on Flatpak printing the list before its
  question, which it has done since `--unused` exists (checked on Flatpak
  1.18.6); if that changes, the scan shows no unused runtimes rather than
  removing any.
- mados-daemon now deletes files (journal archives through journalctl,
  crash dumps) and removes Flatpak runtimes as root, after polkit; see
  docs/security.md.

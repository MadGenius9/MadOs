# ADR-007: App store: KDE Discover with Flathub

- **Status:** Accepted; verified in a VM (CI run #51: Discover starts, Flathub is a system remote, no failed units)
- **Date:** 2026-12-08

## Context

Users should be able to find and install any desktop app or game without a
terminal. MadOS is an image-based system (bootc, ADR-001): the OS image is
read-only, so user apps come as Flatpaks, which install into `/var` and
survive system updates and rollbacks.

What the Fedora 44 Kinoite base already ships (checked in
`quay.io/fedora-ostree-desktops/kinoite:44`):

- KDE Discover 6.8 with its Flatpak and rpm-ostree backends, and the Flatpak
  permissions module in System Settings.
- One Flatpak remote, **Fedora Flatpaks** (`oci+https://registry.fedoraproject.org`),
  added at boot by `flatpak-add-fedora-repos.service`. It carries Fedora's
  rebuilds of a few hundred apps and no Steam, Heroic, Lutris or Discord.
- **Flathub** only as an opt-in through `fedora-third-party`, which is
  turned on by a page of KDE's first-boot wizard. MadOS skips that wizard
  in development images, so Flathub was never available.

Flathub carries most Linux desktop apps and the game launchers people ask
for (Steam, Heroic, Lutris, Bottles, Prism Launcher…), checked with
`flatpak remote-ls flathub`.

## Decision

- **Discover is the MadOS app store.** No MadOS store is written for 0.1.
- **Flathub is on by default, unfiltered.** `mados-flathub.service` runs once
  per installed system (`ConditionPathExists=!/var/lib/flatpak/.mados-flathub`)
  and runs `flatpak remote-add --system --if-not-exists --from flathub
  /usr/share/mados/flathub.flatpakrepo`. The file is Flathub's published
  `flathub.flatpakrepo` and carries its signing key, so adding the remote
  needs no network. A user who removes Flathub keeps it removed.
- **Fedora's Flatpak remote is turned off** (preset `disable
  flatpak-add-fedora-repos.service`), so Discover shows each app once, from
  one source. Systems that already added it keep it.
- **`steam-devices`** (Fedora package, udev rules) is installed so Steam
  from Flathub can use game controllers and VR headsets.
- MadOS apps open the store through `mados_core::store::StoreView` (start
  page, Games category, Steam's page): a fixed program with fixed
  arguments. The first-run window and Settings → Applications offer these
  buttons. For "install X" the assistant finds the app on Flathub and asks before
  it installs it (ADR-015).
- The dev smoke test checks that Discover starts (D-Bus name
  `org.kde.discover`) and that Flathub is a system remote
  (`MADOS_APPS … store=ok flathub=ok`).

## Alternatives considered

- **Our own store app (GTK, on libflatpak/AppStream).** It would show MadOS
  branding, but it duplicates mature upstream work (search, ratings,
  screenshots, updates, permissions, add-ons, error handling) that Discover
  already does, against CLAUDE.md's "don't reimplement mature upstream
  infrastructure". Revisit with the custom shell (M9), when Plasma
  components get replaced anyway; it can reuse the same Flathub remote.
- **Static remote in `/usr/share/flatpak/remotes.d/`.** Flatpak only
  materialises it when root touches the system installation; an ordinary
  user saw no remotes (tested), so Discover could have started empty.
- **Keep Fedora Flatpaks next to Flathub.** Many apps would appear twice
  with a source picker, which confuses non-technical users.
- **Preinstall Steam.** About 1 GB of runtimes for users who may not want
  it; one click in Discover does the same.

## Consequences

- Flathub is a third party. Apps are sandboxed by Flatpak, Discover shows
  each app's permissions and whether the publisher is verified; see
  `docs/security.md`.
- Installing a system-wide Flatpak uses Flatpak's own polkit actions
  (`org.freedesktop.Flatpak.*`), unchanged from Fedora.
- Discover's rpm-ostree backend still lists OS updates; MadOS Settings
  remains the place for system updates (ADR-004).

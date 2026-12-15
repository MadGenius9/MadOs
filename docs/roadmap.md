# MadOS roadmap

Status legend: **done** (verified), **implemented** (written and tested where
this environment allows; awaiting end-to-end verification), **planned**.

| Milestone | Scope | Status |
|---|---|---|
| **M0 — Repository/bootstrap** | monorepo, CLAUDE.md, ADRs, product metadata, Makefile, CI, tests | done |
| **M1 — Bootable VM image** | bootc Containerfile (Fedora 44 Kinoite base), qcow2 via image-builder, QEMU tooling, smoke test with boot markers, experimental installer ISO | **done (qcow2)**: CI run #2 built the image and qcow2 and the smoke test passed under KVM/UEFI — boot in 57 s, no failed units, Wayland KDE session (KDE's first-boot wizard user; the development user's own session was verified in run #7), network, clean reboot and shutdown. Installer ISO verified in a VM in run #19 (build, unattended install, installed system passes the smoke test) |
| **M2 — Branded functional desktop** | MadOS look-and-feel, wallpaper, accent, os-release identity; terminal, files, browser (upstream) | mostly verified (runs #7, #8): the development user is logged in by Plasma Login Manager (Fedora 44 KDE no longer uses SDDM); MadOS wallpaper; MadOS first-run window at first login with KDE's "Welcome to Fedora!" Welcome Center turned off; terminal, files, browser and MadOS Settings start in that session; "Welcome to MadOS" / "Powered by MadOS" at boot (runs #4, #5). Run #12 verified that Plasma reads the MadOS defaults (look-and-feel, accent, kded settings) ahead of Fedora's (`defaults=ok`). The Afterglow look with a lightning wallpaper (ADR-012) is verified in a VM (run #95, `theme=ok`) |
| **M3 — MadOS system services** | `mados-daemon` (`org.mados.System1`): system info, update status, polkit-authorized power | implemented; D-Bus/polkit logic tested on a private bus |
| **M4 — Mad Settings** | GTK 4 app: About, Network & Wi-Fi (status, radio, scan and join networks with password prompt), Bluetooth (power, search, pairing with PIN/passkey prompts, connect, forget), Display (outputs + brightness), Sound (output and input device choice, volume + mute per device), Users (read-only), Applications (installed apps; app store buttons, ADR-007), Privacy, Power (battery, power mode, screen and sleep timeouts, restart/shut down), Updates (read-only), Assistant, Storage with Free up space (ADR-011); other categories honestly marked; next: hidden/enterprise Wi-Fi, display modes | partial |
| **M5 — Mad AI** | intent → policy → API architecture, rule-based provider, confirmations; Wi-Fi/Bluetooth status questions, connecting paired Bluetooth devices, opening Settings pages (mock-tested, #4); Ask bar on Meta+Space from anywhere (`mados-ask`, ADR-008); opt-in AI brain (Claude, user's own API key in the keyring, offline fallback, ADR-009; mock-tested, unverified with a real key); health check with one-click fixes ("What's wrong with my computer?", also Settings → Health check); Do Not Disturb and Night Light by asking, confirmed first (ADR-010, verified in a VM); Free up space by asking, shown before and confirmed first (ADR-011, verified in a VM); next: more capabilities | partial |
| **M6 — Installer** | Anaconda/bootc ISO proven end-to-end, first-run experience (`mados-first-run`) | **VM install proven (run #19)**: the ISO builds, installs unattended and the installed system passes the full smoke test with SELinux enforcing; `mados-first-run` greets the user. Fixes on the way: `autovt@.service` (#9), text-login default target (#12), installer `selinux=0` (#13), `/etc/.pwd.lock` label (#15). Account-file labels (`shadow`/`gshadow`) fixed by `restorecon` at boot (ADR-006) and **verified (CI runs #31–#36: `labels=ok`)**. **Interactive install verified (CI run #45)**: `make iso-test-interactive` answers the installer's text UI over serial (user `mados`, whole disk, default layout) and the installed system passes the full smoke test. The installer now defaults to a plain XFS `/` only (Anaconda conf.d): Fedora's btrfs default broke `systemd-remount-fs` (run #36) and a separate `/home` partition cannot mount on bootc (run #44). Open: graphical installer UI, real hardware (M8) |
| **M7 — Update/rollback** | update API + UI, published signed images, automatic rollback on failed boot | partial: check/install/rollback API + Settings UI implemented (tested with fake/simulated bootc); base image pinned by digest; signed publishing to ghcr.io implemented (CI, after the smoke test) and waiting for the signing key ([publishing.md](development/publishing.md)); signature policy verified against a local registry, `bootc upgrade` from the registry unverified; automatic rollback on a failed boot health check with greenboot **verified in CI run #54** (`make rollback-test`: a broken update failed its health check on 4 boots, then the VM returned to the good deployment by itself) |
| **M8 — Physical laptop testing** | deliberate testing on spare hardware; Secure Boot | planned — **no physical installs before this milestone** |
| **M9 — Custom shell progression** | MadOS shell/launcher/panel/notifications replacing Plasma components | planned |
| **M10 — Beta** | stable channel, documentation, release process | planned |

## Next steps (in order)

1. ~~Run CI's `image` job~~ — done; run #2 boots and passes the smoke test.
2. ~~Pin the base image digest~~ — done (`make update-base` moves the pin).
3. ~~App-launch smoke checks and audio-device check~~ (implemented; first
   result comes with the first successful VM boot in CI).
4. ~~Settings: Network & Wi-Fi page via NetworkManager D-Bus~~ (status and
   radio switch done; choosing and joining networks done, mock-tested;
   hidden and enterprise networks next).
5. ~~Prove `make iso` end-to-end in CI~~ — done in run #19 (VM install).

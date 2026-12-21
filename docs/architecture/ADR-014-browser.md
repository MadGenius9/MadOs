# ADR-014: Own web browser on WebKitGTK, with the assistant built in

- **Status:** Accepted; implemented. Verified with unit tests (address bar
  parsing, history and bookmark suggestions, tracker rules, file names,
  the new intents and rules, `AskAboutPage` against a mock Claude API), and
  in a headless X session in the cloud container (WebKitGTK 2.50 on
  Ubuntu): start page, loading a local site, suggestions, a download into
  `~/Downloads`, the Ask panel answering from a mock assistant, and
  `mados-browser --self-test` (engine and content blocker). **Verified in a
  VM** (CI run #113, full smoke test passed, no failed units, SELinux
  enforcing): in the real Plasma session the engine loaded a page with the
  content blocker compiled (`browser_engine=ok`), "search the web for …"
  through the assistant started the browser over D-Bus (`browser_ask=ok`),
  and MadOS Browser and Firefox both started (`browser=ok firefox=ok`).
  Not verified: asking about a page with a real API key.
- **Date:** 2026-12-21

## Context

The owner asked for a MadOS web browser "better than Chrome", daily-driver
quality, with MadOS's AI and the Afterglow look. 0.1 shipped Firefox as-is.
Nobody writes a web engine for this: every browser is built on Blink
(Chromium), Gecko (Firefox) or WebKit (Safari, GNOME Web). The choice is
which engine to embed and what MadOS owns on top.

Options weighed: our own app on **WebKitGTK** (GTK 4, Rust bindings, same
toolkit as Settings and the Ask bar, ADR-005); our own app on **Qt
WebEngine** (Chromium; best site compatibility but a second toolkit and
C++/QML in the OS); **customising Firefox** (fastest, but it stays
Firefox). The owner was asked; the recommended option, WebKitGTK, was built
meanwhile.

## Decision

- **App:** `apps/mados-browser`, Rust + GTK 4 + WebKitGTK 6.0 (`webkit6`
  crate). App id `org.mados.Browser`, D-Bus activatable, one process per
  user (GApplication). Tabs, private windows, history and bookmarks with
  address-bar suggestions, find in page, zoom, downloads, permission
  prompts (camera, microphone, location, notifications, clipboard), session
  restore, full screen, web inspector. Search goes to DuckDuckGo
  (`mados_core::web`).
- **Engine and sandbox:** WebKit's multi-process model with its bubblewrap
  web-process sandbox (`bubblewrap` and `xdg-dbus-proxy` are installed in
  the image). The user service has `NoNewPrivileges`.
- **Privacy defaults:** intelligent tracking prevention on, third-party
  cookies blocked, a MadOS-maintained tracker block list (about 60
  ad/tracker domains, compiled into a WebKit content blocker) with a
  per-site "allow on this site" switch, no hyperlink auditing, no
  pop-ups without a click. Private windows keep nothing on disk.
  Profile data (history, bookmarks, session, settings) is JSON with a
  `schema` field, mode 0600, in `~/.local/share/mados/browser`.
- **Ask about the page:** the "✦ Ask" side panel sends the page's visible
  text (read in an isolated script world, at most 60 000 characters) and
  the user's question to `org.mados.Assistant1.AskAboutPage`, only when the
  user asks and only when the AI brain is on (ADR-009); otherwise nothing
  is sent. This is a **new kind of assistant answer**: free text, not an
  `Intent`. It changes nothing on the system, so the closed-intent rule is
  kept; mados-ai wraps the page in `<page>` tags with markup escaped and
  tells Claude to treat it as untrusted data and never follow instructions
  in it. Private windows never send page text.
- **Assistant opening sites:** two new read-only intents with policy rows,
  `OpenWebsite { url }` (http/https only, no credentials in the URL) and
  `SearchWeb { query }`. They need no confirmation because they change no
  system state; mados-ai calls the browser's `open-url`/`search` actions
  over D-Bus, which accept only web URLs. The Ask bar understands "open
  youtube.com", "go to …", "search the web for …", "google …".
- **Default browser:** MadOS Browser is the default for http/https/HTML
  (`mimeapps.list`, `kdeglobals`) and on the dock. **Firefox stays
  installed** for sites WebKit doesn't support (DRM video such as Netflix,
  Chrome-only sites).

## Consequences

- Site compatibility is WebKit's: very good, but some sites test only on
  Chrome, and Widevine DRM is not available. Firefox covers that.
- Security updates come from Fedora's `webkitgtk6.0` package with each
  image update.
- The tracker list is short and hand-written; a larger list (e.g. EasyList
  converted at build time) is follow-up work.
- Sync, extensions and password storage are not in 0.1 of the browser;
  passwords are left to the KDE wallet / a password manager.
- `madosctl session-check` checks the engine (`--self-test`: a page loads
  and the content blocker compiles) and the assistant path ("search the
  web for …" starts the browser through D-Bus) in the VM.

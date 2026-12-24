# ADR-015: Open apps, find files and install apps by asking

- **Status:** Accepted; verified in a VM (CI run #134: opened KWrite and a found file, installed an app from Flathub)
- **Date:** 2026-12-24

## Context

The Ask bar understood "open Steam", "find the PDF from yesterday" and
"install Discord", but answered that it could not do them. ADR-003 lets the
assistant do only what a closed intent describes, and never run a command.
`mados-ai` also runs with `NoNewPrivileges`, which every child process
inherits: a terminal started by it could not use `sudo`.

## Decision

New intents: `FindFile`, `OpenApp` and `InstallApp` come from what the user
says. `OpenFile`, `ShowInFolder` and `InstallStoreApp` carry an exact path or
app id, so only the assistant itself can offer them, as a button or a
question. The AI brain cannot produce them: `Intent::from_provider_json`
rejects them and its schema does not list them.

**Starting programs.** `mados-ai` asks the user's systemd for a transient
unit (`StartTransientUnit`), so apps do not inherit its restrictions and do
not stop with it. A unit runs one of three fixed programs with fixed
arguments and one checked value, without a shell and without variable
expansion:

| Program | Value |
|---|---|
| `/usr/bin/kstart --application` | the desktop file id of an installed app |
| `/usr/bin/kde-open` | the `file://` address of a file in the home folder |
| `/usr/bin/flatpak install --system --assumeyes --app flathub` | a valid Flathub app id |

**Opening** an app or a file and showing a folder need no confirmation. They
do what a click on the icon does.

**Finding files** compares names, folders and dates. It never reads the
contents. It skips hidden folders and symbolic links and stops after
5 seconds or 500 000 entries; the answer then says that it did not look
everywhere. Results go only to the user, never to the AI brain. Programs and
scripts are never opened, only shown in their folder. The path is resolved
and checked again just before it is opened.

**Installing** always asks first and names the app, its summary and its
Flathub id. `flatpak search` (fixed path, the user's words after `--`) looks
in the catalogue on the computer; the words are not sent anywhere. If the
app is already installed, the assistant offers to open it. The download runs
in its own unit, one per app, and a notification tells the user when it ends.
Flatpak's own polkit rules decide whether the user may install.

## Alternatives considered

- **Start apps as children of `mados-ai`.** They would inherit
  `NoNewPrivileges` and stop when the service restarts.
- **The desktop portal's `OpenURI`.** It shows an app chooser instead of
  opening the default app.
- **KDE's file index (Baloo).** It can be off, and it also indexes contents.
  Looking through the home folder needs no index.
- **Open Discover on the app's page.** It still leaves the user to find the
  button. Discover stays the place to browse, update and remove apps.

## Consequences

- Flathub is a third party (ADR-007). The question before an install names
  the exact app id, but Flatpak's permission list is only in Discover.
- File search covers the home folder, not external drives.
- The VM smoke test opens KWrite and a test file through the assistant
  (`MADOS_APPS … app_open=ok file_open=ok`). `store_find` reports whether
  "install Discord" found the app, and `store_install` whether a very small
  app was installed. Both need the internet, so they cannot fail the test.

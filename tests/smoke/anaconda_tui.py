#!/usr/bin/env python3
"""Drives Anaconda's text UI over a serial console, as a person would.

Used by `iso_install.py --interactive` to test the interactive install path:
no kickstart is given, so Anaconda applies the ISO's
interactive-defaults.ks (bootc payload, boot to the desktop) and the
storage and user choices are made in the UI. The driver reads each screen,
answers it, and refuses screens it does not recognise (the test then fails
and prints the screen), so a changed installer UI shows up as a clear
failure rather than a hang.

    anaconda_tui.py --self-test     check the screen logic against samples
"""
from __future__ import annotations

import re
import socket
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

# Cursor positioning (a terminal multiplexer redrawing the screen) starts a
# new line; other escape sequences are dropped.
CURSOR_RE = re.compile(r"\x1b\[[0-9;]*[Hf]")
ANSI_RE = re.compile(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)?|[@-Z\\-_])")
# With inst.notmux, Anaconda's output reaches the console through the
# journal: each line carries "[  35.02] anaconda[1971]: ", and a line is only
# shown once it is complete, so a prompt's last line ("'r' to refresh]: ")
# appears in front of the next screen, and a one-line prompt ("Enter a new
# value ...: ") not at all (CI run #32).
JOURNAL_RE = re.compile(r"^\[\s*\d+\.\d+\] [^\s\[]+\[\d+\]: ", re.M)
# simpleline (Anaconda's TUI) separates screens with a row of '=' (possibly
# after the held-back end of the previous prompt).
SEPARATOR_RE = re.compile(r"^.*?={20,}[ \t]*$", re.M)
# "3) [x] Installation Destination" (two may share a line, in columns)
CHECK_RE = re.compile(r"(\d+)\) \[(.)\] (\S.*?)(?=\s{2,}|\s*$)", re.M)
# "5) Password" (no check box)
OPTION_RE = re.compile(r"(\d+)\) (?!\[)(\S.*?)(?=\s{2,}|\s*$)", re.M)
FINISHED_RE = re.compile(r"Installation complete", re.I)
# Text that shows a screen is waiting for input (its prompt line may be held back).
WAITING_RE = re.compile(r"Please make a selection|Password|Enter a new value|Use text mode|'yes' or 'no'")
FAILED_RE = re.compile(r"Traceback \(most recent|An unknown error has occur|The following error occurred", re.I)


class UiError(Exception):
    """The installer showed something the driver does not know how to answer."""


def clean(text: str) -> str:
    return JOURNAL_RE.sub("", ANSI_RE.sub("", CURSOR_RE.sub("\n", text)).replace("\r", ""))


def last_screen(text: str) -> str:
    """The most recent screen: what follows the last separator row."""
    text = clean(text)
    parts = SEPARATOR_RE.split(text)
    return parts[-1].strip("\n")


def checks(screen: str) -> dict[str, tuple[str, str]]:
    """{label: (number, mark)} for check-box entries (mark: x, !, space)."""
    return {m.group(3).strip(): (m.group(1), m.group(2)) for m in CHECK_RE.finditer(screen)}


def options(screen: str) -> dict[str, str]:
    """{label: number} for plain numbered entries."""
    return {m.group(2).strip(): m.group(1) for m in OPTION_RE.finditer(screen)}


def is_prompt(screen: str) -> bool:
    """True when the screen ends with a question waiting for input."""
    return bool(re.search(r"[:?]\s*$", screen))


@dataclass
class Driver:
    """Answers one screen at a time; keeps track of what it has filled in."""

    user: str
    password: str
    disk: str = "vda"
    user_name_set: bool = False
    password_set: bool = False
    user_done: bool = False
    root_done: bool = False
    began: bool = False
    finished: bool = False
    # Answers to type next without waiting for a prompt (it may never show).
    queued: list[str] = field(default_factory=list)
    seen: dict[str, int] = field(default_factory=dict)

    def respond(self, screen: str) -> str:
        """The input for `screen` (Enter is added by the caller)."""
        screen = last_screen(screen)
        # Refuse to loop: the same screen answered the same way many times
        # means the answer is not taking effect.
        key = re.sub(r"\s+", " ", screen)[-400:]
        self.seen[key] = self.seen.get(key, 0) + 1
        if self.seen[key] > 4:
            raise UiError("the installer keeps showing the same screen")
        if FAILED_RE.search(screen):
            raise UiError("the installer reported an error")
        if FINISHED_RE.search(screen):
            self.finished = True
            return ""

        # Value prompts (asked after choosing an entry).
        if re.search(r"Password \(confirm\):\s*$", screen) or re.search(r"Password:\s*$", screen):
            if self.user_name_set:
                self.password_set = True
            return self.password
        m = re.search(r"Enter a new value for '([^']+)'", screen)
        if m:
            name = m.group(1).lower()
            if "user name" in name:
                self.user_name_set = True
                return self.user
            if "full name" in name:
                return "Test User"
            raise UiError(f"unexpected value prompt: {m.group(1)}")
        if re.search(r"(weak|dictionary).*\n.*(yes|no)", screen, re.I | re.S) and "yes" in screen:
            return "yes"

        c, o = checks(screen), options(screen)

        # Text mode offered instead of a remote graphical session.
        if "Use text mode" in o:
            return o["Use text mode"]

        # The hub.
        if "to begin installation" in screen:
            if re.search(r"Processing|Probing|Checking|Downloading", screen):
                # A spoke is still being set up: refresh until it settles.
                self.seen[key] = 0
                return "r"
            if not self.user_done and "User creation" in c:
                return c["User creation"][0]
            for label, (num, mark) in c.items():
                if mark == "!":
                    if label in ("Installation Destination", "Root password", "Root account", "User creation"):
                        return num
                    raise UiError(f"hub entry needs input the driver does not provide: {label}")
            self.began = True
            return "b"

        # User creation spoke.
        if "Create user" in c:
            if c["Create user"][1] != "x":
                return c["Create user"][0]
            if not self.user_name_set and "User name" in o:
                self.user_name_set = True
                self.queued = [self.user]
                return o["User name"]
            if not self.password_set and "Password" in o:
                self.password_set = True
                self.queued = [self.password, self.password]
                return o["Password"]
            admin = c.get("Administrator")
            if admin and admin[1] != "x":
                return admin[0]
            self.user_done = True
            return "c"

        # Root account spoke: keep root locked (the user is an administrator).
        if "Disable root account" in o or "Disable root account" in c:
            if self.root_done:
                return "c"
            self.root_done = True
            return o.get("Disable root account") or c["Disable root account"][0]

        # Storage.
        if "Partitioning Options" in screen or "Partition Scheme" in screen:
            use_all = c.get("Use All Space")
            if use_all and use_all[1] != "x":
                return use_all[0]
            return "c"
        if "Installation Destination" in screen or "Probing storage" in screen:
            disks = {label: v for label, v in c.items() if f"({self.disk})" in label}
            if not disks:
                raise UiError(f"disk {self.disk} not offered")
            num, mark = next(iter(disks.values()))
            return num if mark != "x" else "c"

        raise UiError("unrecognised screen")


class Console:
    """A QEMU serial port exposed as a Unix socket (vm.VmConfig.serial_socket)."""

    def __init__(self, path: Path, timeout: float = 60):
        deadline = time.monotonic() + timeout
        while True:
            try:
                self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                self.sock.connect(str(path))
                break
            except OSError:
                self.sock.close()
                if time.monotonic() > deadline:
                    raise
                time.sleep(0.5)
        self.sock.settimeout(1)
        self.pending = ""

    def read_for(self, seconds: float) -> str:
        """Collects output for up to `seconds`."""
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline:
            try:
                data = self.sock.recv(65536)
            except socket.timeout:
                continue
            if not data:
                raise ConnectionError("serial console closed")
            self.pending += data.decode("utf-8", errors="replace")
        return self.pending

    def wait_screen(self, ready, timeout: float, quiet: float = 2.0) -> str:
        """Waits until ready(text) holds and the console has been quiet for
        `quiet` seconds; returns the text since the last send."""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            before = len(self.pending)
            self.read_for(quiet)
            if len(self.pending) == before and ready(clean(self.pending)):
                return self.pending
        raise TimeoutError(f"no expected screen within {timeout:.0f}s")

    def send(self, text: str) -> None:
        self.pending = ""
        self.sock.sendall((text + "\r").encode())

    def close(self) -> None:
        self.sock.close()


def drive(console: Console, driver: Driver, start_timeout: float, install_timeout: float, log=print) -> None:
    """Runs the install through the UI until Anaconda says it is complete."""
    # Anaconda prints boot noise first; wait for its first real screen.
    text = console.wait_screen(lambda t: "Please make a selection" in t or "Use text mode" in t, start_timeout)
    while True:
        screen = last_screen(text)
        answer = driver.respond(screen)
        shown = "<password>" if answer == driver.password else repr(answer)
        title = next((l.strip() for l in screen.splitlines() if l.strip()), "")
        log(f"anaconda-tui: [{title[:60]}] -> {shown}")
        if answer == "r":
            time.sleep(3)
        console.send(answer)
        if driver.finished:
            return
        while driver.queued:
            # The value or password prompt: give it time to appear, then answer.
            console.read_for(4)
            value = driver.queued.pop(0)
            log(f"anaconda-tui: (prompt) -> {'<password>' if value == driver.password else repr(value)}")
            console.send(value)
        if driver.began:
            # Installing. The final "Press ENTER to quit" line may never show
            # (see JOURNAL_RE), so once the console has been quiet for a while,
            # press Enter: nothing reads input until that prompt, which then
            # takes it, ends the installer and reboots (QEMU -no-reboot exits).
            text = console.wait_screen(lambda t: True, install_timeout, quiet=60)
            if FAILED_RE.search(clean(text)):
                raise UiError("the installer reported an error")
            if "Please make a selection" not in clean(text):
                log("anaconda-tui: installing; pressing Enter for the final prompt")
                console.send("")
                return
            driver.began = False
        else:
            text = console.wait_screen(lambda t: bool(WAITING_RE.search(t) or is_prompt(last_screen(t))), 300)


# ----------------------------------------------------------------- self-test

HUB = """\
================================================================================
================================================================================
Installation

1) [x] Language settings                 2) [x] Time settings
       (English (United States))                (America/New_York timezone)
3) [!] Installation Destination          4) [x] Network configuration
       (Automatic partitioning                  (Connected: enp0s2)
       selected)
5) [!] Root password                     6) [ ] User creation
       (Root account is disabled)               (No user will be created)

Please make a selection from the above ['b' to begin installation, 'q' to quit,
'r' to refresh]: """

DESTINATION = """\
================================================================================
Installation Destination

1) [ ] Virtio Block Device: 64 GiB (vda)

No disks selected; please select at least one disk.

Please make a selection from the above ['c' to continue, 'q' to quit, 'r' to
refresh]: """

PARTITIONING = """\
================================================================================
Partitioning Options

1) [ ] Replace Existing Linux system(s)
2) [x] Use All Space
3) [ ] Use Free Space
4) [ ] Manually assign mount points

Installation requires partitioning of your hard drive. Select what space to use
for the install target or manually assign mount points.

Please make a selection from the above ['c' to continue, 'q' to quit, 'r' to
refresh]: """

USER_EMPTY = """\
================================================================================
User creation

1) [ ] Create user

Please make a selection from the above ['c' to continue, 'q' to quit, 'r' to
refresh]: """

USER_FORM = """\
================================================================================
User creation

1) [x] Create user
2) Full name
3) User name
   user
4) [x] Use password
5) Password
6) [ ] Administrator
7) Groups

Please make a selection from the above ['c' to continue, 'q' to quit, 'r' to
refresh]: """

ROOT = """\
================================================================================
Root account

1) Disable root account
2) Enable root account

Please make a selection from the above ['c' to continue, 'q' to quit, 'r' to
refresh]: """


RDP = (
    "\x1b[1;1H================================================================================"
    "\x1b[2;1HText mode provides a limited set of installation options. It does not offer"
    "\x1b[3;1Hcustom partitioning for full control over the disk layout. Would you like to use"
    "\x1b[4;1Hremote graphical access via the RDP protocol instead?"
    "\x1b[6;1H1) Use graphical mode via Remote Desktop Protocol"
    "\x1b[7;1H2) Use text mode"
    "\x1b[9;1HPlease make a selection from the above ['c' to continue, 'q' to quit, 'r' to"
    "\x1b[10;1Hrefresh]: "
)


# The hub as CI run #32 showed it with inst.notmux (through the journal).
JOURNAL_HUB = """\
[   35.027680] anaconda[1971]: refresh]: ================================================================================
[   35.028496] anaconda[1971]: ================================================================================
[   35.028821] anaconda[1971]: Installation
[   35.029450] anaconda[1971]: 1) [x] Language settings                 2) [x] Time settings
[   35.029811] anaconda[1971]:        (English (United States))                (America/Phoenix timezone)
[   35.030456] anaconda[1971]: 3) [!] Installation Destination          4) [x] Network configuration
[   35.030797] anaconda[1971]:        (Processing...)                          (Connected: enp0s1)
[   35.031454] anaconda[1971]: 5) [!] Root password                     6) [!] User creation
[   35.031801] anaconda[1971]:        (Root account is disabled)               (No user will be created)
[   35.032457] anaconda[1971]: Please make a selection from the above ['b' to begin installation, 'q' to quit,
"""


def self_test() -> int:
    d = Driver(user="mados", password="pw-Strong-123!x")
    steps = [
        (RDP, "2"),
        (JOURNAL_HUB, "r"),
        (HUB, "6"),  # user first
        (USER_EMPTY, "1"),
        (USER_FORM, "3"),  # then types the queued user name
        (USER_FORM.replace("   user", "   mados"), "5"),  # then the queued password twice
        (USER_FORM.replace("   user", "   mados"), "6"),
        (USER_FORM.replace("[ ] Administrator", "[x] Administrator"), "c"),
        (HUB, "3"),
        (DESTINATION, "1"),
        (DESTINATION.replace("[ ] Virtio", "[x] Virtio"), "c"),
        (PARTITIONING, "c"),
        (HUB.replace("3) [!]", "3) [x]"), "5"),
        (ROOT, "1"),
        (HUB.replace("[!]", "[x]"), "b"),
        ("Installation complete. Press ENTER to quit: ", ""),
    ]
    failures = 0
    for screen, want in steps:
        got = d.respond(screen)
        if screen is USER_FORM and d.queued != ["mados"]:
            failures += 1
            print(f"FAIL: user name not queued after choosing it: {d.queued}")
        d.queued = []
        if got != want:
            failures += 1
            print(f"FAIL: {last_screen(screen).splitlines()[0]!r}: got {got!r}, want {want!r}")
    if not d.finished:
        failures += 1
        print("FAIL: install not marked finished")
    try:
        Driver(user="u", password="p").respond("Something new\n\nPlease make a selection ['c' to continue]: ")
        failures += 1
        print("FAIL: unknown screen accepted")
    except UiError:
        pass
    try:
        Driver(user="u", password="p").respond(HUB.replace("Root password", "Kdump settings"))
    except UiError:
        failures += 1
        print("FAIL: refused a hub whose unknown entry is complete")
    try:
        Driver(user="u", password="p", user_done=True).respond(
            HUB.replace("3) [!]", "3) [x]").replace("5) [!] Root password", "5) [!] Mystery")
        )
        failures += 1
        print("FAIL: began with an unknown incomplete hub entry")
    except UiError:
        pass
    print(f"anaconda_tui self-test: {'FAILED' if failures else 'PASSED'} ({len(steps) + 3} cases)")
    return 1 if failures else 0


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        sys.exit(self_test())
    print(__doc__, file=sys.stderr)
    sys.exit(2)

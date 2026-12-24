#!/usr/bin/env python3
"""MadOS VM smoke test.

Boots an image in QEMU (UEFI) and checks, in order:

  1. boot       MADOS_BOOT_OK marker on the serial console (written by
                mados-boot-report.service after graphical.target)
  2. units      no failed systemd units (from the marker's failed= field)
     selinux    SELinux is enforcing (from the marker's selinux= field)
     labels     account database files (passwd, shadow, ...) carry the SELinux
                types the policy expects (the marker's labels= field)
     health     greenboot's boot health check passed and GRUB counts boots,
                so a failing update would be rolled back (ADR-004)
  3. session    MADOS_SESSION_OK: an active Wayland/X11 user session of the
                development user (--expect-user)
     apps       MADOS_APPS (dev images): terminal, file manager, the MadOS
                browser, Firefox and settings each started and claimed their
                D-Bus name
     audio      MADOS_APPS audio=ok: sound card + PipeWire default sink
     sound      MADOS_APPS sound=ok: the Settings sound page's library lists an
                output and an input on PipeWire, sets each as the default and
                changes (then restores) the input's volume and mute
     welcome    MADOS_APPS first_run=running kde_welcome=absent: the MadOS
                first-run window opened at first login, KDE's Welcome Center not
     defaults   MADOS_APPS defaults=ok: in plasmashell's XDG_CONFIG_DIRS the MadOS
                defaults (look-and-feel, accent, kded) precede /etc/xdg; only
                Plasma's own ~/.config/kdedefaults may come first
     services   MADOS_APPS daemon/bootc/assistant=ok: MadOS's own services
                answer on the real system and session buses
     store      MADOS_APPS store=ok flathub=ok: the app store (Discover)
                started and Flathub is a system Flatpak remote (ADR-007)
     checkup    MADOS_APPS checkup=ok: the assistant answered "What's wrong
                with my computer?" with the health check; its finding ids are
                reported (checkup_findings=…) for humans, not judged
     quiet      MADOS_APPS dnd=ok night_light=ok: the assistant turned Do Not
                Disturb and Night Light on and off (confirmed) and Plasma's
                notification server and KWin applied each change at once;
                night_light=ok-nocolour when the virtual display can't change
                colours (still a pass: KWin took the setting)
     cleanup    MADOS_APPS cleanup=ok: "Free up space" works on the real system:
                mados-daemon sized old logs, crash reports and unused Flatpak
                runtimes under its sandbox (cleanup_found=… for humans), and the
                assistant emptied a trash holding a test file after confirming
                (ok-trash-skipped, still a pass, when the trash held other files)
     theme      MADOS_APPS theme=ok: Plasma applied the desktop look (ADR-012):
                the MadOS colour scheme in the user's look-and-feel defaults,
                the Ask button and lightning wallpaper in the layout, and no
                QML errors from the MadOS packages in plasmashell's log
     display    MADOS_APPS display=ok: screens through the assistant (ADR-013):
                a scale change reached KWin and went back on "go back", and a
                resolution change went back by itself when not kept
                (ok-one-mode, still a pass, when the screen has one mode)
     browser    MADOS_APPS browser_engine=ok browser_ask=ok (ADR-014): the
                browser's engine self-test loaded a page in WebKit's sandboxed
                web process and compiled the tracker blocker, and "search the
                web for …" through the assistant started the browser (D-Bus
                activation)
     open       MADOS_APPS app_open=ok file_open=ok (ADR-015): "open
                kwrite" through the assistant started it, and a test file
                found by name opened in an app; store_find and store_install
                (looking up and installing an app from Flathub) are shown
                but need the internet, so they can't fail
     askbar     MADOS_APPS ask_shortcut=meta+space, then Meta+Space pressed on
                the VM's keyboard (QMP send-key) opens the Ask bar: MADOS_ASK
                opened=ok (ADR-008); screenshot ask-bar.png, then Escape and
                display-settings.png (the Settings Display page)
  4. network    a non-loopback interface with an IPv4 address (guest agent)
  5. screenshot QMP screendump of the display (artifact for humans)
  6. reboot     clean reboot via the guest agent; a second MADOS_BOOT_OK
  7. shutdown   clean power-off; MADOS_SHUTDOWN marker and QEMU exit

Steps whose prerequisites are absent are reported as "skip", never "pass".
Results are written to <workdir>/report.json.

    vm_smoke.py --disk out/mados.qcow2 [--require-session] [--timeout SECS]
    vm_smoke.py --kernel K --initrd I --append A   (harness self-test)
"""
from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import vm  # noqa: E402

# Markers are matched as complete lines: the serial log is read while QEMU
# writes it, and a half-written line lost fields (CI run #15).
BOOT_RE = re.compile(r"MADOS_BOOT_OK ([^\r\n]*)\r?\n")
SESSION_RE = re.compile(r"MADOS_SESSION_(OK|NONE) ?([^\r\n]*)\r?\n")
APPS_RE = re.compile(r"MADOS_APPS(_NONE)? ([^\r\n]*)\r?\n")
ASK_RE = re.compile(r"MADOS_ASK(_NONE)? ([^\r\n]*)\r?\n")
APP_KEYS = ("terminal", "files", "browser", "firefox", "settings")
META_SPACE = [{"type": "qcode", "data": "meta_l"}, {"type": "qcode", "data": "spc"}]
ESCAPE = [{"type": "qcode", "data": "esc"}]


# CSI (colours, cursor), OSC (terminal titles, "ESC ] ... BEL|ESC \") and two-byte escapes.
ANSI_RE = re.compile(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)?|[@-Z\\-_])")
PROBLEM_RE = re.compile(
    r"FAILED|Failed to|Timed out|Dependency failed|[Ee]mergency mode|[Rr]escue mode|A start job is running|"
    r"Cannot open|Kernel panic|not found|\b[Ee]rror:"
)


def fields(s: str) -> dict[str, str]:
    return dict(kv.split("=", 1) for kv in s.split() if "=" in kv)


def boot_diagnostics(text: str, problems: int = 25, tail: int = 30) -> list[str]:
    """Readable excerpt of a serial log for a boot that never reported:
    lines that look like problems, then the last lines (ANSI codes removed)."""
    lines = [ANSI_RE.sub("", l).replace("\r", "").strip() for l in text.splitlines()]
    lines = [l[:200] for l in lines if l]
    found = [l for l in lines if PROBLEM_RE.search(l)][-problems:]
    return [f"problem: {l}" for l in found] + [f"last:    {l}" for l in lines[-tail:]]


def screenshot(cfg: vm.VmConfig, workdir: Path, name: str = "screen") -> Path:
    qmp = vm.Qmp(cfg.qmp_sock)
    shot = workdir / f"{name}.png"
    try:
        qmp.execute("screendump", filename=str(shot), format="png")
    except RuntimeError:
        shot = workdir / f"{name}.ppm"
        qmp.execute("screendump", filename=str(shot))
    return shot


def ask_bar(cfg: vm.VmConfig, workdir: Path, serial: "Serial", proc: subprocess.Popen, start: int,
            shortcut: str, timeout: float = 150.0) -> tuple[str, str]:
    """Presses Meta+Space on the VM's keyboard, as a person would, until the
    dev session check reports that the Ask bar opened (MADOS_ASK)."""
    deadline = time.monotonic() + timeout
    presses = 0
    m = None
    while m is None and time.monotonic() < deadline and proc.poll() is None:
        try:
            qmp = vm.Qmp(cfg.qmp_sock)
            try:
                qmp.execute("send-key", keys=META_SPACE)
            finally:
                qmp.close()
        except (OSError, TimeoutError, RuntimeError, ConnectionError) as e:
            return "fail", f"ask_shortcut={shortcut}; cannot press keys: {e}"
        presses += 1
        # A second press would close the bar again: wait long enough first.
        m = serial.wait_for(ASK_RE, 12, proc, start)
    if m is None:
        return "fail", f"ask_shortcut={shortcut} presses={presses}; no MADOS_ASK marker"
    res = fields(m.group(2))
    detail = f"ask_shortcut={shortcut} {m.group(2).strip()} presses={presses}"
    ok = not m.group(1) and res.get("opened") == "ok" and shortcut == "meta+space"
    if ok:
        time.sleep(2)  # let the bar draw
        try:
            detail += f"; screen: {screenshot(cfg, workdir, 'ask-bar')}"
            # Closing the bar shows what the session check left open.
            qmp = vm.Qmp(cfg.qmp_sock)
            try:
                qmp.execute("send-key", keys=ESCAPE)
            finally:
                qmp.close()
            time.sleep(3)
            detail += f"; {screenshot(cfg, workdir, 'display-settings').name}"
        except (OSError, TimeoutError, RuntimeError, ConnectionError) as e:
            detail += f"; no screenshot ({e})"
    return ("pass" if ok else "fail"), detail


class Serial:
    """Follows the serial log file written by QEMU."""

    def __init__(self, path: Path):
        self.path = path
        self.offset = 0
        self.text = ""

    def poll(self) -> str:
        if not self.path.exists():
            return ""
        with self.path.open("rb") as f:
            f.seek(self.offset)
            data = f.read()
        self.offset += len(data)
        new = data.decode("utf-8", errors="replace")
        self.text += new
        return new

    def wait_for(self, pattern: re.Pattern[str], timeout: float, proc: subprocess.Popen, start: int = 0) -> re.Match[str] | None:
        """Waits for `pattern` in output after character offset `start`."""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            self.poll()
            m = pattern.search(self.text, start)
            if m:
                return m
            if proc.poll() is not None:
                self.poll()
                return pattern.search(self.text, start)
            time.sleep(1)
        return None


class Report:
    def __init__(self) -> None:
        self.steps: list[dict] = []

    def add(self, name: str, status: str, detail: str = "") -> None:
        self.steps.append({"step": name, "status": status, "detail": detail})
        print(f"[{status.upper():4}] {name}: {detail}", flush=True)

    @property
    def failed(self) -> bool:
        return any(s["status"] == "fail" for s in self.steps)


def guest_agent(cfg: vm.VmConfig, timeout: float) -> vm.GuestAgent | None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            ga = vm.GuestAgent(cfg.qga_sock, timeout=5)
            if ga.sync(timeout=5):
                return ga
            ga.close()
        except (OSError, TimeoutError, ConnectionError):
            pass
        time.sleep(3)
    return None


def run(ns: argparse.Namespace) -> int:
    workdir = Path(ns.workdir)
    workdir.mkdir(parents=True, exist_ok=True)
    cfg = vm.VmConfig(
        workdir=workdir,
        disk=Path(ns.disk) if ns.disk else None,
        kernel=Path(ns.kernel) if ns.kernel else None,
        initrd=Path(ns.initrd) if ns.initrd else None,
        append=ns.append or "",
        memory_mb=ns.memory,
        cpus=ns.cpus,
        accel=ns.accel,
        audio="none",
    )
    if cfg.serial_log.exists():
        cfg.serial_log.unlink()
    cmd = vm.build_command(cfg)
    accel = "kvm" if "accel=kvm" in " ".join(cmd) else "tcg"
    timeout = ns.timeout or (900 if accel == "kvm" else 3600)
    print("qemu: " + " ".join(cmd), flush=True)
    report = Report()
    serial = Serial(cfg.serial_log)
    qemu_log = (workdir / "qemu.log").open("w")
    proc = subprocess.Popen(cmd, stdout=qemu_log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
    started = time.monotonic()
    try:
        # 1-2. boot + failed units
        m = serial.wait_for(BOOT_RE, timeout, proc)
        if not m:
            reason = f"QEMU exited with {proc.returncode}" if proc.poll() is not None else f"no marker within {timeout}s"
            if proc.poll() is None:
                try:
                    reason += f"; screen: {screenshot(cfg, workdir)}"
                except (OSError, TimeoutError, RuntimeError, ConnectionError) as e:
                    reason += f"; no screenshot ({e})"
            serial.poll()
            diag = boot_diagnostics(serial.text)
            report.add("boot", "fail", reason + "".join(f"\n         {l}" for l in diag))
            return finish(report, workdir, proc, serial)
        boot = fields(m.group(1))
        report.add("boot", "pass", f"{time.monotonic() - started:.0f}s, version={boot.get('version')} kernel={boot.get('kernel')}")
        failed_units = boot.get("failed", "unknown")
        # boot-report prints failed units' log lines just before MADOS_BOOT_OK.
        unit_logs = re.findall(r"MADOS_UNIT_LOG (.*)", serial.text[: m.end()])
        report.add("units", "pass" if failed_units == "none" else "fail",
                   f"state={boot.get('state')} failed={failed_units}"
                   + ("".join(f"\n         {l}" for l in unit_logs[:10]) if unit_logs else ""))
        selinux = boot.get("selinux")
        if selinux is None:
            report.add("selinux", "skip", "marker has no selinux field (older image)")
        else:
            # Denials are shown for diagnosis; they fail the test only through
            # their effects (failed units, missing session, ...).
            avcs = re.findall(r"MADOS_AVC (.*)", serial.text[: m.end()])
            report.add("selinux", "pass" if selinux == "enforcing" else "fail",
                       f"selinux={selinux} denials={len(avcs)}{'+' if len(avcs) >= 8 else ''}"
                       + "".join(f"\n         {a[:200]}" for a in avcs))
        # SELinux types of the account database (passwd, group, shadow, ...);
        # Anaconda installs left some as etc_t (CI runs #15, #19).
        labels = boot.get("labels")
        if labels is None or labels == "n/a":
            report.add("labels", "skip", "image predates the label check" if labels is None else "SELinux disabled")
        else:
            report.add("labels", "pass" if labels == "ok" else "fail", f"labels={labels}")
        # Automatic rollback (ADR-004): greenboot's health check passed and the
        # GRUB configuration counts boots (tests/smoke/rollback_test.py proves
        # the rollback itself).
        gb, grub = boot.get("greenboot"), boot.get("grub")
        if gb is None:
            report.add("health", "skip", "image predates the boot health check")
        else:
            report.add("health", "pass" if (gb, grub) == ("green", "ok") else "fail", f"greenboot={gb} grub={grub}")
        boot_end = m.end()

        # 3. graphical session
        m = serial.wait_for(SESSION_RE, ns.session_timeout, proc, boot_end)
        session_ok = bool(m and m.group(1) == "OK")
        user = fields(m.group(2)).get("user") if session_ok else None
        if session_ok and ns.expect_user and user is not None and user != ns.expect_user:
            # e.g. Plasma Setup's own "plasma-setup" wizard session instead of
            # the development user's desktop (CI runs #2-#5).
            report.add("session", "fail", f"{m.group(2)} (expected user={ns.expect_user})")
            session_ok = False
        elif session_ok:
            report.add("session", "pass", m.group(2))
        else:
            detail = m.group(2) if m else "no session marker"
            report.add("session", "fail" if ns.require_session else "skip", detail)

        # 5. screenshot — early, before the screen locker or DPMS blank it.
        if session_ok:
            time.sleep(ns.settle)
        try:
            report.add("screenshot", "pass", str(screenshot(cfg, workdir)))
        except (OSError, TimeoutError, RuntimeError, ConnectionError) as e:
            report.add("screenshot", "skip", str(e))


        # apps + audio (relayed from the dev-only session check)
        m = serial.wait_for(APPS_RE, ns.apps_timeout, proc, boot_end) if session_ok else None
        if m and not m.group(1):
            res = fields(m.group(2))
            # "running" = alive at the deadline but no D-Bus name: weaker, reported as such.
            bad = [k for k in APP_KEYS if res.get(k) not in ("ok", "running")]
            weak = [k for k in APP_KEYS if res.get(k) == "running"]
            detail = " ".join(f"{k}={res.get(k, 'absent')}" for k in APP_KEYS)
            if weak:
                detail += f" (no D-Bus name: {','.join(weak)})"
            report.add("apps", "fail" if bad else "pass", detail)
            audio = res.get("audio", "unknown")
            report.add("audio", {"ok": "pass", "unknown": "skip"}.get(audio, "fail"), f"audio={audio}")
            sound = res.get("sound")
            if sound is None:
                report.add("sound", "skip", "image predates the sound device check")
            else:
                report.add("sound", "pass" if sound == "ok" else "fail", f"sound={sound}")
            welcome = {k: res.get(k) for k in ("first_run", "kde_welcome")}
            if all(v is None for v in welcome.values()):
                report.add("welcome", "skip", "image predates the welcome check")
            else:
                ok = welcome == {"first_run": "running", "kde_welcome": "absent"}
                report.add("welcome", "pass" if ok else "fail", " ".join(f"{k}={v}" for k, v in welcome.items()))
            defaults = res.get("defaults")
            if defaults is None:
                report.add("defaults", "skip", "image predates the defaults check")
            else:
                report.add("defaults", "pass" if defaults == "ok" else "fail", f"defaults={defaults}")
            svc = {k: res.get(k) for k in ("daemon", "bootc", "assistant")}
            if all(v is None for v in svc.values()):
                report.add("services", "skip", "image predates the services check")
            else:
                ok = all(v == "ok" for v in svc.values())
                report.add("services", "pass" if ok else "fail", " ".join(f"{k}={v}" for k, v in svc.items()))
            store = {k: res.get(k) for k in ("store", "flathub")}
            if all(v is None for v in store.values()):
                report.add("store", "skip", "image predates the store check")
            else:
                # Like apps: "running" = started but no D-Bus name yet.
                ok = store["store"] in ("ok", "running") and store["flathub"] == "ok"
                report.add("store", "pass" if ok else "fail", " ".join(f"{k}={v}" for k, v in store.items()))
            checkup = res.get("checkup")
            if checkup is None:
                report.add("checkup", "skip", "image predates the health check page")
            else:
                findings = res.get("checkup_findings", "?")
                report.add("checkup", "pass" if checkup == "ok" else "fail", f"checkup={checkup} findings={findings}")
            quiet = {k: res.get(k) for k in ("dnd", "night_light")}
            if all(v is None for v in quiet.values()):
                report.add("quiet", "skip", "image predates the Do Not Disturb and Night Light check")
            else:
                ok = quiet["dnd"] == "ok" and quiet["night_light"] in ("ok", "ok-nocolour")
                report.add("quiet", "pass" if ok else "fail", " ".join(f"{k}={v}" for k, v in quiet.items()))
            cleanup = res.get("cleanup")
            if cleanup is None:
                report.add("cleanup", "skip", "image predates the Free up space check")
            else:
                found = res.get("cleanup_found", "?")
                report.add("cleanup", "pass" if cleanup in ("ok", "ok-trash-skipped") else "fail",
                           f"cleanup={cleanup} found={found}")
            theme = res.get("theme")
            if theme is None:
                report.add("theme", "skip", "image predates the theme check")
            else:
                report.add("theme", "pass" if theme == "ok" else "fail", f"theme={theme}")
            display = res.get("display")
            if display is None:
                report.add("display", "skip", "image predates the display check")
            else:
                found = res.get("display_found", "?")
                report.add("display", "pass" if display in ("ok", "ok-one-mode") else "fail",
                           f"display={display} found={found}")
            browser = {k: res.get(k) for k in ("browser_engine", "browser_ask")}
            if all(v is None for v in browser.values()):
                report.add("browser", "skip", "image predates the browser check")
            else:
                ok = all(v == "ok" for v in browser.values())
                report.add("browser", "pass" if ok else "fail", " ".join(f"{k}={v}" for k, v in browser.items()))
            opened = {k: res.get(k) for k in ("app_open", "file_open")}
            if all(v is None for v in opened.values()):
                report.add("open", "skip", "image predates the apps and files check")
            else:
                ok = all(v == "ok" for v in opened.values())
                opened.update({k: res.get(k) for k in ("store_find", "store_install")})
                report.add("open", "pass" if ok else "fail", " ".join(f"{k}={v}" for k, v in opened.items()))
            shortcut = res.get("ask_shortcut")
            if shortcut is None:
                report.add("askbar", "skip", "image predates the Ask bar check")
            else:
                report.add("askbar", *ask_bar(cfg, workdir, serial, proc, m.end(), shortcut))
        else:
            why = "no graphical session" if not session_ok else (m.group(2) if m else "no MADOS_APPS marker")
            report.add("apps", "fail" if ns.require_apps else "skip", why)
            report.add("audio", "skip", why)
            report.add("sound", "skip", why)
            report.add("welcome", "skip", why)
            report.add("defaults", "skip", why)
            report.add("services", "skip", why)
            report.add("store", "skip", why)
            report.add("theme", "skip", why)
            report.add("display", "skip", why)
            report.add("checkup", "skip", why)
            report.add("quiet", "skip", why)
            report.add("cleanup", "skip", why)
            report.add("browser", "skip", why)
            report.add("askbar", "skip", why)

        # 4. network via guest agent
        ga = guest_agent(cfg, ns.agent_timeout)
        if ga:
            ifaces = ga.execute("guest-network-get-interfaces")
            addrs = [
                f"{i['name']}={a['ip-address']}"
                for i in ifaces
                if i.get("name") != "lo"
                for a in i.get("ip-addresses", [])
                if a.get("ip-address-type") == "ipv4"
            ]
            report.add("network", "pass" if addrs else "fail", ", ".join(addrs) or "no IPv4 address")
        else:
            report.add("network", "skip", "guest agent not reachable")

        # 6. reboot
        if ns.reboot and ga:
            mark = len(serial.text)
            ga.execute("guest-shutdown", expect_reply=False, mode="reboot")
            ga.close()
            down = serial.wait_for(re.compile("MADOS_SHUTDOWN"), 300, proc, mark)
            m = serial.wait_for(BOOT_RE, timeout, proc, mark)
            if m:
                report.add("reboot", "pass", "shutdown marker seen" if down else "rebooted (no shutdown marker)")
            else:
                report.add("reboot", "fail", "no MADOS_BOOT_OK after reboot")
                return finish(report, workdir, proc, serial)
            ga = guest_agent(cfg, ns.agent_timeout)
        elif ns.reboot:
            report.add("reboot", "skip", "needs the guest agent")

        # 7. shutdown
        mark = len(serial.text)
        how = "guest-initiated"
        if proc.poll() is None:
            # The guest may power itself off between our checks; a vanished
            # socket then means "already down", not a harness error.
            try:
                if ga:
                    ga.execute("guest-shutdown", expect_reply=False, mode="powerdown")
                    how = "guest agent"
                else:
                    vm.Qmp(cfg.qmp_sock).execute("system_powerdown")
                    how = "ACPI power button"
            except (OSError, ConnectionError, RuntimeError, TimeoutError):
                pass
        try:
            proc.wait(timeout=ns.shutdown_timeout)
            serial.poll()
            clean = "MADOS_SHUTDOWN" in serial.text[mark:] or "MADOS_SHUTDOWN" in serial.text
            report.add("shutdown", "pass" if clean and proc.returncode == 0 else "fail",
                       f"via {how}; qemu exit={proc.returncode}; shutdown marker={'yes' if clean else 'no'}")
        except subprocess.TimeoutExpired:
            report.add("shutdown", "fail", f"VM still running {ns.shutdown_timeout}s after {how} request")
        return finish(report, workdir, proc, serial)
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        qemu_log.close()


def finish(report: Report, workdir: Path, proc: subprocess.Popen, serial: Serial) -> int:
    if proc.poll() is None:
        proc.kill()
        proc.wait()
    serial.poll()
    (workdir / "report.json").write_text(json.dumps({"steps": report.steps, "failed": report.failed}, indent=2) + "\n")
    print(f"smoke: {'FAILED' if report.failed else 'PASSED'} (report: {workdir / 'report.json'}, serial: {serial.path})")
    return 1 if report.failed else 0


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--disk", help="image to boot (default: newest out/*.qcow2)")
    ap.add_argument("--kernel")
    ap.add_argument("--initrd")
    ap.add_argument("--append")
    ap.add_argument("--workdir", default=str(vm.OUT / "smoke"))
    ap.add_argument("--accel", choices=["auto", "kvm", "tcg"], default="auto")
    ap.add_argument("--memory", type=int, default=4096)
    ap.add_argument("--cpus", type=int, default=4)
    ap.add_argument("--timeout", type=int, default=0, help="boot timeout (default 900s KVM / 3600s TCG)")
    ap.add_argument("--session-timeout", type=int, default=300)
    ap.add_argument("--agent-timeout", type=int, default=120)
    ap.add_argument("--shutdown-timeout", type=int, default=300)
    ap.add_argument("--require-session", action="store_true", help="fail if no graphical session")
    ap.add_argument("--expect-user", default="mados",
                    help="user the graphical session must belong to (dev disk user, scripts/build-disk.sh); '' = any")
    ap.add_argument("--require-apps", action="store_true", help="fail if the dev session check does not report")
    ap.add_argument("--settle", type=int, default=20, help="seconds to let the desktop draw before the screenshot")
    ap.add_argument("--apps-timeout", type=int, default=600)
    ap.add_argument("--no-reboot", dest="reboot", action="store_false")
    ns = ap.parse_args(argv)
    if not ns.disk and not ns.kernel:
        newest = vm.latest("*.qcow2")
        if not newest:
            print("smoke: no image; run `make disk` first or pass --disk", file=sys.stderr)
            return 2
        ns.disk = str(newest)
    return run(ns)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

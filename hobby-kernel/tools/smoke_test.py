#!/usr/bin/env python3
"""Boot the kernel in QEMU and drive the shell with real key presses.

    python3 tools/smoke_test.py --qemu qemu-system-i386 --kernel build/kernel.elf
    python3 tools/smoke_test.py --qemu qemu-system-i386 --iso build/hobby-kernel.iso

QEMU runs headless. The serial port goes to a log file; keys are typed via
the QEMU monitor's `sendkey`, so they arrive as PS/2 scancodes on IRQ 1.
Each step waits for the expected text on the serial log. A screenshot of
the VGA text screen is saved as PNG (--screenshot). Exit status 0 = pass.
"""
from __future__ import annotations

import argparse
import os
import re
import socket
import struct
import subprocess
import sys
import tempfile
import time
import zlib
from pathlib import Path

KEY_NAMES = {" ": "spc", "\n": "ret", "-": "minus", ".": "dot", "/": "slash", "&": "shift-7", ">": "shift-dot"}


def key_for(ch: str) -> str:
    if ch in KEY_NAMES:
        return KEY_NAMES[ch]
    if ch.isupper():
        return "shift-" + ch.lower()
    if ch.isalnum():
        return ch
    raise ValueError(f"no key mapping for {ch!r}")


class Monitor:
    def __init__(self, path: str) -> None:
        deadline = time.time() + 10
        while True:
            try:
                self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                self.sock.connect(path)
                break
            except OSError:
                if time.time() > deadline:
                    raise
                time.sleep(0.1)
        self.sock.settimeout(5)
        self._read_until(b"(qemu)")

    def _read_until(self, marker: bytes) -> bytes:
        data = b""
        while marker not in data:
            chunk = self.sock.recv(4096)
            if not chunk:
                break
            data += chunk
        return data

    def command(self, cmd: str) -> str:
        self.sock.sendall(cmd.encode() + b"\n")
        return self._read_until(b"(qemu)").decode(errors="replace")

    def type(self, text: str) -> None:
        for ch in text:
            self.command(f"sendkey {key_for(ch)}")
            time.sleep(0.03)


def ppm_to_png(ppm: bytes, out: Path) -> None:
    """Convert a binary P6 PPM (what `screendump` writes) to PNG, stdlib only."""
    parts = re.match(rb"P6\s+(\d+)\s+(\d+)\s+(\d+)\s", ppm)
    if not parts:
        raise ValueError("not a P6 PPM")
    width, height = int(parts.group(1)), int(parts.group(2))
    pixels = ppm[parts.end():]
    raw = b"".join(b"\x00" + pixels[y * width * 3:(y + 1) * width * 3] for y in range(height))

    def chunk(kind: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")
    out.write_bytes(png)


class Session:
    """One QEMU boot with a serial log, a monitor socket and step checks."""

    def __init__(self, args: argparse.Namespace, label: str, failures: list[str], disk: Path | None = None) -> None:
        self.args = args
        self.disk = disk
        self.label = label
        self.failures = failures
        self.work = Path(tempfile.mkdtemp(prefix="kernel-smoke-"))
        self.log_path = self.work / "serial.log"
        self.mon_path = str(self.work / "monitor.sock")
        self.mon: Monitor | None = None

    def __enter__(self) -> "Session":
        if self.args.kernel:
            boot = ["-kernel", self.args.kernel]
            if self.args.initrd:
                boot += ["-initrd", self.args.initrd]
        else:
            boot = ["-cdrom", self.args.iso]
        if self.disk:
            boot += ["-drive", f"file={self.disk},format=raw,if=ide,index=0"]
        cmd = [self.args.qemu, *boot, "-m", "128M", "-display", "none", "-no-reboot",
               "-serial", f"file:{self.log_path}", "-monitor", f"unix:{self.mon_path},server,nowait"]
        print(f"== {self.label}\n+", " ".join(cmd))
        self.started = time.time()
        self.qemu = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        return self

    def __exit__(self, *exc: object) -> None:
        if self.qemu.poll() is None:
            self.qemu.kill()
        self.qemu.wait()
        print(f"---- serial log ({self.label}) ----")
        print(self.serial().replace("\r", ""))
        if os.environ.get("KEEP_SMOKE_DIR") is None:
            for f in self.work.iterdir():
                f.unlink()
            self.work.rmdir()

    def serial(self) -> str:
        try:
            return self.log_path.read_text(errors="replace")
        except FileNotFoundError:
            return ""

    def wait_for(self, pattern: str, start: int) -> bool:
        deadline = time.time() + self.args.timeout
        while time.time() < deadline:
            if re.search(pattern, self.serial()[start:]):
                return True
            if self.qemu.poll() is not None:
                return False
            time.sleep(0.1)
        return False

    def step(self, name: str, keys: str | None, pattern: str, from_start: bool = False) -> bool:
        start = 0 if from_start else len(self.serial())
        if keys is not None:
            if self.mon is None:
                self.mon = Monitor(self.mon_path)
            self.mon.type(keys)
        if self.wait_for(pattern, start):
            print(f"PASS {name}")
            return True
        print(f"FAIL {name}: expected /{pattern}/")
        self.failures.append(name)
        return False

    def command(self, keys: str, prompt: str = r"hobby-kernel> ") -> str:
        """Types a command and returns its output, up to the next prompt."""
        start = len(self.serial())
        assert self.mon is not None
        self.mon.type(keys)
        if not self.wait_for(prompt, start + len(keys)):
            return ""
        return self.serial()[start:]

    def check(self, name: str, ok: bool, detail: str = "") -> None:
        if ok and "\n" in detail:
            detail = ""  # multi-line output is only worth showing on failure
        print(f"{'PASS' if ok else 'FAIL'} {name}{': ' + detail if detail else ''}")
        if not ok:
            self.failures.append(name)

    def boot(self, monitor: bool = True) -> bool:
        """Boots to the user shell; with monitor=True, exits it to the kernel monitor."""
        if not self.step("boot reaches BOOT_OK", None, r"(?m)^BOOT_OK\r?$"):
            return False
        self.mon = Monitor(self.mon_path)
        if not self.step("user shell starts at boot", None, r"user shell \(pid \d+\)[\s\S]*sh\$ ", from_start=True):
            return False
        if not monitor:
            return True
        return self.step("exit to the kernel monitor", "exit\n", r"Kernel monitor\.[\s\S]*hobby-kernel> ")


def frames_free(text: str) -> int | None:
    m = re.search(r"\((\d+)/\d+ frames free\)", text)
    return int(m.group(1)) if m else None


def heap_used(text: str) -> int | None:
    m = re.search(r"(\d+) bytes used", text)
    return int(m.group(1)) if m else None


def filesystem_steps(vm: Session) -> None:
    """Phase 10: initial ramdisk, ELF loading from /bin, file system calls, argv."""
    vm.step("initial ramdisk found at boot", None, r"Initial ramdisk: \d+ KiB, \d+ files and directories",
            from_start=True)
    vm.step("built-in ls", "ls /\n", r"<dir>  bin/\r?\n\s+<dir>  etc/")
    vm.step("built-in cat", "cat /etc/motd\n", r"Welcome to hobby-kernel!")
    vm.step("C program reads a file with open/read (cat)", "run cat /etc/motd\n",
            r"Welcome to hobby-kernel![\s\S]*run echo hello world\.\r?\n\[process \d+ \(cat\) exited with code 0\]")
    vm.step("C program lists a directory with readdir (ls)", "run ls /bin\n",
            r"badptr\r?\ncat\r?\ncounter\r?\ncp\r?\necho\r?\nhello\r?\nkill\r?\nls\r?\nmkdir\r?\npriv\r?\nps\r?\n"
            r"rm\r?\nsh\r?\nspin\r?\n"
            r"\[process \d+ \(ls\) exited with code 0\]")
    vm.step("argc/argv reach main (echo)", "run echo hello from argv\n",
            r"(?m)^hello from argv\r?\n\[process \d+ \(echo\) exited with code 3\]")
    vm.step("open() of a missing file fails cleanly", "run cat /nope\n",
            r"cat: /nope: no such file or directory\r?\n\[process \d+ \(cat\) exited with code 1\]")
    vm.step("open() of a directory fails", "run cat /bin\n", r"cat: /bin: is a directory")
    vm.step("readdir() of a file fails", "run ls /etc/motd\n", r"ls: /etc/motd: not a directory")
    vm.step("unknown program", "run nosuch\n", r"run: /bin/nosuch: no such program")
    vm.step("ELF loader rejects a non-executable", "run /etc/motd\n", r"run: /etc/motd: exec format error")
    first = frames_free(vm.command("mem\n"))
    vm.command("run cat /etc/motd\n")
    second = frames_free(vm.command("mem\n"))
    vm.check("C program memory is freed after exit (no frame leak)", first is not None and first == second,
             f"frames free {first} -> {second}")


def user_shell_steps(vm: Session) -> None:
    """Phase 11: /bin/sh in ring 3 with spawn, wait, getchar, kill, procinfo."""
    sh = r"sh\$ "
    m = re.search(r"user shell \(pid (\d+)\)", vm.serial())
    sh_pid = m.group(1) if m else "?"
    vm.step("built-in help", "help\n", r"Built-in commands:[\s\S]*" + sh)
    vm.step("runs /bin/echo with arguments", "echo hi there\n",
            r"(?m)^hi there\r?\n\[process \d+ \(echo\) exited with code 2\]\r?\n" + sh)
    vm.step("runs /bin/ls", "ls /bin\n", r"ps\r?\nrm\r?\nsh\r?\nspin\r?\n\[process \d+ \(ls\) exited with code 0\]")
    vm.step("unknown program", "nosuch\n", r"sh: nosuch: no such file or directory")
    vm.step("spawn() rejects a non-executable", "/etc/motd\n", r"sh: /etc/motd: exec format error")

    out = vm.command("ps\n", sh)
    vm.check("ps shows the shell and its child with parent pids",
             bool(re.search(rf"\s{sh_pid}\s+-\s+\w+\s+user\s+\d+\s+sh", out))
             and bool(re.search(rf"\s\d+\s+{sh_pid}\s+running\s+user\s+\d+\s+ps", out)), out.strip())

    out = vm.command("counter &\n", sh)
    cm = re.search(r"\[(\d+)\] counter", out)
    vm.check("background job starts", cm is not None, out.strip())
    if cm:
        cpid = cm.group(1)
        start = len(vm.serial())
        vm.check("background job finishes while the shell waits for input",
                 vm.wait_for(rf"\[process {cpid} \(counter\) exited with code 0\]", start))
        out = vm.command("ps\n", sh)
        vm.check("finished job is a zombie until the shell collects it",
                 bool(re.search(rf"\s{cpid}\s+{sh_pid}\s+zombie\s+user\s+\d+\s+counter", out)), out.strip())
        vm.check("the shell collects it before the next prompt",
                 bool(re.search(rf"\[{cpid}\] done \(exit code 0\)\r?\n{sh}", out)), out.strip())
        out = vm.command("ps\n", sh)
        vm.check("collected zombie is gone", "counter" not in out and "zombie" not in out, out.strip())

    out = vm.command("spin &\n", sh)
    sm = re.search(r"\[(\d+)\] spin", out)
    vm.check("background spin starts", sm is not None, out.strip())
    if sm:
        spid = sm.group(1)
        vm.step("/bin/kill stops it; the shell collects exit code -1", f"kill {spid}\n",
                rf"\[process {spid} \(spin\) killed\][\s\S]*\[{spid}\] done \(exit code -1\)\r?\n{sh}")
    vm.step("kill refuses kernel tasks", "kill 1\n", r"kill: 1: operation not permitted")

    start = len(vm.serial())
    assert vm.mon is not None
    vm.mon.type("spin\n")
    time.sleep(0.7)
    vm.mon.command("sendkey ctrl-c")
    vm.check("Ctrl+C stops the foreground program; the shell survives",
             vm.wait_for(r"\^C\r?\n\[process \d+ \(spin\) killed\]\r?\n" + sh, start))
    start = len(vm.serial())
    vm.mon.command("sendkey ctrl-c")
    vm.check("Ctrl+C at the prompt only cancels the line",
             vm.wait_for(r"\^C\r?\n" + sh, start) and "killed" not in vm.serial()[start:])
    vm.step("exit code reaches the kernel", "exit 7\n",
            rf"\[process {sh_pid} \(sh\) exited with code 7\][\s\S]*Kernel monitor\.[\s\S]*hobby-kernel> ")

    frames_before = frames_free(vm.command("mem\n"))
    heap_before = heap_used(vm.command("heap\n"))
    vm.command("run sh\n", sh)
    vm.command("echo again\n", sh)
    out = vm.command("spin &\n", sh)
    sm = re.search(r"\[(\d+)\] spin", out)
    if sm:
        vm.command(f"kill {sm.group(1)}\n", sh)
    vm.command("exit\n")
    time.sleep(0.3)
    frames_after = frames_free(vm.command("mem\n"))
    heap_after = heap_used(vm.command("heap\n"))
    vm.check("a whole shell session leaks nothing",
             frames_before is not None and frames_before == frames_after and heap_before == heap_after,
             f"frames {frames_before} -> {frames_after}, heap {heap_before} -> {heap_after} bytes")


def disk_steps(vm: Session) -> None:
    """Phase 12: ATA disk, hkfs at /disk, file writes, redirection."""
    sh = r"sh\$ "
    ok = r"exited with code 0\]\r?\n" + sh
    vm.step("disk detected and mounted at boot", None,
            r'ATA disk "[^"]*", 4096 KiB, hkfs mounted at /disk \(\d+ of \d+ KiB free\)', from_start=True)
    vm.step("/ lists the mount point", "ls /\n", r"bin/\r?\netc/\r?\ndisk/\r?\n\[process")
    vm.step("mkdir on the disk", "mkdir /disk/notes\n", r"\(mkdir\) " + ok)
    vm.command("echo hello disk > /disk/notes/a.txt\n", sh)
    vm.step("> writes a file", "cat /disk/notes/a.txt\n", r"(?m)^hello disk\r?\n\[process \d+ \(cat\) " + ok)
    vm.command("echo second line >> /disk/notes/a.txt\n", sh)
    vm.step(">> appends", "cat /disk/notes/a.txt\n", r"(?m)^hello disk\r?\nsecond line\r?\n\[process")
    vm.command("ls /bin > /disk/bin.txt\n", sh)
    vm.step("program output redirected to a file", "cat /disk/bin.txt\n",
            r"(?m)^badptr\r?\ncat\r?\ncounter\r?\ncp\r?\n[\s\S]*spin\r?\n\[process \d+ \(cat\) " + ok)
    vm.step("cp a program to the disk", "cp /bin/hello /disk/hello\n", r"\(cp\) " + ok)
    vm.step("run a program from the disk", "/disk/hello\n",
            r"Hello from user mode \(ring 3\)! My pid is \d+\r?\n\[process \d+ \(hello\) " + ok)
    vm.step("cp a file that needs the indirect block", "cp /bin/sh /disk/sh2\n", r"\(cp\) " + ok)
    vm.step("the copied shell runs", "/disk/sh2\n", r"user shell \(pid \d+\)[\s\S]*" + sh)
    vm.step("and exits with its code", "exit 3\n", r"\(sh2\) exited with code 3\]\r?\n" + sh)
    vm.step("ramdisk is read-only", "echo x > /etc/motd\n", r"sh: /etc/motd: read-only file system")
    vm.step("mkdir of an existing name", "mkdir /disk/notes\n", r"mkdir: /disk/notes: file exists")
    vm.step("rm of a non-empty directory", "rm /disk/notes\n", r"rm: /disk/notes: directory not empty")
    vm.step("cat of a missing file", "cat /disk/nope\n", r"cat: /disk/nope: no such file or directory")
    vm.step("rm a file", "rm /disk/notes/a.txt\n", r"\(rm\) " + ok)
    vm.step("rm an empty directory", "rm /disk/notes\n", r"\(rm\) " + ok)
    vm.step("ls /disk", "ls /disk\n", r"(?m)^bin\.txt\r?\nhello\r?\nsh2\r?\n\[process")
    vm.step("leave the shell", "exit\n", r"Kernel monitor\.[\s\S]*hobby-kernel> ")


def persistence_steps(vm: Session) -> None:
    """Phase 12: the files written in the previous boot are still there."""
    sh = r"sh\$ "
    vm.step("files survive a reboot (ls)", "ls /disk\n", r"(?m)^bin\.txt\r?\nhello\r?\nsh2\r?\n\[process")
    vm.step("files survive a reboot (cat)", "cat /disk/bin.txt\n", r"(?m)^badptr\r?\ncat\r?\n")
    vm.step("programs on the disk still run", "/disk/hello\n", r"Hello from user mode \(ring 3\)!")
    vm.command("exit\n")


def check_disk_on_host(image: Path, bin_dir: Path, failures: list[str]) -> None:
    """The second hkfs implementation checks what the kernel wrote."""
    tool = Path(__file__).with_name("hkfs.py")

    def check(name: str, ok: bool, detail: str = "") -> None:
        print(f"{'PASS' if ok else 'FAIL'} {name}{': ' + detail if detail else ''}")
        if not ok:
            failures.append(name)

    r = subprocess.run([sys.executable, str(tool), "fsck", str(image)], capture_output=True, text=True)
    check("host fsck of the disk the kernel wrote", r.returncode == 0, r.stdout.strip().splitlines()[-1])
    for disk_name, original in (("/hello", "hello"), ("/sh2", "sh")):
        r = subprocess.run([sys.executable, str(tool), "cat", str(image), disk_name], capture_output=True)
        expected = (bin_dir / original).read_bytes()
        check(f"{disk_name} on disk is byte-identical to /bin/{original}", r.stdout == expected,
              f"{len(r.stdout)} vs {len(expected)} bytes")
    r = subprocess.run([sys.executable, str(tool), "cat", str(image), "/bin.txt"], capture_output=True, text=True)
    listing = sorted(p.name for p in bin_dir.iterdir())
    check("/bin.txt holds the ls /bin output", r.stdout.split() == listing)


def process_steps(vm: Session) -> None:
    """Phase 8-9: scheduler, kernel threads, user processes, system calls."""
    heap_before = heap_used(vm.command("heap\n"))

    out = vm.command("ps\n")
    vm.check("ps lists shell and idle", bool(re.search(r"0\s+running\s+kernel\s+\d+\s+shell", out))
             and bool(re.search(r"\s1\s+\w+\s+kernel\s+\d+\s+idle", out)), out.strip())

    vm.step("kernel thread runs while the shell stays responsive", "spawn ticker\necho shell still works\n",
            r"started kernel thread \d+ \(ticker\)[\s\S]*shell still works[\s\S]*ticker: done")

    vm.step("user program runs in ring 3 and exits", "run hello\n",
            r"Hello from user mode \(ring 3\)! My pid is \d+\r?\n\[process \d+ \(hello\) exited with code 0\]")

    first = frames_free(vm.command("mem\n"))
    vm.command("run hello\n")
    second = frames_free(vm.command("mem\n"))
    vm.check("process memory is freed after exit (no frame leak)", first is not None and first == second,
             f"frames free {first} -> {second}")

    vm.step("write() and open() refuse kernel pointers", "run badptr\n",
            r"write\(\) with a kernel pointer was refused \(EFAULT\)[\s\S]*"
            r"open\(\) with a kernel pointer was refused \(EFAULT\)")
    vm.step("ring-3 write to kernel memory kills only the process", None,
            r"\(badptr\) killed: Page fault at 0x00100000 \(protection violation, write\)", from_start=True)
    vm.step("privileged instruction in ring 3 kills only the process", "run priv\n",
            r"\(priv\) killed: General protection fault")

    vm.step("two background processes run concurrently", "run counter &\nrun counter &\n",
            r"counter (\d): 1[\s\S]*counter (?!\1)\d: 1[\s\S]*counter \d: 5[\s\S]*exited with code 0"
            r"[\s\S]*exited with code 0")

    out = vm.command("run spin &\n")
    m = re.search(r"started process (\d+) \(spin\)", out)
    vm.check("background spin starts", m is not None, out.strip())
    if m:
        pid = m.group(1)
        time.sleep(1.0)
        out = vm.command("ps\n")
        sm = re.search(rf"\s{pid}\s+(running|ready)\s+user\s+(\d+)\s+spin", out)
        vm.check("ring-3 busy loop is preempted (shell answers, spin got CPU time)",
                 sm is not None and int(sm.group(2)) > 0, out.strip())
        vm.step("kill PID", f"kill {pid}\n", rf"\[process {pid} \(spin\) killed\]")
        out = vm.command("ps\n")
        vm.check("killed process is gone from ps", "spin" not in out, out.strip())

    start = len(vm.serial())
    assert vm.mon is not None
    vm.mon.type("run spin\n")
    time.sleep(0.7)
    vm.mon.command("sendkey ctrl-c")
    vm.check("Ctrl+C stops a foreground program",
             vm.wait_for(r"\^C\r?\n\[process \d+ \(spin\) killed\][\s\S]*hobby-kernel> ", start))

    time.sleep(0.3)
    after = heap_used(vm.command("heap\n"))
    vm.check("finished tasks are reaped (heap back to its starting use)",
             heap_before is not None and heap_before == after, f"{heap_before} -> {after} bytes used")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--qemu", default="qemu-system-i386")
    src = ap.add_mutually_exclusive_group(required=True)
    src.add_argument("--kernel", help="boot the ELF with QEMU's Multiboot1 loader")
    src.add_argument("--iso", help="boot a GRUB ISO (Multiboot2)")
    ap.add_argument("--initrd", help="initial ramdisk for --kernel (the ISO carries its own)")
    ap.add_argument("--screenshot", type=Path, help="save the VGA screen as PNG here")
    ap.add_argument("--timeout", type=float, default=30)
    args = ap.parse_args()
    failures: list[str] = []

    with Session(args, "shell session", failures) as vm:
        if vm.boot():
            vm.step("echo (keyboard IRQ, Shift)", "echo Hello World\n", r"(?m)^Hello World\r?$")
            vm.step("unknown command", "frobnicate\n", r"frobnicate: command not found")
            vm.step("mem (PMM)", "mem\n", r"Physical memory: \d+ KiB usable")
            vm.step("memtest (heap + paging)", "memtest\n", r"memtest: OK")
            vm.step("heap stats", "heap\n", r"Heap: \d+ KiB mapped, \d+ bytes used")
            time.sleep(0.5)
            start = len(vm.serial())
            vm.step("uptime (PIT IRQ)", "uptime\n", r"Up [1-9]\d*\.\d\d s|Up 0\.(?!00)\d\d s")
            elapsed = time.time() - vm.started
            m = re.search(r"Up (\d+)\.(\d\d) s", vm.serial()[start:])
            if m:
                uptime = int(m.group(1)) + int(m.group(2)) / 100
                # The kernel booted after QEMU started, so uptime <= wall time.
                if 0.5 * elapsed - 1 <= uptime <= elapsed + 1:
                    print(f"PASS timer rate (uptime {uptime:.2f} s, wall clock {elapsed:.2f} s)")
                else:
                    print(f"FAIL timer rate: uptime {uptime:.2f} s vs wall clock {elapsed:.2f} s")
                    failures.append("timer rate")
            if args.screenshot and vm.mon:
                ppm = vm.work / "screen.ppm"
                vm.mon.command(f"screendump {ppm}")
                time.sleep(0.5)
                ppm_to_png(ppm.read_bytes(), args.screenshot)
                print(f"saved screenshot to {args.screenshot}")
            vm.step("crash null (page fault handler)", "crash null\n",
                    r"Page fault at address 0x00000000[\s\S]*KERNEL PANIC: unhandled page fault")

    with Session(args, "exception session", failures) as vm:
        if vm.boot():
            vm.step("crash div (CPU exception handler)", "crash div\n",
                    r"CPU exception 0: Divide error[\s\S]*eip=[0-9a-f]{8}[\s\S]*KERNEL PANIC: unhandled CPU exception")

    with Session(args, "process session", failures) as vm:
        if vm.boot():
            process_steps(vm)

    with Session(args, "filesystem session", failures) as vm:
        if vm.boot():
            filesystem_steps(vm)

    with Session(args, "user shell session", failures) as vm:
        if vm.boot(monitor=False):
            user_shell_steps(vm)

    disk_dir = Path(tempfile.mkdtemp(prefix="kernel-disk-"))
    disk = disk_dir / "disk.img"
    subprocess.run([sys.executable, str(Path(__file__).with_name("hkfs.py")), "mkfs", str(disk), "4096"],
                   check=True, capture_output=True)
    with Session(args, "disk session", failures, disk) as vm:
        if vm.boot(monitor=False):
            disk_steps(vm)
    with Session(args, "persistence session", failures, disk) as vm:
        if vm.boot(monitor=False):
            persistence_steps(vm)
    if args.kernel and args.initrd:
        check_disk_on_host(disk, Path(args.initrd).parent / "initrd" / "bin", failures)
    if os.environ.get("KEEP_SMOKE_DIR") is None:
        disk.unlink()
        disk_dir.rmdir()
    else:
        print(f"disk image kept at {disk}")

    print("smoke test:", "FAILED " + ", ".join(failures) if failures else "all steps passed")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""End-to-end installer ISO test (install, then boot the result).

1. Extracts the installer kernel/initrd and the volume label from the ISO
   (the ISO itself is not modified).
2. Unattended (default): builds a tiny disk image labelled OEMDRV that
   contains a kickstart. Anaconda loads `ks.cfg` from an OEMDRV volume
   automatically; real users never have one attached, so the shipped ISO
   has no auto-install path.
   Interactive (--interactive): no kickstart, so Anaconda applies the ISO's
   own interactive-defaults.ks, as for a real user; tests/smoke/anaconda_tui.py
   then answers the text UI over the serial console (whole disk, user
   `mados` as administrator, root locked) and begins the installation.
3. Boots the installer in QEMU (UEFI) against a scratch target disk in the
   work directory and waits for the installation to finish.
4. Boots the installed disk with tests/smoke/vm_smoke.py.

Only files under the work directory are written. Requires xorriso,
mkfs.vfat (dosfstools) and mcopy (mtools) in addition to QEMU/OVMF.

    iso_install.py [--interactive] [--iso out/x.iso] [--payload REF] [--target-ref REF]
"""
from __future__ import annotations

import argparse
import re
import secrets
import shutil
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "tests" / "smoke"))
import anaconda_tui  # noqa: E402
import vm  # noqa: E402

KICKSTART = """\
# Unattended install for automated testing ONLY (tests/smoke/iso_install.py).
text
lang en_US.UTF-8
keyboard us
timezone UTC --utc
ignoredisk --only-use=vda
zerombr
clearpart --all --initlabel --disklabel=gpt --drives=vda
reqpart --add-boot
part / --grow --fstype=xfs --ondisk=vda
rootpw --lock
user --name=mados --groups=wheel --lock
# A text-mode install otherwise sets the installed system's default target
# to multi-user (text console; CI run #12).
xconfig --startxonboot
bootc --source-imgref containers-storage:{payload} --target-imgref {target}
poweroff
"""


def need(tool: str) -> str:
    path = shutil.which(tool)
    if not path:
        raise SystemExit(f"iso_install: '{tool}' is required")
    return path


def iso_label(iso: Path) -> str:
    out = subprocess.run([need("xorriso"), "-indev", str(iso), "-pvd_info"], capture_output=True, text=True)
    m = re.search(r"^Volume Id\s*:\s*(\S+)", out.stdout + out.stderr, re.M)
    if not m:
        raise SystemExit("iso_install: cannot read the ISO volume label")
    return m.group(1)


def extract(iso: Path, inside: str, dest: Path) -> Path:
    subprocess.run(
        [need("xorriso"), "-osirrox", "on", "-indev", str(iso), "-extract", inside, str(dest)],
        check=True,
        capture_output=True,
    )
    return dest


def oemdrv_image(work: Path, kickstart: str) -> Path:
    img = work / "oemdrv.img"
    ks = work / "ks.cfg"
    ks.write_text(kickstart)
    img.unlink(missing_ok=True)
    # A 16 MiB image FILE in the work directory; never a block device.
    with img.open("wb") as f:
        f.truncate(16 * 1024 * 1024)
    subprocess.run([need("mkfs.vfat"), "-n", "OEMDRV", str(img)], check=True, capture_output=True)
    subprocess.run([need("mcopy"), "-i", str(img), str(ks), "::ks.cfg"], check=True)
    return img


def answer_ui(cfg: vm.VmConfig, proc: subprocess.Popen, timeout: int) -> str | None:
    """Drives the installer's text UI to the end; returns an error or None."""
    # A fresh password per run, never stored: the dev image logs `mados` in
    # automatically, and the disk is discarded after the test.
    driver = anaconda_tui.Driver(user="mados", password=secrets.token_urlsafe(18) + "-Aa1")
    console = None
    try:
        console = anaconda_tui.Console(cfg.serial_sock)
        anaconda_tui.drive(console, driver, start_timeout=900, install_timeout=timeout)
        return None
    except (anaconda_tui.UiError, TimeoutError, ConnectionError, OSError) as e:
        if proc.poll() is not None:
            return f"QEMU exited ({proc.returncode}) during the interactive install"
        screen = anaconda_tui.last_screen(console.pending) if console else ""
        return f"interactive install: {e}" + "".join(f"\n         {l}" for l in screen.splitlines()[-25:])
    finally:
        if console:
            console.close()


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--iso", help="installer ISO (default: newest out/*.iso)")
    ap.add_argument("--payload", help="image reference inside the ISO (default: out/image-ref)")
    ap.add_argument("--target-ref", default="ghcr.io/madgenius9/mados:dev")
    ap.add_argument("--interactive", action="store_true",
                    help="no kickstart: answer the installer's text UI like a user would")
    ap.add_argument("--workdir", help="default: out/iso-install (out/iso-install-interactive)")
    ap.add_argument("--install-timeout", type=int, default=3600)
    ns = ap.parse_args(argv)

    iso = Path(ns.iso) if ns.iso else vm.latest("*.iso")
    if not iso or not iso.exists():
        print("iso_install: no ISO; run `make iso` first", file=sys.stderr)
        return 2
    payload = ns.payload or (vm.OUT / "image-ref").read_text().strip()
    work = Path(ns.workdir or vm.OUT / ("iso-install-interactive" if ns.interactive else "iso-install"))
    if work.exists():
        shutil.rmtree(work)
    work.mkdir(parents=True)

    label = iso_label(iso)
    kernel = extract(iso, "/images/pxeboot/vmlinuz", work / "vmlinuz")
    initrd = extract(iso, "/images/pxeboot/initrd.img", work / "initrd.img")
    if ns.interactive:
        # The ISO's interactive-defaults.ks names the payload; the UI does the rest.
        extra = ["-no-reboot"]
    else:
        oemdrv = oemdrv_image(work, KICKSTART.format(payload=payload, target=ns.target_ref))
        extra = ["-drive", f"file={oemdrv},if=virtio,format=raw,readonly=on"]
    mode = "interactive" if ns.interactive else "unattended"
    print(f"iso_install: ISO {iso.name} label={label} payload={payload} mode={mode}", flush=True)

    cfg = vm.VmConfig(
        workdir=work,
        iso=iso,
        kernel=kernel,
        initrd=initrd,
        # Same as the ISO's boot entry, plus a serial console for the log.
        # inst.notmux (interactive test): Anaconda's text UI straight on the
        # console, without tmux redrawing the screen (CI run #31).
        append=f"inst.stage2=hd:LABEL={label} inst.text console=tty0 console=ttyS0,115200n8 enforcing=0"
        + (" inst.notmux" if ns.interactive else ""),
        memory_mb=4096,
        cpus=4,
        audio="none",
        fresh=True,
        persist=True,
        serial_socket=ns.interactive,
        extra=extra,
    )
    cmd = vm.build_command(cfg)
    print("qemu: " + " ".join(cmd), flush=True)
    started = time.monotonic()
    with (work / "qemu.log").open("w") as log:
        proc = subprocess.Popen(cmd, stdout=log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
        if ns.interactive:
            error = answer_ui(cfg, proc, ns.install_timeout)
            if error:
                proc.kill()
                proc.wait()
                print(f"[FAIL] install: {error} (see {cfg.serial_log})")
                return 1
        try:
            rc = proc.wait(timeout=ns.install_timeout)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
            print(f"[FAIL] install: not finished after {ns.install_timeout}s (see {cfg.serial_log})")
            return 1
    serial = cfg.serial_log.read_text(errors="replace") if cfg.serial_log.exists() else ""
    # Only errors up to the end of the installation count: when the
    # interactive installer quits it is stopped for the reboot and prints a
    # harmless "Exception ignored in atexit callback ... SystemExit: 1"
    # traceback (CI run #34).
    serial = serial.split("Installation complete. Press ENTER to quit")[0]
    failed = re.search(r"(Traceback|An unknown error has occur|kickstart.*error|The following error occurred)", serial, re.I)
    if rc != 0 or failed:
        detail = failed.group(0) if failed else f"qemu exit {rc}"
        print(f"[FAIL] install: {detail} (see {cfg.serial_log})")
        return 1
    print(f"[PASS] install: {mode} install finished in {time.monotonic() - started:.0f}s")

    # Boot the installed system and run the regular smoke test against it.
    import vm_smoke  # noqa: E402

    target = work / "install-target.qcow2"
    return vm_smoke.main(["--disk", str(target), "--workdir", str(work / "boot"), "--require-session"])


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

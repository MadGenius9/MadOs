#!/usr/bin/env python3
"""MadOS automatic-rollback VM test (ADR-004).

Boots a development image with the `mados.rollback-test` system credential
(SMBIOS), which starts the dev-only mados-rollback-test.service on each boot.
The guest drives the test itself and reports on the serial console:

  1. healthy    first boot: greenboot's health check passed and GRUB counts
                boots (checked in the guest before staging)
  2. staged     the running deployment is copied with a kernel argument that
                makes its health check fail (a simulated broken update), and
                the VM reboots into it (MADOS_ROLLBACK_TEST phase=staged)
  3. rollback   greenboot marks the broken boots red, reboots, and finally
                returns to the good deployment (MADOS_ROLLBACK_TEST result=pass
                with the deployment that booted, red boots and rollbacks seen)
     restored   the restored system boots on: greenboot green, no failed units
  4. shutdown   clean power-off of the restored system

Results are written to <workdir>/report.json.

    rollback_test.py [--disk out/mados.qcow2] [--timeout SECS]
"""
from __future__ import annotations

import argparse
import re
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import vm  # noqa: E402
from vm_smoke import BOOT_RE, Report, Serial, boot_diagnostics, fields, finish, guest_agent  # noqa: E402

CREDENTIAL = "mados.rollback-test"
TEST_RE = re.compile(r"MADOS_ROLLBACK_TEST ([^\r\n]*)\r?\n")


def credential_args() -> list[str]:
    # systemd imports SMBIOS type 11 strings as system credentials.
    return ["-smbios", f"type=11,value=io.systemd.credential:{CREDENTIAL}=1"]


def run(ns: argparse.Namespace) -> int:
    workdir = Path(ns.workdir)
    workdir.mkdir(parents=True, exist_ok=True)
    cfg = vm.VmConfig(
        workdir=workdir,
        disk=Path(ns.disk),
        memory_mb=ns.memory,
        cpus=ns.cpus,
        accel=ns.accel,
        audio="none",
        extra=credential_args(),
    )
    if cfg.serial_log.exists():
        cfg.serial_log.unlink()
    cmd = vm.build_command(cfg)
    accel = "kvm" if "accel=kvm" in " ".join(cmd) else "tcg"
    boot_timeout = ns.boot_timeout or (900 if accel == "kvm" else 3600)
    total_timeout = ns.timeout or (2700 if accel == "kvm" else 14400)
    print("qemu: " + " ".join(cmd), flush=True)
    report = Report()
    serial = Serial(cfg.serial_log)
    qemu_log = (workdir / "qemu.log").open("w")
    proc = subprocess.Popen(cmd, stdout=qemu_log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
    started = time.monotonic()
    try:
        # 1-2. healthy first boot (checked by the guest before staging), broken update staged
        m = serial.wait_for(TEST_RE, boot_timeout, proc)
        if not m or "phase=staged" not in m.group(1):
            serial.poll()
            detail = m.group(1) if m else "no MADOS_ROLLBACK_TEST marker (image without the rollback test?)"
            report.add("staged", "fail", detail + "".join(f"\n         {l}" for l in boot_diagnostics(serial.text)))
            return finish(report, workdir, proc, serial)
        report.add("healthy", "pass", "greenboot green, GRUB boot counting present")
        report.add("staged", "pass", m.group(1))
        mark = m.end()

        # 3. red boots, then the good deployment again
        deadline = started + total_timeout
        result = None
        while time.monotonic() < deadline and result is None:
            m = serial.wait_for(TEST_RE, max(1, deadline - time.monotonic()), proc, mark)
            if not m:
                break
            mark = m.end()
            if "result=" in m.group(1):
                result = m.group(1)
            else:
                print(f"        progress: {m.group(1)}", flush=True)
        if result is None:
            serial.poll()
            boots = len(BOOT_RE.findall(serial.text))
            report.add("rollback", "fail",
                       f"no result within {total_timeout}s ({boots} boot markers)"
                       + "".join(f"\n         {l}" for l in boot_diagnostics(serial.text)))
            return finish(report, workdir, proc, serial)
        res = fields(result)
        report.add("rollback", "pass" if res.get("result") == "pass" else "fail",
                   f"{time.monotonic() - started:.0f}s; {result}")
        # The restored system finishes booting normally.
        m = serial.wait_for(BOOT_RE, boot_timeout, proc, mark)
        if m:
            boot = fields(m.group(1))
            ok = boot.get("greenboot") == "green" and boot.get("failed") == "none"
            report.add("restored", "pass" if ok else "fail",
                       f"greenboot={boot.get('greenboot')} state={boot.get('state')} failed={boot.get('failed')}")
        else:
            report.add("restored", "fail", "no MADOS_BOOT_OK after the rollback")

        # 4. shutdown of the restored system
        if proc.poll() is None:
            # Not the power button: once Plasma runs it handles the button
            # itself, and the VM stayed on (CI run #123).
            try:
                ga = guest_agent(cfg, 60)
                if ga:
                    ga.execute("guest-shutdown", expect_reply=False, mode="powerdown")
            except (OSError, ConnectionError, RuntimeError, TimeoutError):
                pass
        try:
            proc.wait(timeout=ns.shutdown_timeout)
            report.add("shutdown", "pass" if proc.returncode == 0 else "fail", f"qemu exit={proc.returncode}")
        except subprocess.TimeoutExpired:
            report.add("shutdown", "fail", f"VM still running {ns.shutdown_timeout}s after the shutdown request")
        return finish(report, workdir, proc, serial)
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        qemu_log.close()


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--disk", help="dev image to boot (default: newest out/*.qcow2)")
    ap.add_argument("--workdir", default=str(vm.OUT / "rollback"))
    ap.add_argument("--accel", choices=["auto", "kvm", "tcg"], default="auto")
    ap.add_argument("--memory", type=int, default=4096)
    ap.add_argument("--cpus", type=int, default=4)
    ap.add_argument("--boot-timeout", type=int, default=0, help="first boot (default 900s KVM / 3600s TCG)")
    ap.add_argument("--timeout", type=int, default=0, help="whole test (default 2700s KVM / 14400s TCG)")
    ap.add_argument("--shutdown-timeout", type=int, default=300)
    ns = ap.parse_args(argv)
    if not ns.disk:
        newest = vm.latest("*.qcow2")
        if not newest:
            print("rollback_test: no image; run `make disk` first or pass --disk", file=sys.stderr)
            return 2
        ns.disk = str(newest)
    return run(ns)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

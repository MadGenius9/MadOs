#!/usr/bin/env python3
"""MadOS update VM test (ADR-004): an installed system updates itself.

Boots an image, lets it update from the signed images CI publishes, boots the
update and undoes it. The guest drives the test (tests/smoke/update_guest.sh,
handed over with SMBIOS system credentials, so any image can be tested
unchanged) and reports MADOS_UPDATE_TEST lines on the serial console:

  1. offered   the update service finds the published image
     unsigned  an unsigned image from the same repository is refused
     staged    the update service downloaded and staged the signed image
  2. updated   the published image booted healthy and the first one is kept
  3. undone    after a rollback the first image booted healthy again, and its
               update service can prepare a rollback too
  4. shutdown  clean power-off

Needs network access to the update registry. Results are written to
<workdir>/report.json.

    update_test.py [--disk out/mados.qcow2] [--target ghcr.io/…:dev] [--timeout SECS]
"""
from __future__ import annotations

import argparse
import base64
import re
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(Path(__file__).resolve().parent))
import vm  # noqa: E402
from vm_smoke import Report, Serial, boot_diagnostics, fields, finish  # noqa: E402

GUEST_SCRIPT = Path(__file__).resolve().parent / "update_guest.sh"
TEST_RE = re.compile(r"MADOS_UPDATE_TEST ([^\r\n]*)\r?\n")
LOG_RE = re.compile(r"MADOS_UPDATE_LOG ([^\r\n]*)\r?\n")
PHASES = ("offered", "unsigned-refused", "staged", "updated")

# Type=exec: a running test must not hold up "startup finished".
UNIT = """[Unit]
Description=Update test (update_test.py)
After=multi-user.target greenboot-healthcheck.service

[Service]
Type=exec
ImportCredential=mados.update-test
ExecStart=/bin/sh ${{CREDENTIALS_DIRECTORY}}/mados.update-test {target}
StandardOutput=journal+console
StandardError=journal+console
"""
WANTS = "[Unit]\nWants=mados-update-test.service\n"


def default_target() -> str:
    """What installed dev systems follow (update_tag in scripts/lib.sh)."""
    out = subprocess.run(
        ["sh", "-c", '. "$1" && printf %s "$UPDATE_IMAGE_REF"', "sh", str(ROOT / "image/config.env")],
        check=True, capture_output=True, text=True)
    return f"{out.stdout}:dev"


def credential_args(workdir: Path, target: str) -> list[str]:
    """systemd imports SMBIOS type 11 strings as system credentials; its debug
    generator turns systemd.extra-unit.* and systemd.unit-dropin.* into units."""
    creds = {
        "mados.update-test": GUEST_SCRIPT.read_text(),
        "systemd.extra-unit.mados-update-test.service": UNIT.format(target=target),
        "systemd.unit-dropin.multi-user.target~mados-update-test": WANTS,
    }
    args = []
    for i, (name, text) in enumerate(creds.items()):
        f = workdir / f"credential-{i}"
        f.write_text(f"io.systemd.credential.binary:{name}={base64.b64encode(text.encode()).decode()}")
        args += ["-smbios", f"type=11,path={f}"]
    return args


def run(ns: argparse.Namespace) -> int:
    workdir = Path(ns.workdir)
    workdir.mkdir(parents=True, exist_ok=True)
    target = ns.target or default_target()
    cfg = vm.VmConfig(
        workdir=workdir,
        disk=Path(ns.disk),
        memory_mb=ns.memory,
        cpus=ns.cpus,
        accel=ns.accel,
        audio="none",
        extra=credential_args(workdir, target),
    )
    if cfg.serial_log.exists():
        cfg.serial_log.unlink()
    cmd = vm.build_command(cfg)
    print("qemu: " + " ".join(cmd), flush=True)
    print(f"update source: {target}", flush=True)
    report = Report()
    serial = Serial(cfg.serial_log)
    qemu_log = (workdir / "qemu.log").open("w")
    proc = subprocess.Popen(cmd, stdout=qemu_log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
    started = time.monotonic()
    deadline = started + ns.timeout
    try:
        mark, result = 0, None
        seen: list[str] = []
        while result is None:
            m = serial.wait_for(TEST_RE, max(1, deadline - time.monotonic()), proc, mark)
            if not m:
                break
            mark = m.end()
            phase = fields(m.group(1)).get("phase")
            if phase in PHASES:
                seen.append(phase)
                report.add(phase, "pass", f"{time.monotonic() - started:.0f}s; {m.group(1)}")
            elif "result=" in m.group(1):
                result = m.group(1)
        serial.poll()
        if result is None:
            report.add("undone", "fail", f"no result within {ns.timeout}s (seen: {', '.join(seen) or 'nothing'})"
                       + "".join(f"\n         {l}" for l in boot_diagnostics(serial.text)))
            return finish(report, workdir, proc, serial)
        ok = "result=pass" in result and tuple(seen) == PHASES
        report.add("undone", "pass" if ok else "fail", f"{time.monotonic() - started:.0f}s; {result}"
                   + "".join(f"\n         {l}" for l in LOG_RE.findall(serial.text)))

        # 4. the guest powers off by itself after its result
        try:
            proc.wait(timeout=ns.shutdown_timeout)
            report.add("shutdown", "pass" if proc.returncode == 0 else "fail", f"qemu exit={proc.returncode}")
        except subprocess.TimeoutExpired:
            report.add("shutdown", "fail", f"VM still running {ns.shutdown_timeout}s after the test ended")
        return finish(report, workdir, proc, serial)
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        qemu_log.close()


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--disk", help="dev image to boot (default: newest out/*.qcow2)")
    ap.add_argument("--target", help="update reference to follow (default: the published dev channel)")
    ap.add_argument("--workdir", default=str(vm.OUT / "update"))
    ap.add_argument("--accel", choices=["auto", "kvm", "tcg"], default="auto")
    ap.add_argument("--memory", type=int, default=4096)
    ap.add_argument("--cpus", type=int, default=4)
    ap.add_argument("--timeout", type=int, default=2700, help="whole test")
    ap.add_argument("--shutdown-timeout", type=int, default=300)
    ns = ap.parse_args(argv)
    if not ns.disk:
        newest = vm.latest("*.qcow2")
        if not newest:
            print("update_test: no image; run `make disk` first or pass --disk", file=sys.stderr)
            return 2
        ns.disk = str(newest)
    return run(ns)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))

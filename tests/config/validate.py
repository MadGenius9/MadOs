#!/usr/bin/env python3
"""Static validation of MadOS configuration and image definition.

Runs without a Fedora host or network. Optional external validators
(systemd-analyze, desktop-file-validate, xmllint, shellcheck) are used when
installed and reported as skipped otherwise.

    python3 tests/config/validate.py [--staging DIR]

With --staging, the staged root tree (scripts/stage-system.py output) is
validated too; `make test` stages a tree first.
"""
from __future__ import annotations

import argparse
import configparser
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import product as productlib  # noqa: E402

failures: list[str] = []
skipped: list[str] = []
passed = 0


def check(cond: bool, what: str) -> None:
    global passed
    if cond:
        passed += 1
    else:
        failures.append(what)


def run(cmd: list[str], what: str, cwd: Path | None = None) -> None:
    tool = cmd[0]
    if not shutil.which(tool):
        skipped.append(f"{what} ({tool} not installed)")
        return
    r = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True)
    out = (r.stdout + r.stderr).strip()
    check(r.returncode == 0, f"{what}: {out[:2000]}")


# ------------------------------------------------------------------ product

def validate_product() -> None:
    data = productlib.load()
    errors = productlib.validate(data)
    check(not errors, f"product.toml: {errors}")


def validate_branding_centralized() -> None:
    """The product name must not be hard-coded outside product/ (UI strings,
    unit descriptions, config). Comments are allowed to mention it."""
    name = productlib.load()["product"]["name"]
    pattern = re.compile(rf'"[^"\n]*\b{re.escape(name)}\b[^"\n]*"')
    for path in sorted(ROOT.glob("**/src/**/*.rs")):
        if "target" in path.parts:
            continue
        bad = [
            n
            for n, line in enumerate(path.read_text().splitlines(), 1)
            if not line.strip().startswith("//") and pattern.search(line)
        ]
        check(not bad, f"hard-coded product name in {path.relative_to(ROOT)} lines {bad}")
    for base in ("system", "image"):
        for path in sorted((ROOT / base).rglob("*")):
            if not path.is_file():
                continue
            bad = [
                n
                for n, line in enumerate(path.read_text(errors="replace").splitlines(), 1)
                if not line.strip().startswith(("#", "<!--", "//")) and name in line
            ]
            check(not bad, f"hard-coded product name in {path.relative_to(ROOT)} lines {bad}")


# ------------------------------------------------------------------ image

def validate_containerfile() -> None:
    cf = (ROOT / "image/Containerfile").read_text()
    instructions = [l for l in cf.splitlines() if l and not l.startswith("#") and not l.startswith(" ")]
    check(instructions[-1].strip() == "RUN bootc container lint", "Containerfile must end with RUN bootc container lint")
    froms = [l for l in instructions if l.startswith("FROM ")]
    check(len(froms) == 2, "Containerfile must have a builder and a final stage")
    check(froms[-1].strip() == "FROM ${BASE_REF}", "final stage must be FROM ${BASE_REF}")
    check("selinux=0" not in cf and "setenforce" not in cf, "Containerfile must not disable SELinux")
    # Anaconda sets multi-user.target after a text-mode install unless told
    # otherwise; the installed system must boot to the desktop (CI run #12).
    installer = (ROOT / "image/installer/Containerfile").read_text()
    check("xconfig --startxonboot" in installer, "installer interactive-defaults.ks must set xconfig --startxonboot")
    # Fedora's profile defaults the interactive installer to btrfs, where
    # systemd-remount-fs.service failed on the installed system (CI run #36).
    check("default_scheme = PLAIN" in installer and "conf.d" in installer,
          "installer must default automatic partitioning to plain partitions (anaconda conf.d)")
    # A separate /home partition cannot be mounted on bootc (/home -> var/home; CI run #44).
    check("default_partitioning =\\n    /  (min 15 GiB)\\n" in installer,
          "installer default partitioning must create only / (no /home partition on bootc)")
    test_ks = (ROOT / "tests/smoke/iso_install.py").read_text()
    # Anaconda copies a selinux= boot option to the installed system (CI run #13).
    for name, text in (("image/installer/Containerfile", installer), ("tests/smoke/iso_install.py", test_ks)):
        code = "\n".join(l for l in text.splitlines() if not l.lstrip().startswith("#"))
        check(not re.search(r"\bselinux=0\b", code), f"{name}: installer must not boot with selinux=0 (use enforcing=0)")
    check("\nxconfig --startxonboot\n" in test_ks, "iso_install.py kickstart must set xconfig --startxonboot")
    env = (ROOT / "image/config.env").read_text()
    keys = dict(
        l.split("=", 1) for l in env.splitlines() if l and not l.startswith("#") and "=" in l
    )
    for k in ("FEDORA_VERSION", "BASE_IMAGE", "BUILDER_IMAGE", "IMAGE_NAME", "IMAGE_BUILDER", "ROOTFS"):
        check(bool(keys.get(k)), f"image/config.env: {k} must be set")
    check(keys.get("FEDORA_VERSION", "").isdigit(), "FEDORA_VERSION must be a number")
    # A pinned base makes every build start from the same OS; `make update-base`
    # moves the pin in a reviewed commit (ADR-001).
    check(re.fullmatch(r"sha256:[0-9a-f]{64}", keys.get("BASE_IMAGE_DIGEST", "")) is not None,
          "image/config.env: BASE_IMAGE_DIGEST must pin the base image (sha256:<64 hex>; make update-base)")
    check(re.fullmatch(r"[a-z0-9.:-]+(/[a-z0-9._-]+)+", keys.get("UPDATE_IMAGE_REF", "")) is not None,
          "image/config.env: UPDATE_IMAGE_REF must be a lowercase repository without tag")
    check(bool(keys.get("UPDATE_SIGNING_PUBKEY")), "image/config.env: UPDATE_SIGNING_PUBKEY must be set")
    # Installed systems follow their variant's published tag, not the version.
    iso = (ROOT / "scripts/build-iso.sh").read_text()
    check('TARGET_REF=$target"' in iso and 'update_tag "$variant"' in iso,
          "build-iso.sh: installed systems must follow update_tag of the image variant")
    check(keys.get("ROOTFS") in {"xfs", "ext4", "btrfs"}, "ROOTFS must be xfs, ext4 or btrfs")


# ------------------------------------------------------------------ signed updates

PRIVATE_KEY_RE = re.compile(r"-----BEGIN [A-Z ]*PRIVATE KEY-----")


def validate_no_private_keys() -> None:
    """Only the public half of a signing key may ever be in the repository."""
    import os

    found = []
    for dirpath, dirnames, filenames in os.walk(ROOT):
        dirnames[:] = [d for d in dirnames if d not in {".git", "target", "out"}]
        for f in filenames:
            path = Path(dirpath) / f
            try:
                if PRIVATE_KEY_RE.search(path.read_text(errors="ignore")):
                    found.append(str(path.relative_to(ROOT)))
            except OSError:
                pass
    check(not found, f"private keys must never be committed: {found}")


def validate_update_signing() -> None:
    env = dict(
        l.split("=", 1) for l in (ROOT / "image/config.env").read_text().splitlines()
        if l and not l.startswith("#") and "=" in l
    )
    pubkey = ROOT / env.get("UPDATE_SIGNING_PUBKEY", "image/keys/update-signing.pub")
    if pubkey.exists():
        text = pubkey.read_text()
        check(text.startswith("-----BEGIN PUBLIC KEY-----"), f"{pubkey.relative_to(ROOT)} must be a PEM public key")
    # Publishing: never unsigned, always verified against the committed key.
    pub = (ROOT / "scripts/publish-image.sh").read_text()
    pushes = [l for l in pub.splitlines() if "$PODMAN push" in l]
    check(len(pushes) == 1 and "--sign-by-sigstore-private-key" in pub, "publish-image.sh must sign every push")
    check('"default": [{"type": "reject"}]' in pub and "--signature-policy" in pub,
          "publish-image.sh must verify pushed signatures with a reject-by-default policy")
    ci = (ROOT / ".github/workflows/ci.yml").read_text()
    check("make publish" in ci and "github.ref == 'refs/heads/master'" in ci.split("make publish")[0].rsplit("- name:", 1)[1],
          "ci.yml: images are published only from master")
    # Policy merge against the base image's real policy.json.
    merge = ROOT / "system/rootfs/usr/libexec/mados/merge-containers-policy"
    base = ROOT / "tests/config/fixtures/containers-policy.kinoite.json"
    repo = env.get("UPDATE_IMAGE_REF", "")
    rule = {"type": "sigstoreSigned", "keyPath": "/etc/pki/containers/mados-update.pub",
            "signedIdentity": {"type": "matchRepository"}}
    with tempfile.TemporaryDirectory() as td:
        frag = Path(td) / "frag.json"
        frag.write_text(json.dumps({"schema": "mados.containers-policy/1", "docker": {repo: [rule]}}))
        r = subprocess.run([sys.executable, str(merge), str(base), str(frag)], capture_output=True, text=True)
        check(r.returncode == 0, f"merge-containers-policy failed: {r.stderr}")
        if r.returncode == 0:
            merged, orig = json.loads(r.stdout), json.loads(base.read_text())
            check(merged["default"] == orig["default"], "policy merge must keep the base default")
            check(merged["transports"]["docker-daemon"] == orig["transports"]["docker-daemon"],
                  "policy merge must keep other transports")
            check(merged["transports"]["docker"].get(repo) == [rule], "policy merge must add the update repository rule")
        frag.write_text(json.dumps({"schema": "mados.containers-policy/1",
                                    "docker": {repo: [{"type": "insecureAcceptAnything"}]}}))
        r = subprocess.run([sys.executable, str(merge), str(base), str(frag)], capture_output=True, text=True)
        check(r.returncode != 0, "policy merge must refuse rules other than sigstoreSigned")
        # Staging with a (test) public key installs the policy; without one, nothing.
        bins = Path(td) / "bin"
        bins.mkdir()
        for b in ("madosctl", "mados-settings", "mados-first-run", "mados-ask", "mados-browser", "mados-ai", "mados-daemon"):
            (bins / b).touch()
        for key in (ROOT / "tests/config/fixtures/not-the-update-key.pub", Path(td) / "absent.pub"):
            dest = Path(td) / f"stage-{key.stem}"
            r = subprocess.run([sys.executable, str(ROOT / "scripts/stage-system.py"), "--bin-dir", str(bins),
                                "--destdir", str(dest), "--signing-pubkey", str(key)], capture_output=True, text=True)
            check(r.returncode == 0, f"stage-system.py with {key.name}: {r.stderr.strip()}")
            fragment = dest / "usr/lib/mados/containers-policy.mados.json"
            regd = dest / "etc/containers/registries.d/50-mados-updates.yaml"
            installed = dest / "etc/pki/containers/mados-update.pub"
            if key.exists():
                check(fragment.exists() and regd.exists() and installed.exists(),
                      "a signing key must install policy fragment, registries.d entry and key")
                if fragment.exists():
                    data = json.loads(fragment.read_text())
                    check(data["docker"].get(repo) == [rule], f"policy fragment must require {rule} for {repo}")
                if regd.exists():
                    check(f"  {repo}:\n    use-sigstore-attachments: true" in regd.read_text(),
                          "registries.d must read sigstore attachments for the update repository")
            else:
                check(not fragment.exists() and not regd.exists() and not installed.exists(),
                      "without a signing key the image must not change the containers policy")


def parse_os_release(text: str) -> dict[str, str]:
    out: dict[str, str] = {}
    for line in text.splitlines():
        if not line or line.startswith("#"):
            continue
        k, _, v = line.partition("=")
        vals = shlex.split(v) if v else [""]
        out[k] = vals[0] if vals else ""
    return out


def validate_os_release_merge(staging: Path | None) -> None:
    merge = ROOT / "system/rootfs/usr/libexec/mados/merge-os-release"
    base_text = (ROOT / "tests/config/fixtures/os-release.kinoite").read_text()
    data = productlib.load()
    version = productlib.full_version(data)
    with tempfile.TemporaryDirectory() as td:
        frag = Path(td) / "frag"
        if staging:
            frag.write_text((staging / "usr/lib/mados/os-release.mados").read_text())
        else:
            frag.write_text(f'NAME="{data["product"]["name"]}"\nPRETTY_NAME="x"\nIMAGE_VERSION="{version}"\n')
        r = subprocess.run(["sh", str(merge), str(ROOT / "tests/config/fixtures/os-release.kinoite"), str(frag)],
                           capture_output=True, text=True)
        check(r.returncode == 0, f"merge-os-release failed: {r.stderr}")
        merged_lines = [l for l in r.stdout.splitlines() if l]
        keys = [l.split("=", 1)[0] for l in merged_lines]
        check(len(keys) == len(set(keys)), f"merged os-release has duplicate keys: {keys}")
        merged = parse_os_release(r.stdout)
        base = parse_os_release(base_text)
        for k in ("ID", "VERSION_ID", "VARIANT_ID", "PLATFORM_ID", "CPE_NAME"):
            check(merged.get(k) == base.get(k), f"merge must keep base {k}")
        check(merged.get("NAME") == data["product"]["name"], "merge must set NAME")
        check(merged.get("MADOS_BASE_PRETTY_NAME") == base["PRETTY_NAME"], "merge must record base PRETTY_NAME")
        check(merged.get("IMAGE_VERSION") == version, "merge must set IMAGE_VERSION")


# ------------------------------------------------------------------ system files

def unit_parser(path: Path) -> configparser.ConfigParser:
    cp = configparser.ConfigParser(strict=False, interpolation=None, delimiters=("=",))
    cp.optionxform = str  # case-sensitive keys
    cp.read(path)
    return cp


# Units that must run without NoNewPrivileges, and why (each needs an ADR and
# a note in docs/security.md).
NNP_EXCEPTIONS = {
    "mados-account-labels.service": "restorecon must transition to setfiles_t; ADR-006",
}
# Programs from the Fedora base image that MadOS units may run.
BASE_OS_PROGRAMS = {"/usr/bin/restorecon", "/usr/bin/flatpak"}


def validate_units(tree: Path) -> None:
    units = sorted(tree.glob("usr/lib/systemd/system/*.service")) + sorted(tree.glob("usr/lib/systemd/user/*.service"))
    check(len(units) >= 3, "expected at least 3 MadOS units")
    for u in units:
        cp = unit_parser(u)
        rel = u.relative_to(tree)
        check(cp.has_section("Unit") and cp.has_section("Service"), f"{rel}: needs [Unit] and [Service]")
        check(bool(cp.get("Unit", "Description", fallback="")), f"{rel}: Description missing")
        exe = cp.get("Service", "ExecStart", fallback="").split()
        check(bool(exe) and exe[0].startswith("/"), f"{rel}: ExecStart must use an absolute path")
        if u.name in NNP_EXCEPTIONS:
            check(cp.get("Service", "NoNewPrivileges", fallback="") == "no",
                  f"{rel}: must say NoNewPrivileges=no explicitly ({NNP_EXCEPTIONS[u.name]})")
        else:
            check(cp.get("Service", "NoNewPrivileges", fallback="") == "yes", f"{rel}: NoNewPrivileges=yes required")
        check(bool(cp.get("Service", "SyslogIdentifier", fallback="")), f"{rel}: SyslogIdentifier required (journald)")
        if "boot-report" in u.name:
            check(cp.get("Service", "ProtectHome", fallback="") != "yes",
                  f"{rel}: ProtectHome=yes hides /run/user, where the session check report lives")
        if exe and tree != ROOT / "system/rootfs" and exe[0] not in BASE_OS_PROGRAMS:
            check((tree / exe[0].lstrip("/")).exists(), f"{rel}: ExecStart binary {exe[0]} not staged")
    if tree != ROOT / "system/rootfs" and shutil.which("systemd-analyze"):
        # --root resolves ExecStart and unit references inside the staged tree.
        sys_units = [str(u) for u in sorted(tree.glob("usr/lib/systemd/system/*.service"))]
        r = subprocess.run(["systemd-analyze", "verify", "--man=no", f"--root={tree}", *sys_units],
                           capture_output=True, text=True)
        noise = re.compile(r"(Failed to (open|connect|load)|No such file|not found|unknown|Cannot add dependency)", re.I)
        real = [l for l in (r.stdout + r.stderr).splitlines() if l and "mados" in l and not noise.search(l)]
        check(not real, f"systemd-analyze verify: {real}")
    elif tree != ROOT / "system/rootfs":
        skipped.append("systemd-analyze verify (not installed)")


def validate_xml(tree: Path, staged: bool) -> None:
    for path in sorted(list(tree.rglob("*.conf")) + list(tree.rglob("*.policy"))):
        if not path.read_text(errors="replace").lstrip().startswith("<?xml"):
            continue
        try:
            ET.parse(path)
            check(True, "")
        except ET.ParseError as e:
            check(False, f"{path.relative_to(tree)}: invalid XML: {e}")
    if staged:
        policy = tree / "usr/share/polkit-1/actions/org.mados.system.policy"
        check(policy.exists(), "polkit policy not staged")
        if policy.exists():
            root = ET.parse(policy).getroot()
            ids = {a.get("id") for a in root.findall("action")}
            for action in ("org.mados.system.power", "org.mados.system.updates.check", "org.mados.system.updates.apply",
                           "org.mados.system.cleanup"):
                check(action in ids, f"polkit action {action} missing")
            # Changing the OS and deleting everyone's system logs: an administrator decides.
            for admin_only in ("org.mados.system.updates.apply", "org.mados.system.cleanup"):
                act = next((a for a in root.findall("action") if a.get("id") == admin_only), None)
                if act is not None:
                    check(all((act.findtext(f"defaults/{k}") or "").startswith("auth_admin")
                              for k in ("allow_any", "allow_inactive", "allow_active")),
                          f"{admin_only.removeprefix('org.mados.system.')} must always require admin authentication")
            for a in root.findall("action"):
                any_ = a.findtext("defaults/allow_any")
                check(any_ != "yes", f"polkit {a.get('id')}: allow_any must not be yes")
            check("@" not in policy.read_text(), "polkit policy has unexpanded template variables")


def validate_dbus_activation(tree: Path) -> None:
    for path in sorted(tree.glob("usr/share/dbus-1/*services/*.service")):
        cp = unit_parser(path)
        rel = path.relative_to(tree)
        name = cp.get("D-BUS Service", "Name", fallback="")
        check(path.stem == name, f"{rel}: file name must match bus name {name}")
        check(bool(cp.get("D-BUS Service", "SystemdService", fallback="")), f"{rel}: SystemdService required")


def validate_staging(tree: Path) -> None:
    info = json.loads((tree / "usr/lib/mados/build-info.json").read_text())
    check(info.get("version") == productlib.full_version(productlib.load()), "build-info version mismatch")
    for key in ("build_id", "git_commit", "build_time", "base_image", "variant"):
        check(bool(info.get(key)), f"build-info.json: {key} empty")
    for d in sorted(tree.glob("usr/share/applications/*.desktop")):
        run(["desktop-file-validate", str(d)], f"desktop-file-validate {d.name}")
    for j in sorted(tree.rglob("metadata.json")):
        try:
            json.loads(j.read_text())
            check(True, "")
        except json.JSONDecodeError as e:
            check(False, f"{j.relative_to(tree)}: {e}")
    # Anaconda leaves account-database files labelled etc_t (CI runs #15, #19);
    # systemd-tmpfiles may not relabel shadow/gshadow, restorecon may (ADR-006).
    labels = tree / "usr/lib/systemd/system/mados-account-labels.service"
    check(labels.exists(), "image must restore account-database labels at boot (mados-account-labels.service)")
    if labels.exists():
        cp = unit_parser(labels)
        exe = cp.get("Service", "ExecStart", fallback="").split()
        check(exe[:1] == ["/usr/bin/restorecon"], "mados-account-labels must run /usr/bin/restorecon")
        for path in ("/etc/.pwd.lock", "/etc/passwd", "/etc/group", "/etc/shadow", "/etc/gshadow"):
            check(path in exe, f"mados-account-labels must relabel {path}")
        check("-i" in exe, "mados-account-labels: restorecon -i (skip missing files) required")
        before = cp.get("Unit", "Before", fallback="").split()
        check("systemd-tmpfiles-setup.service" in before and "sysinit.target" in before,
              "mados-account-labels must run before systemd-tmpfiles-setup.service and sysinit.target")
        preset = (tree / "usr/lib/systemd/system-preset/50-mados.preset").read_text()
        check("enable mados-account-labels.service" in preset, "mados-account-labels.service must be enabled by preset")
    check(not (tree / "usr/lib/tmpfiles.d/mados-etc-labels.conf").exists(),
          "mados-etc-labels.conf was replaced by mados-account-labels.service")
    kded = tree / "usr/share/mados/xdg/kded5rc"
    check(kded.exists() and "[Module-kded_plasma_welcome]\nautoload=false" in kded.read_text(),
          "KDE Welcome Center autostart must be off (MadOS first-run window replaces it)")
    # Ask bar (ADR-008): Meta+Space through kglobalaccel's desktop-file defaults.
    names_rs = (ROOT / "crates/mados-core/src/names.rs").read_text()
    m = re.search(r'pub const ASK_SHORTCUT: &str = "([^"]+)";', names_rs)
    check(m is not None, "names.rs must define ASK_SHORTCUT")
    for rel in ("usr/share/applications/org.mados.Ask.desktop", "usr/share/kglobalaccel/org.mados.Ask.desktop"):
        f = tree / rel
        check(f.exists(), f"{rel} not staged")
        if f.exists() and m:
            text = f.read_text()
            check(f"\nX-KDE-Shortcuts={m.group(1)}\n" in text, f"{rel}: X-KDE-Shortcuts must be {m.group(1)} (names.rs)")
            check("\nExec=mados-ask\n" in text, f"{rel}: must start mados-ask")
    # Web browser (ADR-014): the default for web links, in the menu and dock,
    # started by D-Bus activation when the assistant opens a page.
    browser = tree / "usr/share/applications/org.mados.Browser.desktop"
    check(browser.exists(), "browser desktop entry not staged")
    if browser.exists():
        text = browser.read_text()
        check("\nExec=mados-browser %U\n" in text, "browser desktop entry must start mados-browser %U")
        check("x-scheme-handler/https;" in text, "browser must declare it opens https links")
    mime = tree / "usr/share/mados/xdg/mimeapps.list"
    check(mime.exists() and "x-scheme-handler/https=org.mados.Browser.desktop" in mime.read_text(),
          "mimeapps.list must make the MadOS browser the default for web links")
    kg = tree / "usr/share/mados/xdg/kdeglobals"
    check(kg.exists() and "\nBrowserApplication=org.mados.Browser.desktop\n" in kg.read_text(),
          "kdeglobals must set the MadOS browser as Plasma's browser")
    check((tree / "usr/share/icons/hicolor/scalable/apps/org.mados.Browser.svg").exists(), "browser icon not staged")
    svc = ROOT / "system/rootfs/usr/share/dbus-1/services/org.mados.Browser.service"
    check(svc.exists() and "Exec=/usr/bin/mados-browser --gapplication-service" in svc.read_text(),
          "org.mados.Browser must be D-Bus activatable (the assistant opens pages through it)")
    env_script = tree / "etc/xdg/plasma-workspace/env/10-mados-xdg.sh"
    check(env_script.exists(), "Plasma env script not staged")
    check(not (tree / "etc/xdg/kdeglobals").exists(), "must not overwrite /etc/xdg/kdeglobals (use /usr/share/mados/xdg)")
    run(["sh", "-n", str(env_script)], "env script syntax")
    variant = info.get("variant")
    # Fedora 44 KDE's display manager is Plasma Login Manager; it ignores
    # /etc/sddm.conf.d. Marking Plasma Setup done without a working autologin
    # leaves dev images at the login screen (CI run #6).
    autologin = tree / "etc/plasmalogin.conf.d/50-mados-dev-autologin.conf"
    check(autologin.exists() == (variant == "dev"), "Plasma Login Manager autologin must exist only in dev variant")
    check(not (tree / "etc/sddm.conf.d").exists(), "etc/sddm.conf.d is ignored by Plasma Login Manager (Fedora 44)")
    if autologin.exists():
        conf = autologin.read_text()
        check(re.search(r"^\[Autologin\]$", conf, re.M) is not None, "autologin config lacks [Autologin]")
        check(re.search(r"^User=[a-z_][a-z0-9_-]*$", conf, re.M) is not None, "autologin config lacks a valid User=")
        check(re.search(r"^Session=plasma$", conf, re.M) is not None, "autologin must start the plasma (Wayland) session")
    if (tree / "etc/plasma-setup-done").exists():
        check(autologin.exists(), "plasma-setup-done without autologin leaves the VM at the login screen")
    check((tree / "etc/plasma-setup-done").exists() == (variant == "dev"),
          "Plasma Setup may be marked done only in dev images (release images need it to create the first user)")
    session_check = tree / "usr/lib/systemd/user/mados-session-check.service"
    check(session_check.exists() == (variant == "dev"), "session check unit must exist only in dev variant")
    link = tree / "usr/lib/systemd/user/graphical-session.target.wants/mados-session-check.service"
    check(link.is_symlink() == (variant == "dev"), "session check must be enabled only in dev variant")
    if link.is_symlink():
        check(link.resolve() == session_check.resolve(), "session check enable link must point at the unit")
    # Automatic rollback (ADR-004): every image runs the MadOS health check;
    # only dev images carry the rollback test's simulated broken update.
    health = tree / "usr/lib/greenboot/check/required.d/50-mados-health.sh"
    check(health.is_file() and os.access(health, os.X_OK), "greenboot health check must be installed and executable")
    if health.is_file():
        check("/usr/bin/madosctl health-check" in health.read_text(), "greenboot health check must run madosctl health-check")
    trigger = tree / "usr/lib/systemd/system/greenboot-set-rollback-trigger.service.d/50-mados-stop-at-shutdown.conf"
    check(trigger.is_file() and "Conflicts=final.target" in trigger.read_text(),
          "greenboot rollback trigger must be stopped at shutdown (greenboot-rs#218)")
    preset = (tree / "usr/lib/systemd/system-preset/50-mados.preset").read_text()
    for unit in ("greenboot-healthcheck.service", "greenboot-set-rollback-trigger.service"):
        check(f"enable {unit}" in preset, f"{unit} must be enabled by preset")
    broken = tree / "usr/lib/greenboot/check/required.d/90-mados-test-broken-update.sh"
    check(broken.exists() == (variant == "dev"), "simulated broken-update check must exist only in dev variant")
    rb_unit = tree / "usr/lib/systemd/system/mados-rollback-test.service"
    check(rb_unit.exists() == (variant == "dev"), "rollback test unit must exist only in dev variant")
    if rb_unit.exists():
        check("ConditionCredential=mados.rollback-test" in rb_unit.read_text(),
              "rollback test must run only in VMs given its credential")
    rb_link = tree / "usr/lib/systemd/system/multi-user.target.wants/mados-rollback-test.service"
    check(rb_link.is_symlink() == (variant == "dev"), "rollback test must be enabled only in dev variant")
    creds = [
        str(p.relative_to(tree))
        for p in tree.rglob("*")
        if p.is_file()
        and p.suffix in {".toml", ".json", ".conf", ".desktop", ".service"}
        and re.search(r"(password|secret|api[_-]?key|token)\s*=\s*\S", p.read_text(errors="replace"), re.I)
    ]
    check(not creds, f"possible hard-coded credentials in {creds}")


# image-builder data/distrodefs/bootc-generic/imagetypes.yaml (supported_options_disk)
BOOTC_DISK_CUSTOMIZATIONS = {
    "bootloader", "directories", "disk", "files", "group", "ignition", "kernel", "user", "sshd",
}


# Fedora packages that provide the theme's fonts (product.toml [theme]).
FONT_PACKAGES = {"Inter": "rsms-inter-fonts", "JetBrains Mono": "jetbrains-mono-fonts-all"}


def png_size(path: Path) -> tuple[int, int] | None:
    head = path.read_bytes()[:24]
    if head[:8] != b"\x89PNG\r\n\x1a\n":
        return None
    return int.from_bytes(head[16:20], "big"), int.from_bytes(head[20:24], "big")


def kde_ini(path: Path) -> configparser.ConfigParser:
    cp = configparser.ConfigParser(interpolation=None, strict=False)
    cp.optionxform = str  # KDE keys are case-sensitive
    cp.read_string(path.read_text())
    return cp


def validate_theme(tree: Path | None) -> None:
    """The desktop look (ADR-012): product.toml [theme] -> staged Plasma files."""
    import theme as themelib

    data = productlib.load()
    t, b = data["theme"], data["branding"]
    # Readable text (WCAG AA 4.5:1) on every surface the theme defines.
    for fg in ("text", "text_dim"):
        for bg in ("background", "surface", "surface_alt"):
            ratio = themelib.contrast(t[fg], t[bg])
            check(ratio >= 4.5, f"theme.{fg} on theme.{bg} has contrast {ratio:.2f}, needs 4.5")
    sel = themelib.selection(b["accent"])
    check(themelib.contrast("#ffffff", sel) >= 4.5, "white text on the selection colour must be readable")
    containerfile = (ROOT / "image/Containerfile").read_text()
    for key in ("ui_font", "mono_font"):
        pkg = FONT_PACKAGES.get(t[key])
        check(pkg is not None, f"theme.{key} {t[key]!r}: add its Fedora package to FONT_PACKAGES")
        if pkg:
            check(re.search(rf"\b{re.escape(pkg)}\b", containerfile) is not None,
                  f"image/Containerfile must install {pkg} (theme.{key})")
    names_rs = (ROOT / "crates/mados-core/src/names.rs").read_text()
    for const, value in (("THEME_ASK_APPLET", themelib.ASK_APPLET), ("THEME_WALLPAPER_PLUGIN", themelib.WALLPAPER_PLUGIN),
                         ("THEME_LOOK_AND_FEEL", themelib.LNF_ID)):
        check(f'pub const {const}: &str = "{value}";' in names_rs, f"names.rs {const} must be {value!r} (scripts/theme.py)")
    if tree is None:
        return
    scheme = themelib.scheme_id(data)
    colors = tree / f"usr/share/color-schemes/{scheme}.colors"
    check(colors.exists(), f"colour scheme {colors.name} not staged")
    if colors.exists():
        cp = kde_ini(colors)
        for group in ("Colors:Window", "Colors:View", "Colors:Button", "Colors:Selection", "Colors:Header", "WM", "General"):
            check(cp.has_section(group), f"{colors.name}: missing [{group}]")
        if cp.has_section("WM"):
            check(cp["WM"].get("frame") == themelib.kde(t["glow"]), f"{colors.name}: active window outline must be the glow colour")
    lnf = tree / f"usr/share/plasma/look-and-feel/{themelib.LNF_ID}"
    defaults = lnf / "contents/defaults"
    check(defaults.exists(), "look-and-feel defaults not staged")
    if defaults.exists():
        text = defaults.read_text()
        check(f"ColorScheme={scheme}\n" in text, "look-and-feel must select the MadOS colour scheme")
        check(f"Theme={themelib.LNF_ID}\n" in text, "look-and-feel must use its own splash screen")
        # Plasma only applies the fonts when it sees one of these keys
        # (KLookAndFeelManager checks kdeglobals/WM font keys or General/activeFont).
        check("[kdeglobals][WM]\nactiveFont=" in text and f"\nfont={t['ui_font']}," in text,
              "look-and-feel defaults must carry the theme fonts")
    for rel in ("contents/layouts/org.kde.plasma.desktop-layout.js", "contents/splash/Splash.qml",
                "contents/splash/images/logo.svg", "contents/splash/images/still.png", "metadata.json"):
        check((lnf / rel).exists(), f"look-and-feel: {rel} not staged")
    layout = lnf / "contents/layouts/org.kde.plasma.desktop-layout.js"
    if layout.exists():
        js = layout.read_text()
        check(f'"{themelib.ASK_APPLET}"' in js, "default layout must put the Ask button in the top bar")
        plugin = themelib.WALLPAPER_PLUGIN if t["effect"] == "lightning" else "org.kde.image"
        check(f'wallpaperPlugin = "{plugin}"' in js, f"default layout must use the {plugin} wallpaper")
        for app in themelib.DOCK_APPS:
            check(f'"applications:{app}"' in js, f"dock must pin {app}")
    for app in ("org.mados.Settings.desktop", themelib.ASK_ENTRY):
        check((tree / "usr/share/applications" / app).exists(), f"{app} (pinned or launched by the theme) not staged")
    wp = tree / f"usr/share/plasma/wallpapers/{themelib.WALLPAPER_PLUGIN}"
    for rel in ("metadata.json", "contents/ui/main.qml", "contents/ui/config.qml", "contents/config/main.xml"):
        check((wp / rel).exists(), f"lightning wallpaper: {rel} not staged")
    for layer in ("still", "bolt-a", "bolt-b"):
        png = wp / f"contents/images/{layer}.png"
        check(png.exists() and png_size(png) == (3840, 2160), f"lightning wallpaper: {layer}.png must be a 3840x2160 PNG")
    if (wp / "metadata.json").exists():
        meta = json.loads((wp / "metadata.json").read_text())
        check(meta.get("KPackageStructure") == "Plasma/Wallpaper", "lightning wallpaper metadata must be a Plasma/Wallpaper package")
    if (wp / "contents/ui/main.qml").exists():
        qml = (wp / "contents/ui/main.qml").read_text()
        # The storm must stop for full-screen/maximized windows and reduced motion.
        for needle in ("IsFullScreen", "IsMaximized", "Kirigami.Units.longDuration", "configuration.Animate"):
            check(needle in qml, f"lightning wallpaper must check {needle}")
    ab = tree / f"usr/share/plasma/plasmoids/{themelib.ASK_APPLET}"
    check((ab / "metadata.json").exists() and (ab / "contents/ui/main.qml").exists(), "Ask button widget not staged")
    if (ab / "contents/ui/main.qml").exists():
        qml = (ab / "contents/ui/main.qml").read_text()
        check(f'"{themelib.ASK_ENTRY}"' in qml and 'operationDescription("launch")' in qml,
              "Ask button must open the Ask bar through Plasma's application launcher")
        check("executable" not in qml, "Ask button must not run commands (no executable data engine)")
    for rel, needle in (
        ("usr/share/mados/xdg/breezerc", f"ShadowColor={themelib.kde(t['glow'])}\n"),
        ("usr/share/mados/xdg/kdeglobals", f"ColorScheme={scheme}\n"),
        ("usr/share/mados/xdg/konsolerc", f"DefaultProfile={data['product']['name']}.profile\n"),
        (f"usr/share/konsole/{data['product']['name']}.profile", f"ColorScheme={scheme}\n"),
        (f"usr/share/konsole/{scheme}.colorscheme", "[Background]\n"),
    ):
        f = tree / rel
        check(f.exists() and needle in f.read_text(), f"{rel} must contain {needle.strip()!r}")


def validate_blueprint() -> None:
    """The disk blueprint may only use customizations image-builder supports
    for bootc disk images (an unsupported one fails the build late, in CI)."""
    import os
    import tomllib

    env = dict(os.environ, MADOS_BLUEPRINT_ONLY="1", MADOS_DEV_PASSWORD="validation-only")
    env.pop("MADOS_DEV_SSH_PUBKEY", None)
    r = subprocess.run(["sh", str(ROOT / "scripts/build-disk.sh")], env=env, capture_output=True, text=True)
    if r.returncode != 0 and "not found" in r.stderr:
        skipped.append(f"blueprint check ({r.stderr.strip()})")
        return
    check(r.returncode == 0, f"build-disk.sh blueprint-only failed: {r.stderr.strip()}")
    bp_path = ROOT / "out/build/disk/blueprint.toml"
    if r.returncode != 0 or not bp_path.exists():
        return
    bp = tomllib.loads(bp_path.read_text())
    used = set(bp.get("customizations", {}))
    check(used <= BOOTC_DISK_CUSTOMIZATIONS, f"blueprint uses unsupported customizations: {sorted(used - BOOTC_DISK_CUSTOMIZATIONS)}")
    kernel = bp.get("customizations", {}).get("kernel", {})
    check(set(kernel) <= {"append"}, "only customizations.kernel.append is supported for bootc disks")
    users = bp.get("customizations", {}).get("user", [])
    check(any(u.get("name") == "mados" for u in users), "blueprint must define the development user")
    check(not (ROOT / "out/dev-credentials.txt").exists() or "validation-only" not in (ROOT / "out/dev-credentials.txt").read_text(),
          "blueprint-only mode must not write credentials")


def validate_shell() -> None:
    scripts = [str(p) for p in sorted(ROOT.glob("scripts/*.sh"))] + [
        str(ROOT / "system/rootfs/usr/libexec/mados/merge-os-release"),
        str(ROOT / "system/rootfs/usr/libexec/mados/image-finalize"),
        str(ROOT / "system/rootfs/usr/libexec/mados/is-intel-cpu"),
    ]
    scripts += [str(p) for p in sorted(ROOT.glob("tests/**/*.sh"))]
    run(["shellcheck", "-x", *scripts], "shellcheck", cwd=ROOT)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--staging", type=Path)
    args = ap.parse_args()
    validate_product()
    validate_branding_centralized()
    validate_containerfile()
    validate_blueprint()
    validate_no_private_keys()
    validate_update_signing()
    validate_os_release_merge(args.staging)
    validate_units(ROOT / "system/rootfs")
    validate_xml(ROOT / "system", staged=False)
    validate_shell()
    validate_theme(None)
    if args.staging:
        validate_units(args.staging)
        validate_xml(args.staging, staged=True)
        validate_dbus_activation(args.staging)
        validate_staging(args.staging)
        validate_theme(args.staging)
    for s in skipped:
        print(f"SKIP {s}")
    for f in failures:
        print(f"FAIL {f}")
    print(f"config validation: {passed} checks passed, {len(failures)} failed, {len(skipped)} skipped")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())

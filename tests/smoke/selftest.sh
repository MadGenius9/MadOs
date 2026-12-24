#!/bin/sh
# Self-test of the VM smoke harness (tests/smoke/vm_smoke.py) without a
# MadOS image: boots a tiny guest (host-provided Linux kernel + busybox
# initramfs) that prints the same serial markers as mados-boot-report, then
# powers itself off. Verifies QEMU/OVMF invocation, serial capture, marker
# parsing, QMP screenshots and shutdown detection.
#
# Kernel: $MADOS_SELFTEST_KERNEL, else /boot/vmlinuz-$(uname -r) if readable,
# else (Debian/Ubuntu only) the linux-image-generic package is DOWNLOADED (not
# installed) into out/selftest/.
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
WORK="$ROOT/out/selftest"
mkdir -p "$WORK"

# Fail fast: without these the initramfs below would be empty and the guest
# would only panic until the boot timeout.
for tool in cpio gzip file qemu-system-x86_64; do
    command -v "$tool" >/dev/null 2>&1 || { echo "selftest: $tool is required (run 'make setup')" >&2; exit 2; }
done

kernel=${MADOS_SELFTEST_KERNEL:-}
if [ -z "$kernel" ] && [ -r "/boot/vmlinuz-$(uname -r)" ]; then
    kernel="/boot/vmlinuz-$(uname -r)"
fi
if [ -z "$kernel" ]; then
    found=$(find "$WORK/kpkg" -name 'vmlinuz-*' 2>/dev/null | head -n 1 || true)
    if [ -n "$found" ]; then
        kernel=$found
    elif command -v apt-get >/dev/null 2>&1; then
        echo "selftest: downloading a kernel package (not installing it)"
        dep=$(apt-cache depends linux-image-generic | awk '/Depends: linux-image-[0-9]/ {print $2; exit}')
        (cd "$WORK" && apt-get download "$dep" >/dev/null)
        dpkg-deb -x "$WORK/${dep}"_*.deb "$WORK/kpkg"
        kernel=$(find "$WORK/kpkg" -name 'vmlinuz-*' | head -n 1)
    else
        echo "selftest: no kernel available; set MADOS_SELFTEST_KERNEL" >&2
        exit 2
    fi
fi

busybox=$(command -v busybox || true)
if [ -z "$busybox" ] || ! file "$busybox" 2>/dev/null | grep -q 'statically linked'; then
    for b in /bin/busybox /usr/bin/busybox /usr/lib/busybox/busybox-static; do
        if [ -x "$b" ] && file "$b" | grep -q 'statically linked'; then busybox=$b; break; fi
    done
fi
[ -n "$busybox" ] || { echo "selftest: a static busybox is required (busybox-static)" >&2; exit 2; }

rm -rf "$WORK/initramfs"
mkdir -p "$WORK/initramfs/bin" "$WORK/initramfs/proc" "$WORK/initramfs/sys" "$WORK/initramfs/dev"
cp "$busybox" "$WORK/initramfs/bin/busybox"
cat > "$WORK/initramfs/init" <<'INIT'
#!/bin/busybox sh
/bin/busybox --install -s /bin
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs dev /dev 2>/dev/null
out=/dev/ttyS0
echo "MADOS_BOOT_OK version=selftest build=selftest kernel=$(uname -r) selinux=enforcing labels=ok state=running failed=none greenboot=green grub=ok" > $out
echo "MADOS_SESSION_OK type=selftest class=user desktop=selftest user=mados" > $out
echo "MADOS_APPS terminal=ok files=ok browser=running firefox=ok settings=ok audio=unknown daemon=ok bootc=ok assistant=ok first_run=running kde_welcome=absent defaults=ok store=ok flathub=ok sound=ok ask_shortcut=meta+space checkup=ok checkup_findings=none dnd=ok night_light=ok cleanup=ok cleanup_found=system_logs:0,crash_reports:0,unused_runtimes:0 browser_engine=ok browser_ask=ok app_open=ok file_open=ok store_find=ok store_install=ok" > $out
sleep 3
echo "MADOS_ASK opened=ok seconds=0.4" > $out
sleep 22
echo "MADOS_SHUTDOWN" > $out
poweroff -f
INIT
chmod 0755 "$WORK/initramfs/init"
(cd "$WORK/initramfs" && find . | cpio -o -H newc --quiet | gzip -1) > "$WORK/initramfs.img"
# A pipeline's status is only gzip's, so check the result: busybox alone is ~1 MiB.
size=$(wc -c < "$WORK/initramfs.img")
[ "$size" -gt 100000 ] || { echo "selftest: initramfs is only $size bytes; packing it failed" >&2; exit 2; }

echo "selftest: kernel $kernel"
exec python3 "$ROOT/tests/smoke/vm_smoke.py" \
    --kernel "$kernel" --initrd "$WORK/initramfs.img" \
    --append "console=ttyS0 panic=-1 quiet" \
    --workdir "$WORK/run" --memory 512 --cpus 1 \
    --timeout 600 --session-timeout 30 --apps-timeout 30 --agent-timeout 3 --no-reboot --settle 1 \
    --shutdown-timeout 120

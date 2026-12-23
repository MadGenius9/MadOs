#!/bin/sh
# Guest half of the update test (tests/smoke/update_test.py, ADR-004). It is
# not part of any image: update_test.py hands it to the VM as a system
# credential with a unit that runs it on every boot, so published images can
# be tested as they are. $1 is the update reference installed systems follow.
#
#   1st boot  follow $1, as an installed system does; an unsigned image from the
#             same repository must be refused; then check for and install the
#             update through org.mados.System1, as Settings does -> phase=staged
#   2nd boot  the published image runs and the first one is kept; go back to it
#             with `bootc rollback`                       -> phase=updated
#   3rd boot  the first image runs again; its org.mados.System1 can prepare a
#             rollback too                                -> result=pass
set -u

target=$1
state=/var/lib/mados-update-test

marker() { echo "MADOS_UPDATE_TEST $*"; }
fail() {
    journalctl -b -o cat --no-pager -n 40 -u mados-daemon.service -u 'mados-bootc-*' | cut -c1-600 | sed 's/^/MADOS_UPDATE_LOG daemon: /'
    journalctl -b -o cat --no-pager _TRANSPORT=audit --grep 'avc: +denied' | grep -v 'comm="chcon"' | tail -n 12 | cut -c1-400 | sed 's/^/MADOS_UPDATE_LOG /'
    marker "result=fail $*"
    # From here, not with the power button: Plasma handles that itself.
    systemctl poweroff --no-block
    exit 1
}
# Manifest digest of a deployment in `bootc status` (booted, staged, rollback).
digest() {
    bootc status --format=json --format-version=1 | jq -r ".status.$1.image.imageDigest // empty"
}
daemon() { busctl --system --timeout=600 call org.mados.System1 /org/mados/System1 org.mados.System1 "$@"; }
# Starts an update job and waits until the daemon has finished it.
job() {
    daemon "$1" >/dev/null || fail "reason=$1-refused"
    while busctl --system get-property org.mados.System1 /org/mados/System1 org.mados.System1 Busy | grep -q true; do
        sleep 5
    done
}
# Every boot must be healthy: units settled, greenboot's health check passed.
healthy() {
    systemctl is-system-running --wait >/dev/null
    gb=$(systemctl is-active greenboot-healthcheck.service)
    [ "$gb" = active ] || fail "reason=greenboot-$gb boot=$1"
}

if [ ! -f "$state/from" ]; then
    healthy first
    # Disk images follow the local build. Follow $target as the ISO's
    # installation does: its origin, and the ref that names the image in the
    # OSTree repository (without it bootc does not remember a found update).
    ref=ostree/container/image/docker_3A__2F__2F_$(echo "$target" | sed 's/\./_2E_/g; s/:/_3A_/g')
    commit=$(bootc status --format=json --format-version=1 | jq -r .status.booted.ostree.checksum)
    unshare --mount sh -c "mount -o remount,rw /sysroot && ostree refs --create='$ref' '$commit' \
        && bootc switch --mutate-in-place --transport registry '$target'" || fail "reason=cannot-follow-target"
    from=$(digest booted)
    [ -n "$from" ] || fail "reason=no-booted-image"

    daemon CheckForUpdate >/dev/null || fail "reason=check-failed"
    offered=$(bootc status --format=json --format-version=1 | jq -r '.status.booted.cachedUpdate.imageDigest // empty')
    [ -n "$offered" ] || fail "reason=no-update-offered from=$from"
    marker "phase=offered from=$from offered=$offered"

    # The signature object itself is an unsigned image in the same repository.
    unsigned="${target%:*}:$(echo "$offered" | tr : -).sig"
    if out=$(bootc switch "$unsigned" 2>&1); then
        fail "reason=unsigned-image-accepted"
    fi
    echo "$out" | grep -qi 'signature was required' || fail "reason=unsigned-refused-for-another-reason: $(echo "$out" | tail -n 1)"
    marker "phase=unsigned-refused"

    job StartUpdate
    to=$(digest staged)
    [ -n "$to" ] || fail "reason=nothing-staged"
    [ "$to" != "$from" ] || fail "reason=staged-the-same-image"
    mkdir -p "$state"
    echo "$to" > "$state/to"
    echo "$from" > "$state/from"
    marker "phase=staged to=$to"
    systemctl reboot --no-block
    exit 0
fi

from=$(cat "$state/from")
to=$(cat "$state/to")
detail="booted=$(digest booted) rollback=$(digest rollback) from=$from to=$to"
if [ ! -f "$state/updated" ]; then
    [ "$(digest booted)" = "$to" ] || fail "reason=update-not-booted $detail"
    [ "$(digest rollback)" = "$from" ] || fail "reason=previous-version-not-kept $detail"
    healthy updated
    touch "$state/updated"
    # Not through this image's service: only the tested image's is under test.
    bootc rollback >/dev/null || fail "reason=undo-failed"
    marker "phase=updated $detail"
    systemctl reboot --no-block
    exit 0
fi

[ "$(digest booted)" = "$from" ] || fail "reason=undo-not-booted $detail"
healthy undone
job StartRollback
[ "$(bootc status --format=json --format-version=1 | jq -r .status.rollbackQueued)" = true ] || fail "reason=rollback-not-queued"
marker "result=pass $detail"
systemctl poweroff --no-block

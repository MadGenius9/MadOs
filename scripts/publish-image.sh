#!/bin/sh
# make publish: pushes the image from `make image` to $UPDATE_IMAGE_REF,
# signed (sigstore) with the project's update signing key, and checks the
# signatures against the committed public key. Never publishes unsigned.
#
#   MADOS_SIGNING_KEY         private key (PEM text, encrypted); CI secret
#   MADOS_SIGNING_PASSPHRASE  its passphrase; CI secret
#
# Needs a registry login for root podman (`sudo podman login ghcr.io`) and a
# registries.d entry that stores signatures next to the image (see
# docs/development/publishing.md; CI sets both up).
# Tags: <channel> (moving; what installed systems follow) and
# <channel>-<build id> (immutable). Channel: update_tag in scripts/lib.sh.
set -eu
# shellcheck source=scripts/lib.sh
. "$(dirname "$0")/lib.sh"
need podman

[ -f "$OUT/image-ref" ] || die "no image built yet; run 'make image' first"
[ -f "$OUT/variant" ] || die "out/variant missing; rebuild with 'make image'"
ref=$(cat "$OUT/image-ref")
bid=$(cat "$OUT/build-id")
variant=$(cat "$OUT/variant")
pubkey="$ROOT/$UPDATE_SIGNING_PUBKEY"
[ -f "$pubkey" ] || die "$UPDATE_SIGNING_PUBKEY is missing: images are only published signed (docs/development/publishing.md)"
[ -n "${MADOS_SIGNING_KEY:-}" ] || die "MADOS_SIGNING_KEY is not set"
[ -n "${MADOS_SIGNING_PASSPHRASE:-}" ] || die "MADOS_SIGNING_PASSPHRASE is not set"
case $bid in *-dirty) die "refusing to publish a build of uncommitted changes ($bid)" ;; esac
grep -qs "use-sigstore-attachments: *true" /etc/containers/registries.d/*.yaml \
    || die "no registries.d entry with use-sigstore-attachments: true (docs/development/publishing.md)"

channel=$(update_tag "$variant")
repo=$UPDATE_IMAGE_REF
work="$OUT/build/publish"
rm -rf "$work"
mkdir -p "$work"
umask 077
trap 'rm -f "$work/signing.key" "$work/passphrase"' EXIT INT TERM
printf '%s\n' "$MADOS_SIGNING_KEY" > "$work/signing.key"
printf '%s' "$MADOS_SIGNING_PASSPHRASE" > "$work/passphrase"
umask 022

# Accept nothing from $repo but images signed with the committed public key.
cat > "$work/verify-policy.json" <<EOF
{
    "default": [{"type": "reject"}],
    "transports": {
        "docker": {
            "$repo": [{
                "type": "sigstoreSigned",
                "keyPath": "$pubkey",
                "signedIdentity": {"type": "matchRepository"}
            }]
        }
    }
}
EOF

announce_sudo
digest=""
for tag in "$channel-$bid" "$channel"; do
    log "pushing $ref to $repo:$tag (signed)"
    $PODMAN push \
        --sign-by-sigstore-private-key "$work/signing.key" \
        --sign-passphrase-file "$work/passphrase" \
        --digestfile "$work/digest" \
        "$ref" "docker://$repo:$tag"
    d=$($SUDO cat "$work/digest")
    [ -z "$digest" ] || [ "$digest" = "$d" ] || die "pushes produced different digests ($digest, $d)"
    digest=$d
done
rm -f "$work/signing.key" "$work/passphrase"

# Pull back through a reject-by-default policy: proves the registry serves
# a signature that the key installed systems carry accepts.
for tag in "$channel-$bid" "$channel"; do
    $PODMAN pull --quiet --signature-policy "$work/verify-policy.json" "$repo:$tag" >/dev/null \
        || die "signature check failed for $repo:$tag"
    log "signature verified: $repo:$tag"
done

printf '%s@%s\n' "$repo" "$digest" > "$OUT/published-ref"
log "published $repo:$channel ($digest); immutable tag $channel-$bid"

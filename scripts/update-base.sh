#!/bin/sh
# make update-base: pins BASE_IMAGE_DIGEST in image/config.env to the digest
# that $BASE_IMAGE:$FEDORA_VERSION points at now. Review and test the change
# (CI image job) like any other commit: a new base is a new operating system.
#   CHECK=1  only report whether the pin is current (exit 1 if not)
set -eu
# shellcheck source=scripts/lib.sh
. "$(dirname "$0")/lib.sh"
need skopeo

tag="$BASE_IMAGE:$FEDORA_VERSION"
# The digest of the multi-arch index, as a pull by tag would resolve it.
latest=$(skopeo inspect --raw "docker://$tag" | sha256sum | cut -d' ' -f1)
case $latest in
    [0-9a-f]*) latest="sha256:$latest" ;;
    *) die "could not read the manifest of $tag" ;;
esac
version=$(skopeo inspect --format '{{index .Labels "org.opencontainers.image.version"}}' "docker://$BASE_IMAGE@$latest" 2>/dev/null || true)

if [ "${BASE_IMAGE_DIGEST:-}" = "$latest" ]; then
    log "base image pin is current: $tag = $latest${version:+ ($version)}"
    exit 0
fi
log "pinned:  ${BASE_IMAGE_DIGEST:-<none>}"
log "current: $latest${version:+ ($version)}"
if [ -n "${CHECK:-}" ]; then
    log "base image has moved; run 'make update-base' to pin the new digest"
    exit 1
fi

env="$ROOT/image/config.env"
grep -q '^BASE_IMAGE_DIGEST=' "$env" || die "$env has no BASE_IMAGE_DIGEST= line"
sed -e "s|^BASE_IMAGE_DIGEST=.*|BASE_IMAGE_DIGEST=$latest|" \
    -e "s|^# tag\. Pinned [0-9-]*: .*|# tag. Pinned $(date -u +%Y-%m-%d): ${version:-$tag}.|" \
    "$env" > "$env.new"
mv "$env.new" "$env"
log "pinned $tag to $latest in image/config.env; build and smoke-test before merging"

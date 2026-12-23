# Publishing signed update images

Installed MadOS systems update with `bootc upgrade` from `UPDATE_IMAGE_REF`
(`image/config.env`, `ghcr.io/madgenius9/mados`). CI publishes there, and
only signed. Design and reasoning: [ADR-004](../architecture/ADR-004-updates.md).

## What happens

On every push to `master` whose VM tests (smoke, rollback, update) pass, the CI `image` job's
**Publish signed image** step runs `make publish`
(`scripts/publish-image.sh`):

1. pushes the image that just passed the smoke test to two tags:
   `<channel>-<build id>` (immutable, e.g. `dev-20261208.0130-3f2a9c1e5b7d`)
   and `<channel>` (moving; what installed systems follow). The channel is
   `dev` for dev-variant images and the product version for release images
   (`update_tag` in `scripts/lib.sh`);
2. signs each push with podman's sigstore signing (`--sign-by-sigstore-private-key`).
   Signatures are stored next to the image in the registry, in cosign's
   layout (`sha256-<digest>.sig`);
3. pulls both tags back through a policy that rejects everything except
   images signed with the committed public key, and fails the job if that
   check fails;
4. writes the published digest to the job summary and `out/published-ref`.

The step logs in to ghcr.io with the workflow's own `GITHUB_TOKEN` (the job
has `packages: write`), so no registry secret is needed.

Until the signing key is set up, the step is skipped with a notice and
nothing is published. Images are never published unsigned.

## One-time setup (repository owner)

Steps 1 to 4 need the owner's own machine and GitHub account; nothing here
can be done from CI or by an assistant, because the private key must never
leave the owner's hands except into GitHub's secret store.

1. **Generate a key pair** on your own computer, with a strong passphrase,
   using either tool (both write the same format):

   ```sh
   skopeo generate-sigstore-key --output-prefix mados-update
   # writes mados-update.private and mados-update.pub
   # or: cosign generate-key-pair   (writes cosign.key and cosign.pub)
   ```

2. **Add two repository secrets** under GitHub → the repository → Settings →
   Secrets and variables → Actions → *New repository secret*:

   | Secret | Value |
   |---|---|
   | `MADOS_SIGNING_KEY` | the whole content of the private key file, including the `-----BEGIN ENCRYPTED ... PRIVATE KEY-----` lines |
   | `MADOS_SIGNING_PASSPHRASE` | the passphrase you chose in step 1 |

3. **Commit the public key** as `image/keys/update-signing.pub` (the path
   is `UPDATE_SIGNING_PUBKEY` in `image/config.env`). From then on every
   image built from the tree requires signed updates.

4. **Keep the private key file offline** (password manager or encrypted
   backup) and delete other copies. `.gitignore` ignores `*.key` and
   `*.private`, and `make test` fails if a private key is anywhere in the
   tree.

5. After the first publish, open the package (GitHub → your profile →
   Packages → `mados` → Package settings) and check that it is linked to
   the repository and that its visibility is **Public**; installed systems
   pull without logging in. The image carries
   `org.opencontainers.image.source`, which links it to the repository.

## Systems installed before the key existed

Images built without `image/keys/update-signing.pub` do not require
signatures (their `/etc/containers/policy.json` is Fedora's default), so
they can still update to the first signed image; from that image on they
require signatures. Systems made from the qcow2 disk image track the local
build (`localhost/mados-dev`); move one to the published channel with
`sudo bootc switch ghcr.io/madgenius9/mados:dev`.

Images built before 2026-12-22 cannot update from Settings (ADR-004,
"Updates from Settings"). Run `sudo bootc upgrade` once on them and restart.

## Rotating or revoking the key

Generate a new pair, replace both secrets and the committed public key in
one pull request. Systems still on older images only accept the old key, so
publish at least one image signed with the old key that carries the new
public key before retiring the old one. If the private key leaks, delete the
secrets at once (publishing stops) and plan the rotation; a leaked key can
sign images that installed systems would accept.

## Base image updates

The base image is pinned by digest (`BASE_IMAGE_DIGEST`). Fedora rebuilds
Kinoite daily, so published images only get base security fixes when the
pin moves: run `make update-base` (or `CHECK=1 make update-base` to only
check), let CI build and smoke-test the pull request, and merge. Aim for at
least weekly while images are published.

# Update signing key

`update-signing.pub` (not committed yet) is the **public** half of the key
that signs the images CI publishes to `UPDATE_IMAGE_REF` (`image/config.env`).
When the file exists, every image built from this tree requires that updates
from that repository carry a valid signature by this key
([ADR-004](../../docs/architecture/ADR-004-updates.md)).

The private key is never committed. It lives only in the GitHub Actions
secrets `MADOS_SIGNING_KEY` and `MADOS_SIGNING_PASSPHRASE`. Setup and key
rotation: [docs/development/publishing.md](../../docs/development/publishing.md).

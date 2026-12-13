# ADR-009: Opt-in AI brain (Claude) for the assistant

- **Status:** Accepted; implemented. Verified against a mock Secret Service
  and a mock of Anthropic's Messages API on a private bus, against a real
  gnome-keyring, and against KDE's own keyring service (ksecretd from the
  pinned Fedora 44 Kinoite base). The TLS connection to the real
  `api.anthropic.com` is verified (it answers a wrong key with 401). A
  request with a real API key is **unverified** (no key in the development
  environment).
- **Date:** 2026-12-13

## Context

The rules provider (ADR-003) only knows fixed phrases: "make it a bit
quieter" or "my headphones aren't working, connect them" are not
understood. ADR-003 planned model providers behind the same `Provider`
trait, with keyring credentials and an explicit opt-in, because requests
then leave the device.

## Decision

- A second provider, **`claude`** (`services/mados-ai/src/brain.rs`), sends
  the typed text to Anthropic's Messages API (`POST /v1/messages`, model
  `claude-opus-5-5`, effort `low`) and gets back exactly one action.
  The answer is constrained by structured output (`output_config.format`,
  a JSON schema of every `Intent` variant plus `none`) and then parsed again
  by `Intent::from_provider_json`, so a model answer passes the same strict
  parser, the same policy table and the same confirmation step as the rules.
  A unit test keeps the schema and the `Intent` enum in step.
- **Interpretation only.** Claude chooses an action; it cannot execute one,
  gets no tools, sees nothing but the user's text, and its words are never
  shown as an answer. Requests to run commands still map to `run_command`,
  which is always denied. Every state change still needs the user's
  confirmation.
- **Off by default.** `~/.config/mados/assistant.toml` holds
  `provider = "rules"` or `"claude"`; only the assistant writes it, when the
  user flips the switch in Settings → Assistant. The Privacy page and the
  Ask bar read the `Local` property, which turns false while the brain is on.
- **The user's own API key, in the user's keyring.** Settings passes the key
  once to `org.mados.Assistant1.SaveApiKey`; mados-ai checks it with
  Anthropic (a free model lookup), then stores it through the freedesktop
  Secret Service API (`services/mados-ai/src/keyring.rs`, attributes
  `xdg:schema=org.mados.Assistant.ApiKey`, `provider=anthropic`). It is never
  written to a file, never logged and never sent back over D-Bus. On Plasma,
  `org.freedesktop.secrets` is served by KDE's ksecretd (KWallet), which is
  not D-Bus activatable under that name; mados-ai starts it through
  `org.kde.secretservicecompat`. A locked or missing wallet shows KWallet's
  own unlock or "new wallet" dialog.
- **Offline fallback.** When Claude cannot answer (no internet, rejected
  key, rate limit, refusal, timeout after 15 s) or finds no action, the
  offline rules answer instead. The last problem is shown in Settings →
  Assistant (`GetBrainStatus`).
- **HTTPS client:** `ureq` with rustls and the system certificate store
  (`rustls-platform-verifier`); the call runs on a blocking thread so the
  assistant's D-Bus interface stays responsive.
- Refusals: requests opt into server-side fallback (`fallbacks: "default"`,
  beta `server-side-fallback-2026-07-01`), so if the model declines, the API
  retries on another model in the same call. A final refusal falls back to
  the rules.

New D-Bus members on `org.mados.Assistant1` (session bus, same user):
`GetBrainStatus() → s`, `SaveApiKey(s) → s`, `ForgetApiKey() → s`,
`SetBrainEnabled(b) → s`, each returning JSON `BrainStatus`
(`crates/mados-api`); refusals are D-Bus errors with a readable message.

## Consequences

- Everyday sentences work when the user opts in; nothing changes for
  everyone else.
- Each request costs the user a little on their Anthropic account and takes
  a network round trip (seconds); the offline rules stay instant.
- Any program of the same user can call these methods, as it could read the
  keyring directly; they grant nothing beyond the user's own rights.
- Free-form answers from the model (general questions) are not shown; that
  would be a separate decision.

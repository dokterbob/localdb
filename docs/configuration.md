# Configuration Reference

localdb is configured through a single YAML file. This document covers every field, platform
defaults, config lookup rules, and validation behaviour. For the ownership model and design
rationale, see
[specs/03-config.md](https://github.com/dokterbob/localdb/blob/main/specs/03-config.md).

---

## Locating the config file

localdb resolves its config file in this order (first match wins):

1. `--config <PATH>` flag on any command
2. `LOCALDB_CONFIG` environment variable
3. Platform default (see table below)

```
localdb --config ~/myproject/localdb.yaml status
LOCALDB_CONFIG=~/myproject/localdb.yaml localdb status
```

**Platform default config paths:**

| Platform | Default path                                                                           |
| -------- | -------------------------------------------------------------------------------------- |
| macOS    | `~/Library/Application Support/localdb/config.yaml`                                    |
| Linux    | `$XDG_CONFIG_HOME/localdb/config.yaml` (falls back to `~/.config/localdb/config.yaml`) |

Whichever path this resolves to, it's created automatically the first time you run a command against
it if nothing is there yet (see [Config is created for you](#config-is-created-for-you) below) —
`localdb init` writes to the same resolved path explicitly, if you'd rather run it up front. The
config location and the data directory are **independent** — the config file does not have to live
inside the data directory. See `paths.data` below.

---

## Config is created for you

You don't need to run anything before using localdb. The first time you run almost any command —
`search`, `status`, `store add`/`remove`/`list`, `source add`/`list`/`remove`, `index`, `mcp`, or
`serve` — and no config file exists yet at the resolved path, localdb writes one automatically,
along with the data/models/logs directories and a store named `default`. `localdb init` still exists
as an explicit, idempotent step if you'd rather set things up first (see [cli.md](cli.md)); it's
optional, and running it again is always safe.

This only happens the _first_ time: if a config file already exists — even a malformed one — it is
left untouched, and normal validation runs against it as usual (see
[Validation errors](#validation-errors) below).

The generated `config.yaml` is a commented template (`core/src/config/config.template.yaml` in the
source tree), not a bare 3-line stub. It looks like this in full:

```yaml
# yaml-language-server: $schema=https://raw.githubusercontent.com/dokterbob/localdb/main/schema/config.schema.json
#
# localdb configuration — generated automatically on first run.
# Full reference: docs/configuration.md
#
# Every key below is optional except `version`. Unknown keys are a hard
# error (typos are caught, not silently ignored).
# `$schema` (above and below) enables autocomplete/inline validation in any
# editor speaking the yaml-language-server protocol (VS Code + "YAML"
# extension, Zed, most LSP-aware editors).

version: 1
$schema: https://raw.githubusercontent.com/dokterbob/localdb/main/schema/config.schema.json

# --- HTTP daemon (`localdb serve`; values below are the defaults) ---
server:
  bind: 127.0.0.1 # loopback only; set to 0.0.0.0 to listen on all interfaces
  port: 7700 # set to 0 to let the OS assign an ephemeral port
  job_workers: 1 # daemon job-queue workers; jobs for the same store never run concurrently
  # abuse_limits:   # limits on the public, unauthenticated auth routes (see below)
  #   enable: true                  # a direct loopback peer not itself a trusted proxy is exempt
  #   max_dynamic_clients: 1000     # POST /register cap; the built-in localdb-cli client is exempt
  #   unused_client_ttl_secs: 86400 # how long an unused registration may sit before it's prunable
  #   requests_per_second: 5        # per-client-IP token bucket across the public auth routes
  #   burst: 20

# --- Path overrides (optional; platform defaults apply to omitted keys) ---
# paths:
#   data: ~/localdb/data      # unified database (localdb.db)
#   models: ~/localdb/models  # embedding model cache
#   logs: ~/localdb/logs      # structured log output

# --- Global indexing policy: inherited by every store unless overridden.
#     Chunking + embedding + parsers version together; changes trigger
#     reindexing of affected stores. ---
defaults:
  indexing:
    chunking:
      preset_overrides: {} # per-source-kind tweaks; see specs/04-search-pipeline.md
    embedding:
      model: pplx-embed-context-v1-0.6b # context-aware late-chunking, local, MIT-licensed
      provider: local # local (auto CoreML/ONNX) | openai-compatible | perplexity | voyage
      # `local` (default): downloads ~706 MB from HuggingFace on first use,
      #   no API key required. Smaller alternative: model: bge-small-en-v1.5.
      # Hosted: provider: perplexity, model: pplx-embed-context-v1 —
      #   requires a `providers:` entry below with api_key_env set.
    parsers: [pdf, epub, office, html, markdown, plaintext] # tried in order; order is load-bearing
# --- External embedding providers (optional; OpenAI-compatible API) ---
# providers:
#   - name: my-ollama              # referenced by defaults.indexing.embedding.provider
#     kind: openai-compatible      # openai-compatible | perplexity | voyage
#     base_url: http://localhost:11434/v1
#     api_key_env: OLLAMA_KEY      # env var holding the key — secrets are never inlined

# --- Outbound HTTP policy (optional; applies to file/URL/feed fetches) ---
# http:
#   user_agent: ~             # ~ = localdb/<version> (+https://github.com/dokterbob/localdb)
#   max_retries: 3            # retries for a rate-limited/transient-error response before giving up
#   rate_limit:
#     requests_per_second: 1  # per public destination host; loopback/LAN hosts are exempt
#     burst: 4                # token-bucket burst capacity above the sustained rate
```

`version: 1` is the only required field; every other key shown above is already at its default
value, spelled out for discoverability rather than left implicit. See
[specs/03-config.md §8](https://github.com/dokterbob/localdb/blob/main/specs/03-config.md#8-config-file-generation-and-schema)
for the full generation and schema design.

---

## Editor integration (`$schema`)

The generated config carries a schema reference in two forms, both pointing at the same URL:

```yaml
# yaml-language-server: $schema=https://raw.githubusercontent.com/dokterbob/localdb/main/schema/config.schema.json
# ... (header comments and `version: 1` omitted) ...
$schema: https://raw.githubusercontent.com/dokterbob/localdb/main/schema/config.schema.json
```

- The **modeline** (first line, `# yaml-language-server: $schema=...`) is read by the
  `yaml-language-server`-based ecosystem: VS Code's "YAML" extension (redhat.vscode-yaml), Zed, and
  most other LSP-backed editors. It works even for tooling that doesn't otherwise inspect a YAML
  document's own keys.
- The **`$schema:` key** is the same URL as a regular top-level property, for tooling that reads a
  document's own `$schema` field instead of (or in addition to) the modeline convention. localdb
  accepts and ignores this key semantically — it exists purely for editor tooling.

Either form gets you autocomplete, inline validation, and hover documentation (pulled from the same
Rust doc comments this reference page is written from) as you edit `config.yaml`. The schema itself
is published at `https://raw.githubusercontent.com/dokterbob/localdb/main/schema/config.schema.json`
— a live reference to `main`, not a per-release pin — and versions itself on the config's own
`version` field, so an editor rejects an unsupported `version` in the same place the loader would.

---

## Full field reference

### `version` (required)

```yaml
version: 1
```

Must be the integer `1`. Any other value (including a missing key) is a validation error. Breaking
schema changes will increment this value; the loader will migrate in-memory and log a deprecation
note without rewriting your file.

---

### `server`

Controls the HTTP daemon started by `localdb serve`.

```yaml
server:
  bind: 127.0.0.1 # interface to listen on (default: 127.0.0.1)
  port: 7700 # port (default: 7700)
  job_workers: 1 # daemon job-queue workers (default: 1)
  abuse_limits:
    enable: true # master switch for every limit in this section (default: true)
    max_dynamic_clients: 1000 # POST /register cap (default: 1000)
    unused_client_ttl_secs: 86400 # unused-registration prune/eviction threshold, seconds (default: 24h)
    requests_per_second: 5 # per-client-address token bucket (default: 5)
    burst: 20 # token-bucket burst capacity (default: 20)
    trusted_proxies: [] # peers whose X-Forwarded-For is honored (default: none)
```

| Field         | Default     | Notes                                                                                                                                                 |
| ------------- | ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| `bind`        | `127.0.0.1` | Set to `0.0.0.0` to listen on all interfaces                                                                                                          |
| `port`        | `7700`      | Set to `0` to let the OS assign an ephemeral port                                                                                                     |
| `job_workers` | `1`         | Number of parallel ingestion job workers (min `1`). Different stores run concurrently up to this many workers; same-store jobs are always serialized. |

> **Experimental:** the HTTP daemon is an early preview. It opens the same unified database
> (`<data_dir>/localdb.db`) as the CLI, so CLI-indexed data IS visible, and `POST /v1/jobs` runs
> real ingestion through an async job queue. See [Daemon limitations](#daemon-limitations).

#### `server.abuse_limits`

Limits on the daemon's public, unauthenticated auth routes (`/authorize`, `/join`, `/token`,
`/revoke`, `/register`, `/v1/invites/redeem`, `/v1/invites/requests/{id}/poll`) — the
`/.well-known/*` discovery documents are never limited.

| Field                    | Default | Notes                                                                                                                                                                                                                                   |
| ------------------------ | ------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `enable`                 | `true`  | Master switch for this whole section — registration cap/TTL/eviction and the rate limit alike. A direct loopback peer that is not itself a trusted proxy is exempt from the rate limit regardless; see below for what counts as exempt. |
| `max_dynamic_clients`    | `1000`  | Cap on dynamically registered OAuth2 clients (`POST /register`). The built-in `localdb-cli` client never counts.                                                                                                                        |
| `unused_client_ttl_secs` | `86400` | How long an unused registration (no authorization ever completed) may sit before it becomes eligible for pruning/eviction (must be between `1` and `315360000`, 10 years).                                                              |
| `requests_per_second`    | `5`     | Per-client-address sustained request rate across the limited routes (integer; must be `>= 1`)                                                                                                                                           |
| `burst`                  | `20`    | Token-bucket burst capacity above the sustained rate (integer; must be `>= 1`)                                                                                                                                                          |
| `trusted_proxies`        | `[]`    | IP addresses/CIDR ranges this daemon forwards from — see below. Each entry must parse as an address or CIDR range.                                                                                                                      |

At or past the registration cap, `POST /register` evicts exactly as many of the oldest dynamically
registered clients that have never completed an authorization as it takes to land the table at the
cap once the new registration is inserted, rather than refusing outright, so a registration flood
can't lock out every other registration by filling every slot. If fewer unused clients exist than
that — every remaining slot is held by a client with a completed authorization — it refuses instead
of evicting anything at all. Trade-off: a client that registered but hasn't yet started
authorization can be evicted this way and must register again.

Over the limit: `429` with `Retry-After`. `/token` and `/register` keep their existing OAuth-style
error body (`error: "temporarily_unavailable"` for both); every other limited route uses the
daemon's standard `{"code", "message"}` shape.

**Address resolution and `trusted_proxies`:** the rate limiter keys on the real TCP peer address,
unless that peer is listed in `trusted_proxies`, in which case the client address is instead taken
from the `X-Forwarded-For` header (only this header — RFC 7239's `Forwarded: for=` is not accepted),
walked right to left and skipping any entry that is itself a trusted proxy. The **loopback exemption
applies only to a direct peer that is not itself a trusted proxy** — an address `X-Forwarded-For`
names is rate-limited like any other client even if it happens to be `127.0.0.1`, and a trusted
proxy whose header resolves to nothing usable (missing, empty, non-UTF-8, every hop malformed, or an
entirely-trusted chain) is rate-limited under the proxy's own address rather than treated as exempt.
A hop that doesn't parse as a bare IP address ends resolution outright — it is never skipped past in
favor of an earlier, possibly attacker-controlled hop; no `ip:port`/`[ipv6]:port` normalization is
attempted. Without a configured trusted proxy, every client behind a reverse proxy shares the
proxy's own address, exactly as before. **Listing a proxy that does not itself overwrite or
correctly append `X-Forwarded-For` lets any client spoof its own address — only list proxies you
control and that set the header correctly.** The trust/loopback checks and the limiter's bucket key
both normalize IPv4-mapped IPv6 addresses to their IPv4 form first; a genuine (non-mapped) IPv6
address is additionally keyed on its /64 network prefix (not the full address), since an ISP
commonly delegates an entire /64 to one customer. Because of that normalization, `trusted_proxies`
rejects an IPv4-mapped IPv6 entry (`::ffff:a.b.c.d`, bare or as a CIDR range) at load time — write
the plain IPv4 form instead, since the mapped form could never match the normalized peer address
anyway. **An IPv4 range never matches an IPv6 peer, and an IPv6 range never matches an IPv4 peer** —
`::/0` does not cover an IPv4 peer, and `0.0.0.0/0` does not cover an IPv6 one. An operator who
means "trust every peer" must list both `0.0.0.0/0` and `::/0` — listing only one silently leaves
every peer of the other family untrusted. A proxy of that family then resolves as a direct peer
instead of a trusted one: if it runs on loopback it is exempt from the rate limit, its
`X-Forwarded-For` is never consulted, and everything it forwards is exempt along with it. See
[specs/05-surfaces.md §3.1](https://github.com/dokterbob/localdb/blob/main/specs/05-surfaces.md#31-authentication)
for the full behavior.

---

### `http`

Outbound HTTP policy for file/URL/feed fetches: retry, `Retry-After` handling, and per-host pacing
(issue #207). Sits outside `defaults.indexing`, so changing it never touches a store's
`policy_version` and never triggers a reindex.

```yaml
http:
  user_agent: ~ # ~ = localdb/<version> (+https://github.com/dokterbob/localdb)
  max_retries: 3 # retries for a rate-limited/transient-error response before giving up
  rate_limit:
    requests_per_second: 1 # per public destination host; loopback/LAN hosts are exempt
    burst: 4 # token-bucket burst capacity above the sustained rate
```

| Field                            | Default | Notes                                                                                                                          |
| -------------------------------- | ------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `user_agent`                     | `~`     | `~`/omitted means `localdb/<version> (+https://github.com/dokterbob/localdb)`                                                  |
| `max_retries`                    | `3`     | Retries for a 429/408/5xx response or a network timeout/connect failure before giving up; other 4xx statuses are never retried |
| `rate_limit.requests_per_second` | `1`     | Sustained requests per second to a single public destination host (integer; must be `>= 1`)                                    |
| `rate_limit.burst`               | `4`     | Token-bucket burst capacity above the sustained rate (integer; must be `>= 1`)                                                 |

Loopback and private/link-local destination hosts (a `url` source or a feed's own URL pointed at a
homelab or LAN service) are exempt from `rate_limit` pacing — they're operator-owned, so pacing them
protects against nothing. Retry still applies to them. Hosted embedding providers (`embed`) get
retry and `Retry-After` handling from the same layer but no proactive pacing — a deliberate choice,
since they're paid APIs the operator already controls the request rate to.

A `Retry-After` header is honored up to 30 s inline (a larger value gives up on the current document
with `rate_limited` rather than blocking the job); it's also recorded as that host's pacing cooldown
(capped at 60 s) regardless, so a server's own guidance still shapes the rate of later requests even
when the current document didn't wait for it.

---

### `paths`

All path overrides are optional. Platform defaults apply to any key you omit.

```yaml
paths:
  data: ~/localdb/data # unified database (localdb.db), unix socket
  models: ~/localdb/models # embedding model cache
  logs: ~/localdb/logs # structured log output
```

**Platform defaults:**

| Item                            | macOS                                         | Linux                             |
| ------------------------------- | --------------------------------------------- | --------------------------------- |
| Data (unified database, socket) | `~/Library/Application Support/localdb/data/` | `$XDG_DATA_HOME/localdb/`         |
| Model cache                     | `~/Library/Caches/localdb/models/`            | `$XDG_CACHE_HOME/localdb/models/` |
| Logs                            | `~/Library/Logs/localdb/`                     | `$XDG_STATE_HOME/localdb/logs/`   |

Tilde expansion (`~`) is supported.

---

### `defaults`

Global indexing policy inherited by every store that does not override it.

```yaml
defaults:
  indexing:
    chunking:
      preset_overrides: {} # per-source-kind tweaks; see specs/04-search-pipeline.md
    embedding:
      provider: local # local | local-coreml | local-onnx | openai-compatible | perplexity | voyage
      model: pplx-embed-context-v1-0.6b
```

> **Default embedder:** `provider: local`, `model: pplx-embed-context-v1-0.6b`. `local` auto-picks a
> backend: CoreML (ANE/GPU) on Apple Silicon macOS builds, ONNX (CPU) elsewhere. Intel Macs (source
> builds only) have no ONNX backend, so `local` has no fallback there, `local-onnx` is unavailable,
> and CoreML is unverified. See
> [specs/03-config.md §7](https://github.com/dokterbob/localdb/blob/main/specs/03-config.md#7-local-embedding-provider-selection-local--local-coreml--local-onnx)
> to force one explicitly with `local-coreml`/`local-onnx`. The first indexing or search operation
> (including `source add`'s auto-index) downloads the model (~706 MB) from the public HuggingFace
> repo `perplexity-ai/pplx-embed-context-v1-0.6b` — no API key required. The model is cached under
> `paths.models` for subsequent runs. Alternative local model: `bge-small-en-v1.5` (384-dim, much
> smaller). Hosted alternatives: `provider: perplexity` or `provider: voyage` (both require an API
> key) or `provider: openai-compatible`.

---

### `providers`

Optional external embedding endpoints (OpenAI-compatible API).

```yaml
providers:
  - name: my-ollama
    kind: openai-compatible
    base_url: http://localhost:11434/v1
    api_key_env: OLLAMA_KEY # name of the env var that holds the key
```

| Field         | Description                                                        |
| ------------- | ------------------------------------------------------------------ |
| `name`        | Reference name used in `defaults.indexing.embedding.provider`      |
| `kind`        | Provider type: `openai-compatible`, `perplexity`, or `voyage`      |
| `base_url`    | Base URL of the API endpoint                                       |
| `api_key_env` | Environment variable that holds the API key (never inline the key) |

Secrets must come from the environment. See
[specs/03-config.md §6](https://github.com/dokterbob/localdb/blob/main/specs/03-config.md#6-secrets).

---

## Config vs. runtime state

The YAML config file covers static settings: paths, server bind, embedding defaults, and providers.
Stores and sources are managed exclusively via the CLI (`localdb store add`, `localdb source add`)
or HTTP API — no store declarations in YAML are supported. The unified database
(`<data_dir>/localdb.db`) is the single source of truth for all stores and sources.

For full details, see
[specs/03-config.md §3](https://github.com/dokterbob/localdb/blob/main/specs/03-config.md#3-store-and-source-management).

---

## Validation errors

localdb validates the config file at startup and exits with code `2` on any error. Error messages
include a precise location.

**Unknown top-level key:**

```
error: invalid config: unknown field `bogus_key`, expected one of `version`, `$schema`, `server`,
`paths`, `defaults`, `providers`, `http` at line 2 column 1
```

Unknown keys are a hard error, not a warning — they catch typos before they silently take no effect.

**Wrong or missing version:**

```
error: invalid config: unsupported config version 2; only version 1 is supported.
Hint: add `version: 1` at the top of your config file.
```

**Missing required field in a source:**

```
error: invalid config: stores[0].sources[0].root: required for kind 'path'
```

**File is not valid YAML:**

```
error: invalid config: invalid type: map, expected field identifier at line 1 column 2
```

**Missing config file:**

```
error: invalid config: cannot read config file '/path/to/config.yaml':
No such file or directory (os error 2)
```

---

## Daemon limitations

The HTTP daemon (`localdb serve`) is an **experimental preview** in v1. Key limitations:

- **`POST /v1/jobs` runs real ingestion**, through an async job queue with a configurable worker
  pool (`server.job_workers`, default 1) and a per-store in-flight guard — jobs for different stores
  run concurrently up to `server.job_workers` workers, while same-store jobs are always serialized
  (a second submission for a store already running gets `index_in_progress`, 409). `localdb index`
  submits a job and attaches to its live progress (`GET /v1/jobs/{id}/events`, SSE, falling back to
  polling) whenever a daemon is running, with output identical to embedded mode; concurrent writers
  (CLI and daemon alike) serialise via SQLite WAL + `busy_timeout=5000`. Daemon-side reads
  (`/v1/search`, `/v1/documents/{id}`, `/v1/status`) see the same data.
- **Discovery files outlive the daemon.** A daemon stopped by a signal leaves
  `<data_dir>/daemon.sock` and `daemon.url` behind. The next command that looks for a daemon removes
  them if nothing accepts a connection at the recorded URL; see
  [Leftover `daemon.sock` / `daemon.url`](http-api.md#leftover-daemonsock--daemonurl).

---

## Annotated complete example

The following config is a valid, verified example that localdb parses without error.

```yaml
version: 1

# --- Server (HTTP daemon, experimental) ---
server:
  bind: 127.0.0.1
  port: 7700
  job_workers: 1

# --- Data paths (all optional; platform defaults used for any omitted key) ---
paths:
  data: ~/localdb/data
  models: ~/localdb/models
  logs: ~/localdb/logs

# --- Global indexing defaults (inherited by all stores) ---
# The default local model is downloaded (~706 MB) on first use (indexing, search, or
# source add's auto-index).
defaults:
  indexing:
    chunking:
      preset_overrides: {}
    embedding:
      provider: local
      model: pplx-embed-context-v1-0.6b

# --- External embedding providers (optional) ---
# Secrets must come from environment variables, never be inlined.
providers:
  - name: my-ollama
    kind: openai-compatible
    base_url: http://localhost:11434/v1
    api_key_env: OLLAMA_KEY

# --- Outbound HTTP policy (optional; retry + per-host pacing for file/URL/feed fetches) ---
http:
  user_agent: ~
  max_retries: 3
  rate_limit:
    requests_per_second: 1
    burst: 4
```

For design decisions behind each section, see
[specs/03-config.md](https://github.com/dokterbob/localdb/blob/main/specs/03-config.md).

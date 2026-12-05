# Spec 05 — Surfaces: CLI, HTTP API, MCP

> Status: accepted draft, revised 2026-08-12. All three surfaces sit on the same `core`
> ([01-architecture.md](01-architecture.md) §1) and return the same Citation shape
> ([02-domain-model.md](02-domain-model.md) §6) and error taxonomy (§5).

## 1. Process-model behavior shared by CLI and MCP

Every command/tool first probes the daemon socket ([01-architecture.md](01-architecture.md) §3):
daemon present → thin client over its HTTP API; absent → embedded mode (open store in-process). The
client's base URL for the HTTP API comes from the daemon's recorded discovery URL (§3), not a
hardcoded default, so this works for any configured bind address or port. The behavior difference
per command is noted below; users should rarely need to care.

## 2. CLI

Single binary, subcommand tree. Global flags: `--config`, `--json`, `--store <name>` (repeatable).

| Command                                                                                                                                                                            | Purpose                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | Daemonless (embedded)                                                                                                             | Daemon-attached                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `init [--download-model]`                                                                                                                                                          | Optional bootstrap: scaffolds config + data/models/logs dirs and prints every resolved path, ensures a `default` store exists (skipped with a warning if the database cannot be opened — e.g. it needs a schema migration), and with `--download-model` prepares the configured embedder now instead of on the first `index`/`search`. Every other command except `db status`/`migrate`/`downgrade`/`vacuum` scaffolds implicitly on first use (§2.5) — `init` is **never a prerequisite**. Not store-scoped, `-s` is rejected, exit 2 (§2.2)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | full                                                                                                                              | n/a (never contacts the daemon)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `serve`                                                                                                                                                                            | Run the daemon (HTTP API, scheduled refresh, socket); serves every store regardless, so `-s` is rejected, exit 2 (§2.2)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | becomes the daemon                                                                                                                | error `daemon_running`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `mcp`                                                                                                                                                                              | Run MCP server on stdio; exposes all stores if `-s` is omitted, and `-s` genuinely narrows the exposed set in **both** modes (§4.2)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | embedded core                                                                                                                     | thin client                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `status`                                                                                                                                                                           | Stores, resource/chunk counts, policy staleness, daemon state, unified database file size and largest tables (§2.4); all stores if `-s` is omitted (§2.2)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | reads directly                                                                                                                    | queries daemon                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `store add/list/remove`                                                                                                                                                            | Manage runtime-owned stores; `list` spans all stores if `-s` is omitted, `add`/`remove` name their store as an argument so `-s` is rejected, exit 2 (§2.2)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | direct write                                                                                                                      | routed to daemon                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `source add/list/remove`                                                                                                                                                           | Manage sources on a store; `list` and `remove <ULID>` span all stores if `-s` is omitted, `add` defaults to the store named `default` (exit 2 if absent), `remove <path\|url>` requires `-s` (§2.2)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | direct write                                                                                                                      | `add`/`list`/`remove` all routed to daemon                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `add <path\|url>...`                                                                                                                                                               | Alias for `source add` — add one or more sources to a store; same `default`-store rule as `source add` (§2.2)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | direct write                                                                                                                      | routed to daemon                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `document list [--store S]... [--source ID]`                                                                                                                                       | List documents across stores; all stores if `-s` is omitted, `-s` is a filter (§2.2); `--source` narrows to one source's documents; a store-name column appears whenever more than one store is in scope                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | direct read                                                                                                                       | `GET /v1/stores/{name}/documents` per resolved store                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `document get <id> [--store S]... [--text]`                                                                                                                                        | Look up one document by id; identity + metadata by default, `--text` appends the reconstructed full text (`--json` always includes it); unknown id is exit 3; `-s` resolves 0/1/many against the id's owning store (§2.2)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | direct read                                                                                                                       | `GET /v1/documents/{id}?store=` (repeatable)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `index [--store S]... [--source ID] [--strict] [--delete] [--refetch]`                                                                                                             | One-shot scan & index; submits an `IndexJob` per resolved store through the shared async job engine (`server::job_exec::run_job`); all stores if `-s` is omitted (§2.2); `--delete` works in both modes; `--refetch` bypasses the feed entry recheck gate's floor check and suppresses that run's feed-document validators (same effect as a `feed_inputs_digest` mismatch — [02-domain-model.md](02-domain-model.md) "Partial entry passes withhold the validators too"), forcing a full re-check of a feed source's entries even when nothing looks stale; a no-op for `file`/`url` sources; works identically in both modes ([04-search-pipeline.md](04-search-pipeline.md) §1 "Recheck gate")                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | submits to a local, in-process job queue; live progress to stderr as the job's own progress events arrive                         | submits `POST /v1/jobs` (with `deletion_policy`, `refetch`), then attaches via `GET /v1/jobs/{id}/events` (SSE) for live progress, falling back to polling `GET /v1/jobs/{id}` every 500ms if the stream can't be established or drops; identical summary/`--json`/`--strict` output to embedded mode either way                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `search <query>... [--limit N] [--content-length N] [--path P] [--mime M] [--added-after/-before] [--updated-after/-before] [--modified-after/-before] [--document-after/-before]` | Hybrid search with citations; `--content-length` is a **soft cap** on human-readable snippet chars (default 1000; JSON output always full text) — see §4 for the snapping behavior shared with MCP; the ten filter flags build a `core::SearchFilters` (§4 of [04-search-pipeline.md](04-search-pipeline.md)) and are identical across CLI, HTTP, and MCP — a resource with no value on a filtered date axis is excluded regardless of the bound, and a resource carries a `--document-*` date only when its source supplied one (HTML, Markdown front matter, Office, PDF `/CreationDate`/XMP, and feed `published`/`updated` all can; plain text cannot)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | embedded read                                                                                                                     | via API                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `db status`                                                                                                                                                                        | Inspect schema state: current version, head version, pending/unsupported steps. Never refuses, even on a store newer than the binary; not store-scoped, `-s` is rejected, exit 2 (§2.2)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | reads directly                                                                                                                    | error `daemon_running`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `db migrate`                                                                                                                                                                       | Apply pending migrations with per-step progress; legacy v1–v3 rebuild and any other destructive step require confirmation; prints a `localdb index` hint when a weight-class-3 migration ran; not store-scoped, `-s` is rejected, exit 2 (§2.2)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | direct write                                                                                                                      | error `daemon_running`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `db downgrade [--to N]`                                                                                                                                                            | Reverse migrations down to version `N` (default: one step) using stored down-SQL; requires confirmation; refuses cleanly on a step with `down_unsupported_reason`; not store-scoped, `-s` is rejected, exit 2 (§2.2)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | direct write                                                                                                                      | error `daemon_running`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `db vacuum`                                                                                                                                                                        | Reclaim disk space a prior migration or bulk delete freed onto SQLite's free list but never returned to the file (e.g. after `db migrate` runs the v6 `shrink_vector_index` step) by running `VACUUM`; data-preserving, no confirmation prompt, but warns that it needs roughly the store's current size again in free disk space and can take minutes on a large store; not store-scoped, `-s` is rejected, exit 2 (§2.2)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | direct write                                                                                                                      | error `daemon_running`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `job cancel <id>`                                                                                                                                                                  | Request cancellation of a queued or running job on a daemon's job queue (issue #218); daemon-only — no embedded equivalent, so it always requires a running daemon and `-s` is rejected, exit 2 (§2.2). Exit 0 cancellation requested (`202` + the job's snapshot), exit 3 unknown job id, exit 4 job already reached a terminal state                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | n/a — exit 5 (`daemon_unreachable`) without a running daemon                                                                      | `DELETE /v1/jobs/{id}`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `job list`                                                                                                                                                                         | List every job on a daemon's job queue, regardless of state or store; daemon-only like `job cancel` — `-s` is rejected, exit 2 (§2.2). Table columns: id, store, state, error_code, created_at; `--json` emits the raw `IndexJob[]` array `GET /v1/jobs` returns                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | n/a — exit 5 (`daemon_unreachable`) without a running daemon                                                                      | `GET /v1/jobs`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `completions <shell>`                                                                                                                                                              | Generate a shell completion script on stdout (`bash`, `zsh`, `fish`, `elvish`, `powershell`); pure codegen — no config load, no daemon probe, works before `init`. Unknown shell is a usage error, exit 2. Also the entry point Homebrew's `generate_completions_from_executable` calls at install time                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | full (no config/store needed)                                                                                                     | same (never contacts the daemon)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `login [--invite <token>] [--name <name>]` / `logout`                                                                                                                              | Authenticate against a daemon and cache the resulting token, or revoke and clear it. `login` without `--invite` drives the first-party OAuth2 authorization-code + PKCE flow (§3.1, "First-party login"): it prints the sign-in URL to stderr, opens it in a browser (`--no-browser` skips only the opening), and completes from whichever valid result arrives first — the browser's redirect on a loopback listener, or the redirect URL or bare code pasted at the terminal prompt; `login --invite <token>` (T6) redeems the invite directly against `POST /v1/invites/redeem` instead — no browser round trip; both paths take the daemon from `--url`, else `LOCALDB_DAEMON_URL` (neither needs a `config.yaml` to exist), else discovery; argv is visible to other local users (`ps`), so `--invite -` reads the token from the first line of stdin instead (on a terminal it prompts on stderr and reads without echo, so the token never shows on screen; from a pipe it takes the first line; an empty line is exit 2); `--url` (on `login` and `logout`) must be an absolute `http`/`https` URL with no user info, query or fragment — otherwise exit 2, before anything is printed or requested, with an error that does not repeat the URL; a failed `/token` exchange is described from its OAuth `error` code only, never the server's `error_description`; user names echoed to the terminal (here, `user list`, `invite requests`) have control characters escaped; `--invite` conflicts with `--no-browser` at the clap level (exit 2), since it takes a wholly separate path the flag doesn't apply to. There is no `--setup-code` flag (passing one is a usage error, exit 2): the setup code is entered only on the browser consent page. `--name` sets the requested user name (default: the OS login name, `$USER`/`%USERNAME%`). Before either path starts, `login` checks that `credentials.json`, if present, is readable and parses (missing is fine; unreadable/malformed fails immediately, exit 2, naming the file) — otherwise a malformed file would only surface after the flow had already consumed a one-time authorization code, setup code, or invite use; the check does not prove the final write will succeed | n/a — there is no auth to log into without a daemon (§3.1)                                                                        | `login` (no `--invite`) exchanges credentials via `/token` and writes `credentials.json` (§6, [03-config.md](03-config.md) §6); `login --invite`: `open`-mode invites persist the redeemed API key immediately; `closed`-mode invites print a "waiting for admin approval" message and poll `POST /v1/invites/requests/{id}/poll` (1s interval) until an admin approves (credential persisted) or denies (clear error, non-zero exit) — waiting for the decision itself has no deadline (approval is a human action), but a `429` from the daemon's per-address rate limiter (§3.1), or a `503` with `Retry-After` from its in-flight cap, is treated as "sleep `Retry-After`, clamped to between the poll interval and 60s, and keep polling", and the loop gives up with a retryable `unavailable`-class error after 20 consecutive such responses rather than extending that wait forever; either path then looks up `GET /v1/auth/me` using the bearer that same login flow just obtained (never a credential re-resolved from `ctx`/the environment, which could belong to a different user) and reports `Logged in to {base_url} as '{name}' ({role}).`; this lookup is best-effort — the credential is already cached by the time it runs, so a failure (timeout, error status, malformed body) warns on stderr and falls back to `Logged in to {base_url}.` rather than exiting non-zero (`--json` adds `name`/`role` alongside `status`/`base_url`, `null` on lookup failure); `logout` calls `/revoke` (refresh token first) and clears the cached entry only on success; a `429` is resent after its `Retry-After` (clamped to 1–60s) within one 60s logout deadline, which also bounds every `/revoke` request in flight; other failures, or a deadline reached, retain it for retry — still rate-limited at the deadline exits 5 (`rate_limited`), anything else 1 or 5 as classified |
| `user add\|list\|remove\|set-role`                                                                                                                                                 | Manage user accounts (admin only)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | direct write/read against the unified DB's `users` table — the recovery path when the daemon is unreachable or auth is locked out | routed to daemon, requires an admin bearer token; `user add` also accepts a `--direct-db` flag to bypass a running daemon for lockout recovery                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `key create\|list\|revoke`                                                                                                                                                         | Manage API keys (`auth_tokens` rows with `kind='api_key'`) for the caller or, as admin, another user                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | direct write/read                                                                                                                 | routed to daemon; managing another user's key requires admin (minting your _own_ key is always allowed); `key create` also accepts `--direct-db`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `store grant\|revoke`                                                                                                                                                              | Grant/revoke a member's read access to a `shared` store (D7); rejected on `private` stores                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | direct write                                                                                                                      | routed to daemon, admin only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `invite create\|list\|revoke\|requests\|approve\|deny`                                                                                                                             | Manage invites and pending access requests (admin only, T6) — §3.1's invite route table                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | direct write                                                                                                                      | routed to daemon, admin only                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |

Output: human-readable by default (citations as `uri:heading_path` + snippet), `--json` emits the
canonical structures for scripting. The CLI is **command-oriented**; interactive browse is a roadmap
item with the web UI.

**stdout/stderr contract (issue #260).** In `--json` mode, stdout is the _only_ channel guaranteed
to be pure, parseable JSON — on success (the command's own output) and on every failure localdb
itself raises (`{"error": <code>, "message": <text>}`, written by `cli::normalize::exit_err`, or the
richer partial-results shape in §2.2 for a multi-item batch). stderr carries diagnostics only —
progress lines, warnings — in both human and `--json` modes, and is never a promised source of
structured data; a caller must not parse it. This holds regardless of what emits to stderr (a
local-model download's progress bar included), because nothing there is ever expected to be
machine-readable in the first place. Two argument-parsing outcomes sit outside the envelope, in
`--json` mode as much as without it, because they are resolved before any localdb code runs: a
malformed invocation (unknown subcommand, missing argument, bad enum value) prints clap's usage text
to stderr with empty stdout and exit 2, and `--help` / `--version` print human-readable text to
stdout with exit 0.

**`search` query argument parsing (issue #224).** `search` accepts its query as one or more
positional words, which may be given unquoted (`localdb search rank fusion`, not
`localdb search "rank fusion"`). Option flags (`--limit`, `--content-length`, `--store`/`-s`,
`--json`, …) may be interleaved before or after the query words — both
`localdb search --limit 5 rank fusion` and `localdb search rank fusion --limit 5` parse identically.
A token that looks like a flag but is not one clap recognizes is a usage error, exit 2, per the
argument-parsing outcome above — it is never silently absorbed into the query text. `--` forces
every token after it to be treated as literal query text, including tokens that would otherwise look
like flags; this is the escape hatch for a query word that legitimately begins with `-` (e.g.
`localdb search -- -5 degrees`).

**Daemon-routed-first, direct-DB fallback (T5):** `user`, `key`, and `store grant/revoke` follow the
same pattern as `store add/list/remove` (§2 above): when a daemon is reachable, the request goes
over HTTP with the caller's bearer — admin where the route requires it ([§3.1](#31-authentication)'s
route table — a non-admin bearer gets `forbidden`/exit 6 from the daemon, not a CLI-side refusal);
otherwise it falls back to a direct, trusted database read/write, carrying the same trust assumption
as every other daemonless CLI command — whoever can open the database file is already trusted. This
makes "add a user while the server is up" just work over HTTP, the common case, rather than
requiring the daemon to be stopped first.

**Break-glass escape hatch:** `user add --direct-db` (and `key create --direct-db`) is the one
deliberate exception — it forces the direct-DB write even while a daemon is running, for the
lockout-recovery case where the daemon's own auth is broken or every admin credential has been lost.
It warns (non-JSON mode) that a daemon is running rather than refusing: SQLite's write-ahead log
plus busy-timeout already make concurrent access with a live daemon safe (the same
`runtime_state_locked`/exit 4 outcome as any other contended direct-DB write in the worst case), so
refusing outright would only get in the way of the one scenario this flag exists for. `invite` (T6)
follows the same daemon-routed-first, direct-DB-fallback pattern as `user`/`key` (no `--direct-db`
escape hatch, though — invites aren't a lockout-recovery primitive, so there is no reason to force
past a running daemon). `invite create` prints the show-once plaintext token plus a ready-made join
URL (`{base}/join?invite=<token>`, built from the request's own `Host` header in the daemon-routed
case, or a placeholder pointing at "start a daemon" in the direct-DB case, since there is no base
URL to build one from without a running daemon). The stores an invite grants come from the global
`--store`/`-s` (repeatable). A daemon-routed `key create` or `invite create` whose `2xx` response
carries no non-empty `secret`/`token` (a body that is not JSON, a truncated read) exits 1 naming the
id to revoke when the response has one, instead of reporting success with an empty secret; it is not
retried, since a retry would create a second credential.

### 2.1 Schema migrations

All schema-version mismatches on open — on every surface, CLI, HTTP daemon, and MCP alike — map to
`invalid_config` / exit 2 with an actionable hint (§5); no surface auto-migrates on open.
`db migrate` and `db downgrade` are **CLI-only**: the HTTP daemon and MCP never apply migrations,
they only ever surface the refusal-with-hint. Both commands require the daemon to be stopped — run
against a live daemon they fail the same way every other daemon-aware write command does, error
`daemon_running`, exit 4. Destructive paths (the legacy v1–v3 rebuild inside `db migrate`, and
`db downgrade`) require explicit confirmation before touching the store. See
[02-domain-model.md](02-domain-model.md) §9 for the `schema_migrations` table and the
migration-weight-class design.

A schema migration that rebuilds a large on-disk structure (e.g. v6 `shrink_vector_index`, issue
#177) frees pages onto SQLite's own free list without shrinking the database file — only `VACUUM`

(`db vacuum`) returns that space to the filesystem, and it's a separate, explicit step rather than
something `db migrate` runs automatically (it needs roughly the store's current size again in free
disk space and can take minutes). When `db migrate` applies a migration that actually freed pages,
its completion summary points the user at `db vacuum`; `db vacuum` itself is data-preserving (an
interrupted run leaves the original file untouched), so unlike the destructive paths above it warns
rather than requiring `--yes` confirmation.

### 2.2 Store scope

`--store <name>` is **repeatable**; every name passed is validated and resolved, not just the first.
An unknown name is `store_not_found`, exit 3. When explicit, `-s` always wins over any default
below. When `-s` is omitted, the default depends on the command:

| Command                                                                          | `-s` omitted                                    | Rationale                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| -------------------------------------------------------------------------------- | ----------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `search`, `status`, `store list`, `source list`, `document list`, `index`, `mcp` | **all stores**                                  | `-s` is a _filter_; only the _default_ changes — an explicit name is still validated and resolved (unknown → `store_not_found`, exit 3), never silently ignored                                                                                                                                                                                                                                                                                                                   |
| `source remove <ULID>`                                                           | **all stores**                                  | a ULID identifies its owning store on its own; scoping it to `default` makes a valid id fail                                                                                                                                                                                                                                                                                                                                                                                      |
| `document get <id>`                                                              | **all stores**                                  | a document id identifies its owning store on its own, like a source ULID — but unlike a ULID it can legitimately exist in more than one store (the same content indexed twice); omitted `-s` looks the id up across every store and is a cross-store ambiguity error (`invalid_request`, exit 2) if more than one store holds it, one `-s` scopes the lookup unambiguously, and more than one `-s` resolves unscoped then checks the found document's store against the given set |
| `source remove <path\|url>`                                                      | n/a — **exit 2**                                | a path/url can exist in several stores; this one really is a guess                                                                                                                                                                                                                                                                                                                                                                                                                |
| `source add`, `add` alias                                                        | **store named `default`**; **exit 2** if absent | the one write that must pick a single target, and must not pick it by guessing                                                                                                                                                                                                                                                                                                                                                                                                    |
| `store add`, `store remove`, `init`, `serve`                                     | n/a — **exit 2 if `-s` is passed**              | the store is named by the command's own argument, or there is no store concept yet, or the daemon serves every store regardless                                                                                                                                                                                                                                                                                                                                                   |
| `db status`/`migrate`/`downgrade`/`vacuum`                                       | n/a — **exit 2 if `-s` is passed**              | not store-scoped                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `invite create`                                                                  | no stores granted                               | `-s` names the `shared` stores the invite grants; it is not a filter here                                                                                                                                                                                                                                                                                                                                                                                                         |

Every "exit 2 if `-s` is passed" row above exists for one reason: silently ignoring a flag the user
believed in is the #178 failure mode again.

Additional rules:

- An empty resolved store set under an all-stores policy (no stores configured at all) is exit 2,
  not a silent no-op — for `status`, `store list`, `source list`, `source remove` and `index`.
  `search` and `mcp` are the two exceptions: they resolve an empty scope and still succeed (`search`
  prints no results, exit 0; `mcp` starts and serves zero stores). A retrieval query against a fresh
  install has a correct answer — "nothing" — and an MCP server that exits non-zero at startup reads
  as a broken server to its client rather than as an empty one.
- **`source remove` has two implicit-scope rules, keyed on the shape of its argument.** A ULID spans
  all stores when `-s` is omitted (it is globally unique, so there is nothing to guess); a path/url
  exits 2 demanding `-s` (the same path can be a source in several stores at once). The argument
  shape is decided before scope resolution, so the two never interact.
- `source add`'s (and the `add` alias's) error text when the `default` store is missing is
  `no store named 'default'; pass --store <name>`. This fires even when exactly one store exists
  under a different name — predictability wins over guessing the sole store. `source list` and
  `source remove` no longer produce this error at all: they span every store instead.
- Output gains a store-name column only when more than one store is in scope; a single store in
  scope keeps the pre-existing output format so existing scripts don't break. This keys off the
  _size of the resolved scope_, not off which policy resolved it, so a bare `source list` picks up
  the column exactly when the database holds more than one store:

  ```
  $ localdb source list -s books          # 1 store in scope — unchanged
  01KWEZN72M... [path] /Volumes/Archive/books

  $ localdb source list                   # no -s — every store, so the column appears
  books    01KWEZN72M... [path] /Volumes/Archive/books
  default  01KWEXGA9Y... [path] nextcloud

  $ localdb source list -s books -s default   # >1 in scope — column appears
  books    01KWEZN72M... [path] /Volumes/Archive/books
  default  01KWEXGA9Y... [path] nextcloud
  ```

- `index` across multiple stores emits one summary per store plus a combined total. `--json` for a
  **single** resolved store stays the pre-existing flat object (unchanged, no wrapping, no `store`
  field); for **more than one** resolved store it wraps into
  `{"stores": [<per-store object, each with a "store" name field>, ...], "total": <same-shaped object>}`
  — not a bare array. `--strict` exits 2 if **any** store reported errors, but every store still
  runs to completion first — consistent with the "`--strict` never aborts mid-run" rule (see
  "`localdb index --strict`" under §5).
- **Known limitation (#188):** daemon-routed `source remove` validates `--store` only
  _syntactically_ (name shape, traversal safety) — it cannot confirm the source actually belongs to
  the named store, because `DELETE /v1/sources/{id}` is store-agnostic. Embedded (daemonless) mode
  does enforce this, since it resolves the source through the named store's own row.
- **Daemon-routed scope resolution asks the daemon, not the local database.**
  `source add`/`list`/`remove` (via their daemon branches) and `index` resolve `--store` scope by
  paginating `GET /v1/stores` to exhaustion, because a running daemon may point at a different data
  directory than the one this process would otherwise open (`LOCALDB_DAEMON_URL`) and is the
  authority on which stores exist either way. The same omitted-vs-explicit distinction from the
  table above still holds for every command that asks the daemon: an omitted `-s` resolving against
  a daemon with no store named `default` is `invalid_request`, exit 2, with the same
  `no store named 'default'; pass --store <name>` message; an _explicit_ `--store default` the
  daemon does not have is `store_not_found`, exit 3, same as any other explicit unknown name — the
  implicit default and an explicit request for that same name are not the same failure.
- **Daemon-routed `index --source ID` always verifies ownership.** `/v1/jobs` does not validate
  `source_id` (it only checks `store_name`), so submitting the same source id to every store in a
  multi-store scope would silently create one job per store, only one of which is meaningful — and
  submitting it to a single resolved store with no check at all would silently accept an id that
  store doesn't actually own. So regardless of how many stores are in the resolved scope, the CLI
  always walks `GET /v1/stores/{name}/sources` (paginating each store to exhaustion) over the scoped
  stores to find the id's owner first, submitting exactly one job. A source found in no scoped store
  is `source_not_found`, exit 3 — reproducing embedded mode's hard-filter rule that an explicit
  `--store` scope excluding the owner does not silently redirect to it, and its "unknown source id"
  rule for a single-store scope too.
- A multi-item `--json` batch (`source add`/`add` across more than one `--store`, local or
  daemon-routed) that fails partway through — after at least one earlier item already succeeded —
  does not discard the buffered results: it prints one JSON document

  ```text
  {"status": "error", "error": {"code": <error code>, "message": <text>}, "results": [<items completed so far>]}
  ```

  to stdout, then exits with the failing error's normal exit code, rather than the bare
  `{"error", "message"}` shape a single-command failure gets (§2, above). The buffered `results` are
  output data, not merely an error message, so — like every other `--json` document — they belong on
  stdout.

- `source add`'s per-item output — `{"id": ..., "store": {"name": ...}, "kind": ...}` per source,
  wrapped as described above — is identical whether the source was persisted locally or via a
  daemon; the daemon transport never echoes its own raw persisted-record response. Text mode is
  likewise identical either way (`Added source <id> to store '<name>'`, no daemon-specific suffix).

### 2.3 Feed sources

Both `localdb add <url>...` and `localdb source add <url>...` accept `--kind <path|url|feed>` to
override auto-classification. `--kind feed` requires an `http(s)://` argument — anything else is
`invalid_request`, exit 2. Two more flags apply only when the effective kind is `feed`:
`--max-entries <N>` (`0` is rejected) and `--no-fetch-full-content` (selects single-document mode,
[02-domain-model.md](02-domain-model.md) §2). Passing either flag when the effective kind is not
`feed` is `invalid_request`, exit 2 — not silently ignored. `--help` for `add`/`source add` notes
that feed ingestion in the default (discovery) mode fetches every entry's linked page and recommends
`--max-entries` to bound that.

`source list` (human) renders feed rows as `{id} [feed] {url} (max_entries=…, full_content=on|off)`
— `…` is the configured integer or `unbounded`. `--json` adds parsed `max_entries` (`null` or
integer) and `fetch_full_content` (bool), reconstructed from `config_json` (never the raw column),
and now also surfaces `refresh` for both `url` and `feed` sources. The **human** rendering's
store-name column still follows §2.2's scope rule — prepended only when more than one store is in
_the resolved scope_, independent of which of those stores actually contributed a row to the output
(a scope of two stores where only one has any sources still gets the column on that one row — issue
#187 review, finding 1). The **`--json`** `store` field (`{"name": ...}`) is different: it is

emitted **unconditionally**, on every row regardless of how many stores are in scope, matching the
pre-existing embedded behavior — there never was a single-store special case on the `--json` path,
and the feed detail above composes with it either way. A top-level, sibling `store_id` field (the
owning store's ULID, not its name) is emitted unconditionally alongside `store` on every row too
(issue #187 review, finding 2) — pre-existing embedded behavior, also documented in `docs/cli.md`'s
`source list --json` example.

### 2.4 `status` output

`status` exists to catch runaway disk usage before it becomes a surprise 45 GB (issue #179) or 350
GB (issue #177) database — nothing else in the CLI reports a store's size or chunk count. Per-store
scope follows §2.2 (`-s` omitted means all stores); each store's entry gets its
`RetrievalStore::stats()` figures (`document_count`, `chunk_count` — `core/src/store.rs`), already
the same struct the HTTP daemon and MCP `list_stores` surface. A store whose `stats()` call itself
fails reports `document_count`/`chunk_count` as `null` (human: "stats unavailable") rather than
aborting the whole command — one broken store must not blank out the report on the others.

All stores share one physical `localdb.db` file (specs/03-config.md) — file size is a property of
that file, not of any one store, so it is reported once, in a top-level `database` section, never
attached to a store entry:

- `size_bytes` — bytes in `localdb.db` itself; `null` if the file doesn't exist yet (e.g. before the
  first `store add`/`index`) or a stat of any kind fails. `status` never fails just because this is
  unknown.
- `wal_size_bytes` — bytes in the `-wal` sidecar, if one exists. WAL-mode SQLite (the mode `open`
  always sets) defers committed pages there until the next checkpoint, so on a store with recent
  writes a large share of genuine on-disk usage can live in the WAL rather than the main file.
- `total_size_bytes` — `size_bytes + wal_size_bytes` (missing components treated as 0). This, not
  `size_bytes` alone, is what the disk actually has allocated to the database right now — omitting
  the WAL would understate exactly the kind of silent growth this diagnostic exists to catch.
- `bytes_per_chunk` — `total_size_bytes` divided by the sum of every in-scope store's `chunk_count`;
  `null` when there are no chunks to divide by. This is the single number that makes an over-sized
  index obvious at a glance — a `chunk_count` in the thousands next to a `bytes_per_chunk` in the
  hundreds of KB is the signature both #179 and #177 would have shown from the start.
- `largest_tables` — up to 5 `{name, bytes}` rows, the largest on-disk tables (own pages plus every
  index built on them) via SQLite's `dbstat` virtual table, descending. Best-effort: if `dbstat`
  querying fails for any reason, this is an empty array rather than a command failure.

`--json` extends the pre-existing shape — `daemon` and `stores[].{name,visibility,backend}` are
unchanged — by adding `stores[].{document_count,chunk_count}` and the top-level `database` object
above; no existing field is renamed or removed.

### 2.5 Implicit initialization

`localdb init` is no longer a prerequisite. Every command whose config-load path is
`load_config_scaffolded` (strict) or `load_config_lenient` (lenient) — `store add`/`remove`,
`source add`/`list`/`remove`, `index`, `mcp`, `serve` (strict); `search`, `status`, `store list`
(lenient) — creates the config file, `paths.data`/`models`/`logs`, and a `default` store on a
genuine first run, exactly as `localdb init` does explicitly (specs/03-config.md §8). `init` itself
is now that same scaffolding step run explicitly, with repair semantics on top: it re-checks and
ensures the `default` store exists — even against a config file another command already scaffolded
or a user hand-wrote — unless the database cannot be opened, in which case it skips that step and
warns instead (below).

`db status`/`migrate`/`downgrade`/`vacuum` are the deliberate exception: they exist to inspect or
repair an _existing_ store's schema, so they keep failing (exit 2) on a fresh install rather than
scaffolding one into existence underneath themselves — their config-load path
(`load_config_for_maintenance`) never scaffolds.

Scaffolding fires only when the resolved config path does not exist at all; a present-but-malformed
file is left untouched, and the command's normal strict/lenient load surfaces the same parse error
it always did (§5, `invalid_config`). Exit codes are unchanged: a scaffolding failure — an explicit
`--config` whose parent directory doesn't exist, or an I/O failure creating the directories or
writing the config file — maps through the same `Error::InvalidConfig` -> exit 2 path every other
config error already used.

Commands forced to a daemon via `LOCALDB_DAEMON_URL` never touch the local database during
scaffolding: they still write the config file on a first run, but the `default` store belongs to
whichever store registry the command actually acts on, and that daemon may not share the local
`localdb.db` at all. That first run therefore leaves the install config-present but DB-absent; it is
not stranded — the local `default` store is created by the next locally-routed command that finds
the config still byte-identical to the scaffolded template (i.e. carrying no user intent yet) and no
`localdb.db`. A hand-written or edited config never triggers this seeding, and once any store has
ever been created (the DB file exists) a removed `default` store stays removed. `serve` always
counts as locally routed: it starts a local daemon regardless of `LOCALDB_DAEMON_URL`, so the
variable never suppresses its seeding.

`init` does two things no implicit path does: it prints every resolved path (config, data, models,
logs) even when nothing changed, and with `--download-model` prepares the configured embedder,
downloading a local model up front. If the database cannot be opened — most commonly because it
needs a schema migration (§2.1) — `init` still scaffolds config + directories and reports them, but
skips creating the `default` store and prints the open error as a warning. It exits 0 either way:
`init` never fails merely because an existing store needs maintenance.

## 3. HTTP API

**Decision:** **REST + JSON, the canonical surface for external integrators.** Served only by the
daemon. **Rejected:** gRPC (worse curl-ability and browser story for a local tool; can be added
later if a consumer demands it).

- **Bind & trust:** `127.0.0.1` by default. `server.auth: auto` trusts loopback callers and requires
  authentication on non-loopback binds. `required` enforces authentication everywhere; `off` is
  rejected on a non-loopback bind. `auto` on a loopback bind is also rejected (`invalid_config`,
  exit 2) when `server.public_url` or `server.abuse_limits.trusted_proxies` is set: both describe a
  reverse proxy, and a proxy on the same host forwards remote callers through loopback, so open auth
  would make every one of them the local-trust admin. The error names the two explicit choices —
  `required`, or `off` to run without authentication behind the proxy on purpose (an explicit `off`
  on a loopback bind still starts). The daemon checks the address actually bound and warns on
  wildcard binds. It records a client-reachable base URL in its discovery file (loopback substituted
  for a wildcard bind) so CLI/MCP clients can find it regardless of address or port.
- **Open-mode `Host`/`Origin` guard:** when auth resolves open, every request is the local-trust
  admin, so a browser page must not be able to reach the daemon. One middleware over every route
  (`/v1`, `/mcp`, the public auth routes and `/.well-known/*`) refuses, with `403 forbidden`: a
  `Host` (or HTTP/2 authority) missing or not on the allowlist `/mcp` also uses — `localhost`,
  `127.0.0.1`, `::1`, the bound IP, and `server.public_url`'s `host[:port]` — which stops DNS
  rebinding; and a request carrying an `Origin` that is not the daemon's own, which stops
  cross-origin form posts to routes that take no JSON body (invite approve/deny, key minting). An
  `Origin` is the daemon's own when it equals `public_url`'s origin, or equals the daemon's direct
  origin `http://<host>[:<port>]` — scheme `http` (the daemon serves plain HTTP; HTTPS exists only
  behind `public_url`), the `Host` header's host, and its port, or 80 when `Host` names none.
  Origins are compared whole, so a page served by another local program on another port or scheme is
  refused; the opaque `null` origin is refused. Requests without `Origin` (the CLI, curl) pass, and
  the consent, join and waiting pages post same-origin. Enforced mode is not guarded: every
  protected route there needs an `Authorization` header a cross-site page cannot attach, so there is
  no ambient authority to borrow.
- **Resources** (`/v1`): `GET/POST /stores`, `GET/PATCH/DELETE /stores/{name}`,
  `GET/POST /stores/{name}/sources`, `GET /stores/{name}/documents`, `POST /search` (body: `query`,
  `store_filter`, `limit`, `cursor`, and `core::SearchFilters` flattened in — `path`, `mime`, and
  `{added,updated,modified,document}_{after,before}`, see §4 of
  [04-search-pipeline.md](04-search-pipeline.md); a malformed filter value is `invalid_request` /
  400; citations carry full `Metadata`), `GET /documents/{id}?store=` (repeatable; response includes
  `metadata: Metadata`), `GET/POST /jobs` (the former lists every job regardless of state or store;
  the latter submits an index request), `GET/DELETE /jobs/{id}` (the latter cancels, issue #218),
  `GET /jobs/{id}/events` (SSE, below), `GET /status`, `GET /config` (resolved config). **Jobs are
  ephemeral operational records with bounded retention, not history**: the registry keeps every
  `pending`/`running` job, but caps how many terminal (`done`/`failed`) jobs it retains at
  `MAX_TERMINAL_JOBS` (200, `server::job_queue`) — once a terminal write pushes the terminal count
  over the cap, the oldest terminal jobs by `completed_at` are evicted first, so `GET /jobs` never
  grows unbounded in a long-running daemon. Jobs terminal for less than a retention grace
  (`TERMINAL_RETENTION_GRACE_SECS`, 60s) are never evicted, even over the cap — a client that just
  received its id from `POST /jobs` must always be able to resolve it on its first
  `GET /jobs/{id}`/`GET /jobs/{id}/events` request, even if the job completed (and a burst of other
  completions landed) before that request arrived; the cap is therefore a target the registry
  returns to as entries age past the grace — trimmed on the next terminal write or `GET /jobs` read,
  whichever comes first — not a hard ceiling during a burst. No pagination on `GET /jobs` this round
  — the response stays bounded anyway: the non-terminal set is capped by the per-store in-flight
  guard (at most one `pending`/`running` job per store), and the terminal set by the cap plus at
  most one grace window's worth of burst; this may be revisited if the cap itself is ever made
  configurable/larger. Store records (`GET/POST /stores`, `GET /stores/{name}`) include `id`
  alongside `name`/`visibility`/`backend`. Despite the `{name}` path param, stores are still looked
  up and returned with their `id` intact — `{name}` is only how the route addresses _which_ store,
  not a claim that `id` is dropped from the shape.
- **Document reads:** `GET /stores/{name}/documents?source=&cursor=&limit=` lists every document
  registered in a store, in the same paginated envelope as `GET /stores/{name}/sources` (below).
  `?source=` is a pure filter, not a lookup — an unknown source id yields an empty page rather than
  an error, matching `StoreBackend::list_documents`'s "no error on a miss" contract for read paths;
  an unknown store name is `store_not_found`, 404. `GET /documents/{id}?store=` (repeatable) looks
  up a single document by id: the response is a `DocumentRecord` (`id`, `uri`, `title`, `store_id`,
  `source_id`, `content_hash`, `fetched_at`, `normalized_text`, `metadata`) — `normalized_text` is
  the document's reconstructed full text, always present in the response (there is no daemon-side
  equivalent of the CLI's `--text` flag; that's purely a rendering choice on the CLI side, §2).
  `?store=` gives the same 0/1/many scoping as the CLI's `-s` on `document get` (§2.2): omitted
  looks the id up across every store (`invalid_request`, 400, if more than one store holds it),
  exactly one name scopes the lookup unambiguously, and more than one name resolves unscoped then
  checks the found document's store against the given set; an unknown store name is
  `store_not_found`, 404. This store-name disambiguation exists in the daemon from day one — unlike
  #188's known gap on daemon-routed `source remove --store` (syntactic-only validation), `?store=`
  here is resolved by the handler itself against the real store registry, so the CLI's `-s`
  semantics on `document get` hold identically whether attached to a daemon or running embedded.
- **Feed sources:** `POST /stores/{name}/sources` accepts
  `{kind: "feed", spec: {url, max_entries, fetch_full_content}, preset, refresh}` — `spec` mirrors
  `SourceSpec::Feed` ([02-domain-model.md](02-domain-model.md) §2). Validation failures
  (`max_entries: 0`, a non-`http(s)` `url`, etc.) are `invalid_request`, 400. `GET .../sources`
  reconstructs a clean `spec` object per source from `config_json` (never the raw column) and now
  surfaces `refresh` for both `url` and `feed` sources. Feed's `refresh` is persisted and validated
  the same as `url`'s, but only `url`-source scheduled refresh is actually live: the daemon's
  URL-refresh scheduler (`server::scheduler`) polls every 60s and submits a real job through the
  same job engine `POST /jobs` uses for any `url` source past its `refresh` interval. Feed-source
  scheduled refresh is not yet wired — the scheduler only ever registers `SourceKind::Url` sources,
  so a feed source's `refresh` is persisted and round-tripped but has no effect until a manual
  `POST /jobs` (or CLI `index`) runs.
- **Long-running work:** indexing is a **job resource**, and `POST /jobs` runs the real ingestion
  pipeline (`server::job_exec::run_job`) through an async job queue with a configurable worker pool
  (`server.job_workers`, default 1, issue #208) — not a stub. Body:
  `{store_name, source_id?, deletion_policy?, refetch?}`; `store_name` is required, `source_id`
  narrows the job to one source (omit to index the whole store), `deletion_policy` is `"retain"`
  (default — nothing is ever removed) or `"delete"` (prunes documents no longer present at their
  source, mirroring CLI `index --delete`) — any other value is `invalid_request`, 400. `refetch` is
  a bool, default `false`; `true` bypasses the feed entry recheck gate's floor check and suppresses
  feed-document validators for the run, mirroring CLI `index --refetch`
  ([04-search-pipeline.md](04-search-pipeline.md) §1 "Recheck gate") — a non-bool value is
  `invalid_request`, 400. A `refetch: true` submission requires the daemon to advertise the
  `refetch` capability ("Daemon capability advertisement" below); the CLI checks this before sending
  the request rather than relying on the daemon to reject it. `POST /jobs` → `202` + the created
  `IndexJob`. A second `POST /jobs` for a store that already has a job queued or running is rejected
  with `index_in_progress`, 409 (§5) — same-store submissions always conflict, regardless of worker
  count; a per-store in-flight guard is reserved atomically at submit time, before the job is
  created, so two concurrent submissions for the same store can never both proceed. Jobs for
  _different_ stores run concurrently, up to `server.job_workers` workers sharing one queue (issue
  #208) — all workers pull from the same channel, so cross-store jobs genuinely overlap while the
  per-store guard keeps same-store jobs serialized no matter how many workers are configured.
  Embedded (non-daemon) CLI indexing always runs its own single-worker queue and never reads
  `server.job_workers`. The URL-refresh scheduler submits jobs through this same engine, not a
  separate code path. Clients poll `GET /jobs/{id}` for the current `IndexJob` (state
  `pending`/`running`/`done`/`failed`, `stats`, `error`, `error_code`, timestamps) or stream
  `GET /jobs/{id}/events` for live progress (below). Because job records are ephemeral with bounded
  retention (above), `GET /jobs/{id}` for a job id that has aged out past the terminal-job cap
  returns `404 job_not_found` — the same response as an id that never existed; a client that stops
  polling a terminal job and comes back much later should not assume a `404` means the id was
  invalid. `error_code` (issue #187 review, finding 3) is the failing `core::Error`'s stable
  `code()` string (§5) when the job's `Failed` state came from a typed error — `null`/absent for a
  synthetic queue-level failure (the queue itself full/closed, or the job's task panicking) that
  never had one, and always absent on `done`. `error_code` + `error` round-trip through the same
  `code -> Error` mapping a daemon HTTP error body's `code` field does (§5), so a daemon-attached
  CLI client reconstructs the original typed error and exits with the same code an equivalent
  embedded failure would, instead of collapsing every job failure to a generic internal error.
  `#[serde(default)]`, so a daemon predating this field omits the key entirely rather than sending
  `null`.
- **`DELETE /jobs/{id}`** (issue #218): requests cancellation of a queued or running job. `202` +
  the job's snapshot at the moment cancellation was requested — not a guarantee it has already
  stopped; poll `GET /jobs/{id}` or watch `GET /jobs/{id}/events` for the eventual terminal state.
  `404 job_not_found` for an unknown job id. `409 job_already_terminal` for a job that already
  reached `done` or `failed` — cancellation must never overwrite a recorded outcome, so
  `JobQueue::cancel` checks the registry's terminal state before ever touching the job's
  cancellation token. Pending jobs cancel without ever starting; a running job's task is aborted and
  its teardown (issue #217's transaction rollback) is awaited before the per-store in-flight guard
  is released, so a cancelled write is data-safe the same way a crash mid-write already was.
  **Deliberate design decision:** cancellation does not add a fifth `IndexJobState` — it reuses the
  existing `Failed` terminal state with `error_code: "job_cancelled"`, reconstructed via
  `Error::from_code` (§5) exactly like any other typed job failure. This means every surface that
  already renders a `Failed` job (attach polling, SSE, `--json`) needs no changes to display a
  cancellation; the CLI's `job cancel` gets its own exit code (4) only because
  `core::Error::JobCancelled`'s `exit_code()` says so, not because of any special-casing. **A `202`
  is not a guarantee the job was actually interrupted**: `409` is returned only when
  `JobQueue::cancel`'s own two registry reads (before and after triggering the token) observe the
  job already terminal for a reason unrelated to this call — in that case the recorded outcome is
  left untouched. Otherwise the call returns `202` and triggers the cancellation token, but the job
  can still go on to reach `done`, or `failed` for an unrelated reason, in the moment immediately
  after the response is sent — the HTTP response and the job's eventual terminal state are decided
  independently, not atomically together. Callers must always inspect the job's actual terminal
  state (`GET /jobs/{id}` or `GET /jobs/{id}/events`) rather than assume a `202` implies the job
  stopped; only `error_code: "job_cancelled"` on that terminal state confirms cancellation actually
  took effect. Cancellation takes effect at the task's next `.await` yield point, not instantly — a
  CPU-bound phase (parsing, embedding inference) runs to the end of its current operation before the
  worker observes the cancellation, so a `202` may precede the terminal state by roughly the length
  of that operation; deeper preemption of a blocking phase is a known follow-up, not implemented
  here.
- **`GET /jobs/{id}/events`** (SSE, issue #83): streams the job's live progress as
  `text/event-stream`. Each in-flight update is an `event: progress` frame whose `data:` is one
  JSON-serialized `core::ProgressEvent` (internally tagged `type`: `source_started`, `discovered`,
  `document_started`, `document_finished`, `source_finished`). The stream always ends with exactly
  one `event: job` frame carrying the terminal `IndexJob` (state `done` or `failed`) as `data:`,
  after which the connection closes — there is no further `progress` frame after the `job` frame. A
  subscriber that connects after the job has already reached a terminal state (or after its live
  channel has already been torn down) gets _only_ that terminal `job` event, immediately — it never
  sees the `progress` events it missed; progress delivery is lossy/best-effort by design (a lagging
  subscriber skips buffered events rather than stalling the stream or growing memory unboundedly),
  but the terminal event is always guaranteed exactly once. Unknown `job_id` → `job_not_found`, 404.
  `GET /jobs/{id}` and `GET /jobs/{id}/events` report the identical terminal `IndexJob` shape.
- **`GET /status`** returns, beyond the pre-existing `daemon`/`store_count`/`source_count`/
  `job_count`: a `stores[]` array with one entry per store (`name`, `visibility`, `backend`,
  `document_count`, `chunk_count` — the latter two `null` if that store's `RetrievalStore::stats()`
  call itself failed, mirroring the embedded CLI's `status`, specs §2.4) and a top-level `database`
  object (`path`, `exists`, `size_bytes`, `wal_size_bytes`, `total_size_bytes`, `bytes_per_chunk`,
  `largest_tables`) describing the one shared `localdb.db` file — same shape and same fields as the
  embedded CLI's `status --json` (§2.4), so daemon-routed and embedded `status` render identically.
  - **Per-store source listing is best-effort, exactly like the adjacent per-store stats call**
    (issue #187 review, finding F7): a store whose source listing fails (e.g. a corrupt or
    mid-migration store) still gets an entry in `stores[]` with `document_count`/`chunk_count`
    reflecting whatever `RetrievalStore::stats()` managed, but contributes nothing to `source_count`
    rather than failing the whole response — one broken store must not blank out the report on every
    other store, the same rule the stats call already followed.
  - **`?store=` (repeatable) scopes the response to specific stores**, mirroring CLI `--store`
    (§2.2): `GET /status?store=a&store=b` gathers and reports only stores `a` and `b`; stores
    outside the requested set are never queried (neither their sources nor their
    `RetrievalStore::stats()`) — the same "gather only what's in scope" behavior the embedded CLI's
    `resolve_store_scope_inner` already gives `status --store`. `store_count`, `source_count`, and
    the `database` object's `bytes_per_chunk` (derived from the scoped stores' chunk counts) are
    computed over the subset; `job_count` and the rest of `database` (the shared file's own
    size/table figures) are unaffected by scope — jobs and the on-disk file aren't per-store
    resources. An unknown store name is `store_not_found`, HTTP 404 — parity with the embedded CLI's
    exit code 3 for an unresolvable explicit `--store` name. A name that resolves to a real but
    broken store degrades best-effort like the unscoped case, it does not 404. Omitting `?store=`
    entirely is the pre-existing all-stores behavior.
  - **Scope resolution reads raw store rows and does not require every store's indexing policy to
    parse** (Codex review, issue #187 PR #212 finding G2): resolving `?store=` (or listing every
    store when it's omitted) reads `name`/`id`/`visibility`/`backend` straight off the DB-backed
    store row — `status` never reads a store's parsed indexing policy, so it must not fail just
    because one is malformed. A malformed `indexing_policy` — on the requested store itself, on a
    store outside the requested scope, or on any store in the unscoped, all-stores case — must never
    fail the request; it degrades best-effort exactly like a store whose source listing or
    `RetrievalStore::stats()` call fails.
- **Pagination:** cursor-based (`?cursor=`, `?limit=`) on list endpoints from day one.
- **`POST /search` limit clamp and cursor overflow (issue #187 review, finding G3):** `limit` is
  silently clamped to a maximum of 100, matching the MCP `search` tool's own cap — the same
  `SEARCH_MAX_LIMIT` idiom (§4, `mcp/src/tools.rs::resolve_search_limit`): a request for more than
  100 gets 100 back, not an error. A `cursor`/`limit` combination whose page end (`cursor + limit`)
  overflows `usize` is rejected as `invalid_request`, HTTP 400, rather than panicking or silently
  wrapping — a client cannot use an out-of-range cursor to crash or confuse pagination.
  `GET /stores` and `GET /stores/{name}/sources` compute the same `offset + limit` internally but
  treat an overflow there as end-of-list (`next_cursor: null`) instead of an error, since an
  offset/limit pair that large can never address a real page of either list.
- **`?limit=0` is rejected, not clamped:** `GET /stores`, `GET /stores/{name}/sources`, and
  `GET /stores/{name}/documents` all reject an explicit `limit=0` as `invalid_request`, HTTP 400
  (`server::handlers::parse_limit`) — a zero limit would otherwise truncate every page to empty
  while `next_cursor` keeps advancing by the unchanged offset, so a client following cursors would
  loop forever on the same empty page. Matches the MCP `list_documents`/`get_chunks` tools' own
  `resolve_limit`, which rejects the same input for the same reason rather than clamping it up to 1.
- **`GET /stores/{name}/documents` paginates in the backend query, not in memory:** `limit`/`offset`
  are pushed into `StoreBackend::list_documents`'s SQL (`LIMIT`/`OFFSET`), and the paginated
  envelope's `total` comes from a separate `StoreBackend::count_documents` query, rather than
  loading and deserializing every document in the store per page request. `document list`'s embedded
  CLI path and the MCP `list_documents` tool push their own pagination down the same way.
- **`localdb search` clamps identically in embedded and daemon mode (issue #187 review, finding
  1):** the 100-item cap above is not a `/v1/search`-only concern — `localdb search --limit <huge>`
  must return the same number of results whether or not a daemon happens to be running, since that
  is this PR's whole point. The cap lives in exactly one place,
  `localdb_core::search::SEARCH_MAX_LIMIT` (plus its `clamp_search_limit` helper), and every surface
  that accepts a client-supplied result count clamps to it: `POST /v1/search`
  (`server::search_service::clamp_search_limit`, now a thin re-export), the MCP `search` tool (§4,
  `mcp::tools::resolve_search_limit`, which clamps its own `Option<i64>` against the same constant),
  and the CLI's embedded `search` command (`cli::cmds::search::SearchCmd::run_embedded`, which
  clamps `self.limit` before it becomes `QueryRequest::top_n`). The CLI's daemon-attached branch
  sends its raw, unclamped `limit` in the request body — `/v1/search` clamps it there, so no second
  clamp is needed on the way out.

**Daemon capability advertisement (normative).** `GET /v1/status` returns a `features` array naming
capabilities this daemon supports; it currently contains `search_filters` and `refetch`. A client
MUST treat an absent or unrecognized name as unsupported — a daemon predating the field omits it
entirely.

This exists because request bodies do not reject unknown fields, so a daemon older than a parameter
silently ignores it and answers as though it had never been sent. For search filters that means
returning an unfiltered result set to a caller who asked for a narrow scope — a wrong answer
indistinguishable from a correct one. A client MUST therefore confirm support before sending a
parameter whose absence changes the answer rather than merely omitting detail. `localdb search` does
so only when a filter is actually set, and fails with `daemon_capability_unavailable` (exit 5)
naming the fix instead of searching unfiltered. `localdb index --refetch` against a daemon MUST
likewise confirm the `refetch` feature before submitting the job, failing with
`daemon_capability_unavailable` (exit 5) naming the fix, because an older daemon would silently
ignore the request's unknown `refetch` key and run an ordinary gated job while reporting success.

### 3.1 Authentication

**Status:** T1 shipped the foundation (`core::auth` types, `AuthStore` trait, `AuthService`, the
`store-libsql` persistence layer and schema — [02-domain-model.md](02-domain-model.md) §2, §9).
T2–T4 wired bearer-token enforcement, the `require_auth` middleware, and the OAuth2
authorization-code + PKCE flow. **T5 lifts the interim "every member gets 403 everywhere" gate** (a
fail-safe staging measure T3 shipped before store grants existed) and activates the target shape
described below: per-resource D7 scoping instead of a wholesale role gate, plus the user/key/grant
management routes themselves. **T6 lands invite management**: the
create/list/revoke/redeem/approve/deny/poll state machine (`core::auth::AuthService`) and its HTTP
routes (last two rows below).

**Decision:** bearer tokens (`Authorization: Bearer ldb_...`) on every route under `/v1/*` and
`/mcp`, once auth is enforced for the daemon (§3). A request with a missing or invalid token gets
`401` with a `WWW-Authenticate: Bearer` header. A request from an authenticated principal who lacks
permission for the resource (e.g. a member reading a store they have no grant for, or any non-admin
route) gets `403`. See §5 for the `unauthorized` (401) / `forbidden` (403) error codes.

**Route table:**

| Routes                                                                                                                                                                                                                                                   | Auth                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /.well-known/oauth-protected-resource`, `GET /.well-known/oauth-authorization-server`, `GET\|POST /authorize`, `GET\|POST /join`, `POST /token`, `POST /revoke`, `POST /register`, `POST /v1/invites/redeem`, `POST /v1/invites/requests/{id}/poll` | Public — no bearer token required (these routes _are_ the auth flow, or are the deliberately open invite-redemption/status-check surface).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `GET /v1/stores`, `GET /v1/stores/{name}`, `GET /v1/stores/{name}/sources`, `GET /v1/stores/{name}/documents`, `GET /v1/status`, `POST /v1/search`, `GET /v1/documents/{id}`, `GET /v1/auth/me`, `/mcp`                                                  | Bearer token required once auth is enforced (§3). Results/visibility are scoped by the principal's store access (D7, [02-domain-model.md](02-domain-model.md) §2): admins see every store; members see only `shared` stores they hold a grant for. A named-but-unreadable store (a direct `GET`, or an explicit `store_filter`/MCP `stores` entry naming one) is **403, not 404** — consistent with the filtered list views, and chosen over 404 so a caller can't use the distinction to fish for private store names; see `handlers::stores::get_store`'s doc comment. `GET /v1/documents/{id}` with no `?store=` never performs this check: a miss is a plain 404 regardless of whether the id exists in some other store the caller cannot read — scanning unreadable stores to decide between 404 and 403 would itself be the oracle this rule exists to prevent. |
| `POST/PATCH/DELETE /v1/stores`, `POST /v1/stores/{name}/sources`, `DELETE /v1/sources/{id}`, `GET/POST /v1/jobs`, `GET/DELETE /v1/jobs/{id}`, `GET /v1/jobs/{id}/events`, `GET /v1/config`                                                               | Bearer token **and** `role = admin`. Members are readers only in this phase — every mutation, plus `GET /v1/config` (server configuration, not store-scoped content), is admin-only regardless of any store grant.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `GET/POST /v1/users`, `PATCH/DELETE /v1/users/{id}`, `GET /v1/users/{id}/keys`, `DELETE /v1/keys/{id}`, `GET/POST /v1/stores/{name}/grants`, `DELETE /v1/stores/{name}/grants/{user}`                                                                    | Bearer token **and** `role = admin` (`Principal::require_admin`), with one carve-out: `POST /v1/users/{id}/keys` also allows a non-admin principal to mint a key **for themselves** (`id` equal to the caller's own `user_id`) — every other combination (another user's keys, any user/grant list or mutation) is admin-only.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `GET/POST /v1/invites`, `DELETE /v1/invites/{id}`, `GET /v1/invites/requests`, `POST /v1/invites/requests/{id}/approve`, `POST /v1/invites/requests/{id}/deny` (T6)                                                                                      | Bearer token **and** `role = admin`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |

**Status scope:** members receive counts and store details only for their readable stores, including
job counts restricted to those stores. The shared `database` object (path, size, table statistics)
is omitted for members. Admin responses retain the full database diagnostics and global job count
described above. An explicitly requested unreadable store returns `forbidden`.

**Guard rails (D7 lockout prevention):** deleting or demoting (`role = admin` → `member`) the _last
remaining admin_ is rejected — `AuthService::delete_user`/`set_user_role` check this generically
(would the action leave zero admins?), not just for self-targeted calls, so it also catches e.g. an
admin demoting the only other admin down to zero. Mapped to `invalid_request` (400 / CLI exit 2) —
the same code already used for other "well-formed request, not allowed given current state" cases
(e.g. a duplicate user name) — rather than inventing a new taxonomy entry for it (§5's codes are
stable API). Deleting a user cascades to their tokens and store grants via `ON DELETE CASCADE` at
the schema level ([02-domain-model.md](02-domain-model.md) §9).

**User names:** every path that names a user — `POST /v1/users` and `localdb user add`, and an
invitee's `requested_name` on `POST /v1/invites/redeem`, the `/join` form and the consent page's
invite branch, in either invite mode — applies one rule (`core::auth::validate_user_name`). The name
is trimmed of surrounding whitespace, and that trimmed form is stored. It is rejected as
`invalid_request` (400 / CLI exit 2) when it is empty, contains a control character, is longer than
64 characters, or parses as a ULID — the shape of a user id — so a name can never be mistaken for
another user's id. The grant routes accept "a user name or id" (`user` in `POST .../grants`'s body,
the `{user}` path segment of `DELETE .../grants/{user}`): a name match wins, then an id match; an
identifier that is one user's name **and** a different user's id (possible only for a row written
before this rule) is refused as `invalid_request` rather than resolved to either.

**Setup code:** only a daemon that enforces auth (`server.auth: required`, or `auto` on a
non-loopback bind — §3) offers setup, and only when no admin exists or a `pending_bootstrap` record
identifies an unfinished first admin. A daemon in open mode (the default `auto` on a loopback bind)
has no setup code and nothing to log into. The daemon mints a code whose hash stays in memory;
restart rotates it. The shared auth service hands the plaintext back to its caller rather than
printing it itself — `localdb serve` prints it to stdout right after the
`daemon listening on http://…` line (with the next step: run `localdb login --url <addr>` and paste
the code on the browser consent page), and `serve --json` carries it as the `setup_code` field of
the `listening` object, present only while setup is outstanding:
`{"status":"listening","url":"<addr>","setup_code":"ldb_..."}`. A GUI that launches its own daemon
reads that field and offers to copy the code. The code is only ever typed or pasted into the consent
form's credential field: no CLI flag takes it, and `/authorize` has no parameter that pre-fills it,
so it never appears in argv, a URL, or browser history. Valid setup retries atomically create or
reuse that pending admin. The first successful bearer authentication on a protected route as that
admin removes the pending marker. An established account never becomes eligible merely because its
credentials are gone. Shared auth-service operations own this lifecycle; terminal/ browser/native
clients own presentation.

**Token model:** opaque 32-byte secrets minted from `OsRng`, `ldb_`-prefixed, shown once at issuance
and stored at rest only as a blake3 hash — never a password anywhere. A login session mints an
access token (1h) and a refresh token (30d) sharing one rotation family; refresh tokens rotate on
every use with reuse detection, strictly — a refresh token presented after it has already been
rotated away revokes the family, with no grace window. Only a _superseded_ refresh token counts as
reuse: one a rotation replaced (a successor names it as `rotated_from`). An _expired_, wrong-kind,
or unknown refresh token, or one revoked without being rotated (`POST /revoke`, logout, a family
revoke), is not evidence of theft, so it never triggers a revocation. On the wire the two cases look
alike: `/token` answers every refused refresh grant — reuse included — with RFC 6749 §5.2's
`400 invalid_grant` and a fixed description (`500 server_error` only for an internal fault), so the
response never says whether a sweep ran. Presenting an already-rotated (and still unexpired) refresh
token revokes the entire _compromise closure_ of its family: the family itself (every access token
issued alongside it, the initial one and every rotated replacement), any API key minted while
authenticated by that session or by a key already tainted by one (`minted_by_family`), and —
transitively — any _other_ session created by authorizing an `/authorize` request with a credential
from that family (`/authorize` carries the presented credential's own session ancestry onto the
authorization code it issues, and `/token` carries it onto the session it mints from that code),
plus everything minted under any of those descendant sessions in turn. Every family swept this way
is also durably marked compromised, so a token insert naming one as its `minted_by_family` — racing
the sweep, or arriving later via an in-flight OAuth exchange — is refused rather than slipping in
after the fact. Logout (`POST /revoke` on a refresh token) revokes only the session's own access and
refresh tokens, never a key minted under it, and writes no compromise marker — a key minted from a
tainted key after an ordinary logout still works. **Scope of the sweep:** it revokes credentials
derived from the session, and only those. It does not undo administrative actions the session
performed. Users it created, invites it issued (an open invite redeems to a fresh key with no
session ancestry), grants it changed, and users it deleted are untouched. Deleting a user also
deletes that user's token rows, and with them any ancestry links they carried, so credentials
derived through a deleted user's session are no longer reachable from the sweep. Recovering from a
compromised _admin_ session therefore also means reviewing users, keys and invites
(`localdb user list`, `key list`, `invite list`). API keys share the same `auth_tokens` table
(`kind = 'api_key'`), have no default expiry, and track `last_used_at`. OAuth2 authorization-code +
PKCE (S256) is the flow behind `/authorize` and `/token`. Verifiers require 43–128 ASCII unreserved
characters. A `code_challenge` must be the canonical unpadded base64url encoding of a 32-byte digest
— 43 characters whose last one carries no stray low bits — since any other string can never equal
the S256 of a verifier. A loopback redirect (`http://127.0.0.1:<port>`, `http://localhost:<port>`)
must parse as a URL and name a TCP port in 1–65535. The authorization code's single-use consume
re-checks its expiry in the same write, so a code that expires while waiting for the database writer
is not redeemed. `POST /revoke` with an expired token (access, refresh or API key) answers `200`
like any other invalid token (RFC 7009 §2.2) and revokes nothing — an expired refresh token cannot
end the family's live session. A `/token` request body that cannot be read as form parameters (wrong
content type, a parameter repeated) is `400` `{"error": "invalid_request"}` with a fixed description
that never quotes the body. Refresh-token revocation and replacement tokens commit atomically. CLI
refresh and cache mutations use one cross-process lock per credentials file.

**First-party login:** the `localdb login` CLI and native GUIs share one flow on the built-in
`localdb-cli` public client. That client is recognized without an `oauth_clients` row, so no limit
on dynamically registered clients ever counts or removes it. The client binds a loopback listener on
`127.0.0.1:0`, uses `http://127.0.0.1:<port>/callback` as the redirect URI with a fresh `state` and
S256 PKCE pair, always shows the authorize URL (the CLI prints it to stderr), and opens it in the
system browser (the CLI's `--no-browser` skips only the opening). It then waits for the first valid
result from either source: the browser's redirect reaching the listener, or the user pasting what
the browser ends on — the full redirect URL from the address bar, or the bare code. Both sources go
through one pure validator, `core::auth::parse_pasted_authorization` (pastes) and
`parse_authorization_response` (listener requests):

- Input that parses as a URL, or contains `code=`/`error=`, is a URL. It must match the redirect
  URI's scheme, host, port and path exactly, carry exactly one `state` equal to the attempt's, and
  carry exactly one non-empty `code` or one non-empty OAuth `error` (shown with its
  `error_description`, control characters escaped). A URL carrying both a `code` and an `error`
  parameter is rejected even when one of them is empty. A malformed URL is rejected; it is never
  read as a bare code.
- Otherwise the trimmed input must have exactly the syntax of an issued code — `ldb_` followed by 43
  base64url characters, the shape every minted secret has (`core::auth::has_minted_secret_syntax`) —
  and is then a bare code, accepted without a `state` check: PKCE binds it to the attempt's
  verifier, so a code from another attempt fails at `/token`. Anything else (a truncated redirect
  URL such as `/callback?state=…`) is rejected.

The listener accepts only a well-formed callback request: `GET <origin-form target> HTTP/1.1` (or
`HTTP/1.0`) with no `#fragment`, a complete header block whose header names are HTTP tokens, and a
`Host` equal to `127.0.0.1:<port>` (required for HTTP/1.1; only SP and HTAB around it are ignored).
The head is parsed as bytes. No header value may carry a control byte (NUL, CR, any other C0 byte
but HTAB, or DEL); beyond that only `Host` is decoded, so a legal high byte (`obs-text`, 0x80–0xFF)
in another header's value does not spoil a callback. The target's path must be the redirect URI's
path exactly as received; its query is then held to the URL rules above. Anything else is answered
`400` and the listener keeps waiting. The listener runs alongside the rest of the flow for its whole
duration, an exchange in flight included: a browser that arrives while a pasted code is being
redeemed is answered at once. The first valid result is queued the moment it is validated, stamped
with that time; later valid results are answered and discarded, since the first ends the wait. The
flow lets that first browser's answer finish writing before it closes the listener.

Invalid input is reported and the wait continues with the listener still live; a valid `error` ends
the attempt. A code is exchanged at `/token` with the original loopback redirect URI, the verifier
and the client ID, one exchange at a time. A pasted code (bare or in a URL) that `/token` rejects
with `400 invalid_grant` does not end the attempt: the reason is shown, the prompt repeats, and the
listener, the paste source, the verifier and the original deadline carry on — a wrong paste never
costs the real code. A `429` is not a failure either: the daemon's per-address rate limiter (below)
answers it before the `/token` handler runs, so the code is still unredeemed, and the same exchange
is sent again after `Retry-After`, clamped to between 1s and 60s (the clamp the invite poll uses),
as long as that wait ends before the deadline; a wait that would end past it ends the attempt as
`rate_limited` (exit 5) at once, and so does a wait whose sleep wakes at or past the deadline (a
suspended machine), without resending. Any other exchange failure (a network error, a `5xx`, any
other answer) ends the attempt, since the daemon may already have consumed the code; so does any
failure to redeem a code that arrived on the listener. The credential is persisted once, after the
exchange that succeeds. The losing source is dropped, so success needs no keystroke. The whole wait
is bounded (5 minutes), counted from the start of the flow, after the credentials-file preflight.
The deadline is checked before an exchange starts, never during one: an exchange starts only for a
result that arrived before the deadline (a callback when the listener validated it, a paste when the
flow reads it), and an exchange already under way runs to completion — save that a rate-limited
exchange is resent only while its wait ends, and its sleep wakes, before the deadline. So a callback
queued during a pasted code's exchange is redeemed if that exchange fails with `invalid_grant`, even
once the deadline has passed, while a paste read after the deadline starts nothing.

Opening the browser never blocks the flow: the opener runs detached and is never awaited. The
opener's output never reaches stdout. On macOS and Windows the CLI opens the system browser through
the platform opener, its output suppressed. On other Unix systems it opens one only in a graphical
session (`DISPLAY` or `WAYLAND_DISPLAY` set), and does so by spawning `xdg-open <url>` itself, with
stdin, stdout and stderr all `/dev/null`, in a new session without a controlling terminal: whatever
`xdg-open` starts, including a text-mode browser it may choose (from `$BROWSER`, or a desktop entry
with `Terminal=true`), cannot reach the CLI's terminal through inherited streams or `/dev/tty`. The
opener thread waits for `xdg-open` only to reap it; a spawn failure (no `xdg-open`) or a non-zero
exit is reported on stderr as a failure to open a browser, pointing at the printed URL. Without a
graphical session it opens nothing and the printed URL is the way in. The CLI reads pastes only when
stdin is a terminal and the process is in that terminal's foreground process group (checked again
before each line); with piped stdin, or as a background job (where reading would stop it with
`SIGTTIN`), it completes through the listener alone. That check cannot cover a read already waiting
when the process moves to the background, so on Unix the reading thread blocks `SIGTTIN` for itself:
a background read then fails with `EIO` (POSIX) instead of stopping the process, and that failure
ends the paste source like EOF while the listener keeps waiting. A GUI maps the same steps onto its
own controls: open the system browser, run the loopback listener, offer a copy-link button for the
authorize URL and a "Paste redirect URL or code" field driven by the same validator, and finish on
whichever result arrives first — no terminal step is needed. There is no out-of-band redirect:
`urn:ietf:wg:oauth:2.0:oob` is rejected at `/authorize` and at `/register` like any other
non-loopback, non-`https` URI. Persisted state is held to the same policy, per redirect entry:
`/authorize` re-checks the stored redirect a request names against the registration policy before
using it, so a client row stored under an older, looser policy issues no code for its OOB entry
while its other, valid redirects keep working; and `/token` re-checks the redirect an authorization
code is bound to before redeeming it, so an unexpired code bound to the OOB sentinel is refused
(`invalid_grant`).

**Consent page — who is asking and where the code goes:** for a dynamically registered client, the
`/authorize` consent page shows the `client_name` it gave at `POST /register` (or "none given"),
labelled as self-reported and unverified — anyone can register any name — and the origin (scheme,
host, port) of the redirect URI the authorization code will be sent to. When that redirect is not a
loopback `http://127.0.0.1:<port>`/`http://localhost:<port>` URI, the page also warns that the code
will be sent to that external site and to continue only if the user started this sign-in. Every
interpolated value is HTML-escaped. The built-in `localdb-cli` client's page shows none of this: its
redirect is always the CLI's own loopback listener.

**Dynamic Client Registration (T7, RFC 7591):** `POST /register` is public/unauthenticated, so it
enforces per-request size caps on registration metadata — at most 5 `redirect_uris`, each at most
2048 characters, and an optional `client_name` at most 256 characters (`core::auth::client`'s
`MAX_REGISTRATION_*` constants) — rejected as `400 invalid_client_metadata`/`invalid_redirect_uri`
(RFC 7591 §3.2.2). These bound a single request's payload, not registration frequency. A body that
is not a JSON client-metadata object (wrong content type, malformed JSON, a field of the wrong type)
is `400 invalid_client_metadata` with a fixed description that never quotes the body. Every
registered client may use both `authorization_code` and `refresh_token` grants and the `code`
response type, so the `201` response always lists exactly those as `grant_types`/`response_types` —
the effective registration — whatever supported subset the request named.

**Registration-count cap, pruning, and eviction (`server.abuse_limits`, §3-config §1):**
`oauth_clients` keeps at most `max_dynamic_clients` (default 1000) dynamically registered rows at
once; the built-in `localdb-cli` client never counts toward this and is never pruned. Before
inserting a newly validated registration, `AuthService::register_client` (via
`AuthStore::prune_and_create_oauth_client`) runs, as one transaction:

1. Prune every dynamically registered client that is older than `unused_client_ttl_secs` (default
   24h, RFC 3339 `created_at`) **and** has never completed an authorization — "completed an
   authorization" is derived from the existing `auth_codes` table (a row naming the client as
   `client_id`), the earliest point in the OAuth2 flow this schema records client activity at,
   strictly before any token is ever minted from that code; no new column was needed. Because codes
   are never deleted, every "never completed an authorization" probe in steps 1-3 looks codes up by
   `idx_auth_codes_client` (schema v13) rather than scanning the whole table per client.
2. If the table is still at or past the cap, evict exactly as many of the oldest dynamically
   registered clients that have never completed an authorization (ties broken by `id`) as it takes
   for the table to land at the cap once the new registration is inserted —
   `dynamic_count - (max_dynamic_clients - 1)` of them — regardless of their age. An unauthenticated
   caller that fills every slot with fresh registrations must not be able to lock out every other
   registration attempt until those rows age past `unused_client_ttl_secs` on their own — eviction
   closes that gap. **Trade-off:** under a registration flood, a client that itself registered but
   has not yet started authorization can be evicted this way and must register again.
3. If fewer unused dynamically registered clients exist than the number needed, every remaining slot
   is held by a client with a completed authorization (or the built-in client, excluded above).
   Refusing after destroying some of those registrations would be worse than refusing outright, so
   this evicts nothing at all in that case and refuses with `429` and an RFC 7591 §3.2.2-shaped body
   (`error: "temporarily_unavailable"` — RFC 7591 defines no code for "capacity reached"; this is
   RFC 6749 §4.1.2.1's closest-fitting registered code) plus a fixed `Retry-After: 3600`.

Steps 1-3 commit as one `store-libsql` transaction, so concurrent registrations can never together
exceed the cap; `FakeAuthStore` mirrors the same atomicity under its own write lock. Pruning and
eviction commit even when the outcome is still `CapReached` and nothing is inserted. Deleting a user
cascades to their `auth_codes` (`ON DELETE CASCADE`; mirrored by `FakeAuthStore`), so a client whose
only completed authorization belonged to a deleted user becomes unused again.
`server.abuse_limits. enable: false` disables this cap/TTL/eviction machinery entirely, the same
master switch that disables the rate limit below — `AuthService::register_client` is then called
with `RegistrationPolicy::Disabled`, a plain insert with no pruning, counting, or eviction condition
at all (not a `Limited` policy with an effectively infinite cap/TTL, which would still run the prune
query and could delete a sufficiently old row). `unused_client_ttl_secs` must be between 1 and
315360000 (10 years) — `validate_config` rejects anything past that ceiling, since an unbounded
value reaches `chrono` duration arithmetic in `AuthService::register_client` that would otherwise
overflow.

**Rate limiting the public auth routes (`server.abuse_limits`):** `/authorize`, `/join`, `/token`,
`/revoke`, `/register`, `/v1/invites/redeem`, and `/v1/invites/requests/{id}/poll` share a
per-client-address token-bucket limiter (`governor`, the same crate `fetch::http::limiter` uses for
outbound pacing, independently implemented here so `server` does not pick up `fetch`'s outgoing-HTTP
machinery just for this) — default 5 requests/second sustained, burst 20. Everyone behind one
address (NAT) shares that bucket: the CLI's 1s invite poll (`cli::cmds::login::poll_until_decided`)
spends 1 request/second per waiting login, so five concurrent waiters already use the whole
sustained rate and a sixth drains the burst within 20s; the browser waiting pages poll every 3s (a
third of a request/second, so fifteen waiters fit), and every poller backs off on a `429` instead of
failing. `localdb logout` sends one `/revoke` per cached secret and resends a rate-limited one after
its `Retry-After` (clamped to 1–60s), giving up with the cache retained once its 60s deadline would
be passed — so a bucket as small as burst 1 still lets a logout finish rather than leave the refresh
token live. Each secret is dropped from the cached entry as soon as its revocation succeeds, so a
logout that fails part-way never leaves an already-revoked refresh token cached. The
`/.well-known/*` discovery documents are never limited — they are static and a client needs them
before it can attempt any of the routes above.

**Slow and concurrent requests on the public auth routes (`server::auth::request_bounds`):** the
rate limiter counts requests, not how long each lasts, so the same rate-limited routes are also
bounded in time and number. Each request must deliver its whole body within 10s (else `408`) and in
at most 64 KiB (else `413`) before its handler runs; a body whose stream fails mid-read is a `400`
in the route's own error shape (`invalid_request` on `/token` and `/revoke`,
`invalid_client_metadata` on `/register`, the standard error envelope elsewhere). At most 64 such
requests are served at once across those routes — one past the cap is refused at once with `503` and
`Retry-After: 1` rather than queued. A request the rate limiter refuses never takes a slot. These
are fixed constants, not configuration.

**Client address resolution (`server::auth::trusted_proxy`):** resolution produces one of three
cases (`trusted_proxy::ClientAddr`), and only the first is ever exempt from the rate limit as a
loopback caller:

- **Direct** — the TCP peer address (`axum::extract::ConnectInfo<SocketAddr>`, wired via
  `into_make_service_with_connect_info`) is not itself listed in
  `server.abuse_limits.trusted_proxies` (a list of IP addresses or CIDR ranges, default empty — see
  03-config.md §1). The limiter keys/exempts on the peer address itself.
- **Forwarded** — the peer _is_ a trusted proxy, and `X-Forwarded-For` (only this header; RFC 7239's
  `Forwarded: for=` is not accepted) resolves to a usable address: walked **right to left** — the
  entry nearest this daemon was appended most recently by the nearest proxy; the leftmost entry is
  whatever the original caller claimed and is never trusted on its own — skipping entries that
  themselves parse as a trusted proxy (a chain of proxies forwarding through each other), and the
  first untrusted entry found is the client. Multiple `X-Forwarded-For` header lines are
  concatenated in order. **Never exempt as loopback, whatever the resolved address is** — a header
  never authenticates anything, so a forwarded `127.0.0.1` is not this daemon's own loopback caller,
  it is whatever the proxy claims, and is rate-limited like any other client.
- **TrustedProxyUnresolved** — the peer is a trusted proxy, but no usable address could be resolved:
  a missing or empty header, a non-UTF-8 header line, an entirely-trusted chain, or **any hop the
  right-to-left walk reaches that does not parse as a bare `IpAddr`** (this includes the nearest
  proxy's own malformed append, not only an attacker-controlled earlier hop — a malformed entry ends
  resolution outright rather than being skipped past). No `ip:port`/`[ipv6]:port` normalization is
  attempted; such an entry is unparsable. This case is keyed/limited under **the proxy's own
  address** — one shared bucket for everything that proxy forwards without a usable header — and is
  never exempt either.

**Without a configured trusted proxy, every client behind a reverse proxy shares the proxy's own
address, as before this support existed — listing a proxy that does not itself overwrite or
correctly append `X-Forwarded-For` lets any client spoof its own address, so only list proxies you
control.** A request with no `ConnectInfo` available (a test harness driving a handler directly,
bypassing the real TCP listener) is never limited, the same "nothing to key on, so don't limit" rule
a Unix-socket transport would get if the daemon ever served `/v1` that way; today it does not — the
discovery socket (`server::socket::SocketGuard`) is a liveness probe only, never an HTTP transport.

**Loopback exemption and IPv6 keying:** the resolved client address is normalized before the
trust/loopback checks and before use as the limiter's bucket key: an IPv4-mapped IPv6 address
(`::ffff:a.b.c.d`) becomes its plain IPv4 form (so `::ffff:127.0.0.1` is recognized as loopback,
same as `127.0.0.1`), and — for the bucket key only, not the loopback check — a genuine (non-mapped)
IPv6 address is further masked to its /64 network prefix, since an ISP commonly delegates an entire
/64 to one residential customer; keying on the full address would let that customer spread requests
across many buckets for free, the same reason IPv4 NAT already pools many devices behind one bucket.
A direct loopback peer that is not itself a configured trusted proxy is always exempt (a local
daemon must never throttle its own user), regardless of `abuse_limits.enable` — every other case
above is rate-limited, including a trusted loopback proxy's own fallback address.

**Over the limit:** `429` with `Retry-After` (seconds, from the limiter's own computed wait);
`/token` and `/register` both keep the OAuth-style `{"error", "error_description"}` body with
`error: "temporarily_unavailable"` (consistent with `/register`'s own cap-reached `429` above; not
`slow_down`, RFC 8628 §3.5's device-flow "poll too fast" code — this token endpoint only ever serves
authorization-code and refresh grants, never device flow, so it must not emit a code it otherwise
never sends), every other limited route uses the daemon's standard `{"code", "message"}` error shape
(`server::error::ErrorResponse`) with `code: "rate_limited"`. The limiter rejects before the route's
handler runs, so a limited request has no effect at all. The CLI's invite-approval poll
(`poll_until_decided`) treats a `429` — and the in-flight cap's `503` with `Retry-After`, which
likewise answers before the handler runs — as "sleep `Retry-After`, clamped to a sane range, and
keep polling the same request" — not a failure, unless it recurs too many times in a row (see §2's
CLI behavior table); giving up on a single-use invite's poll would lose its request secret; the
CLI's `/token` exchange resends the same code after the same clamped wait, within the login's
deadline (§3.1, "First-party login"); a refresh-grant `/token` request answered either way is
`rate_limited` (exit 5), never "log in again", since the refresh token was not looked at; and the
browser waiting pages (§3.1.1) wait `Retry-After`, clamped to between their 3s poll interval and
60s, and keep polling. The CLI reads `Retry-After` in either RFC 9110 form — delay-seconds or an
HTTP-date, a past date counting as zero — before applying its clamp.

**Keyed-state housekeeping:** every [`PRUNE_EVERY_N_CHECKS`-th][prune-every-n-checks] check runs
governor's `retain_recent`/`shrink_to_fit` inline on the request path (mirrors
`fetch::http::limiter`'s identical inline sweep for its own keyed state), rather than a separate
periodic background task. This bounds the limiter's keyed state to roughly the number of distinct
client buckets seen across the last `PRUNE_EVERY_N_CHECKS` requests, not to any fixed ceiling — with
/64 keying, the practical key space for a given deployment is bounded by how many distinct callers
(addresses, or /64s) its public auth surface sees concurrently, which is small relative to, say,
indexed chunk counts. A daemon under a sustained many-address flood should lower
`requests_per_second`/`burst` rather than rely on this sweep for memory control.

[prune-every-n-checks]: https://github.com/dokterbob/localdb/blob/main/server/src/auth/rate_limit.rs

### 3.1.1 Invites (T6, D9)

An invite ([02-domain-model.md](02-domain-model.md) §2) carries a `mode` (`open` | `closed`),
optional `store_grants` (rejected at CREATE time if any named store is `private`), `max_uses`
(default 1), and an optional RFC 3339 `expires_at`, normalized to UTC seconds. The state machine
lives entirely in `core::auth::AuthService` (no domain logic in `server`/`cli`, per
[01-architecture.md](01-architecture.md) §1):
`create_invite`/`redeem_invite`/`approve_request`/`deny_request`/`poll_request`.

**`POST /v1/invites`** (admin) — body
`{"mode": "open"|"closed", "stores": ["name", ...], "max_uses": 1, "expires_at": "<RFC3339>"|null}`
→ `201`:

```json
{
  "id": "...",
  "mode": "open",
  "store_grants": ["docs"],
  "max_uses": 1,
  "expires_at": null,
  "created_at": "...",
  "token": "ldb_...",
  "consent_url": "http://<host>/join?invite=ldb_..."
}
```

`token` is the show-once plaintext invite secret (blake3-hashed at rest, D1); `consent_url` is built
from the request's own `Host` header (correct for any bind address/port with no extra `AppState`
plumbing) and is a ready-made link to the standalone join page (§below) — the field name predates
that page and stays stable API, even though the link it carries no longer points at the OAuth
consent page. `GET /v1/invites` (admin) lists every invite with no secrets;
`DELETE /v1/invites/{id}` (admin) revokes one.

**`POST /v1/invites/redeem`** (public — no bearer, D9 device-authorization-grant pattern): body
`{"token": "<invite secret>", "requested_name": "<requested user name>"}`.

- `open` mode → `201`:
  `{"user": {"id","name","role","created_at"}, "granted_stores": [...], "api_key": "ldb_..."}` — the
  user, its grants, and a show-once API key, all created immediately.
- `closed` mode → `202`:
  `{"request_id": "...", "request_secret": "ldb_...", "poll": "/v1/invites/requests/{id}/poll"}` — a
  pending `AccessRequest` is filed; `request_secret` is shown once here and doubles as the poll
  credential below, sent back in the poll's own JSON body rather than echoed into the `poll` hint.
  The `poll` hint is a root-relative path that starts with `server.public_url`'s path, if it has one
  (`public_url: https://example.test/db` → `/db/v1/invites/requests/{id}/poll`), so it resolves
  behind a reverse proxy that mounts the daemon below a prefix.
- Unknown/revoked/expired/exhausted invite → `401 unauthorized` (mirrors `redeem_auth_code`'s "don't
  leak which check failed" convention for this public route); a requested name colliding with an
  existing user → the existing `400 invalid_request` duplicate-name shape; a `requested_name` that
  fails the user-name rule (§3.1, "User names") → `400 invalid_request`, checked before the invite
  itself, so no use is reserved.

**`POST /v1/invites/requests/{id}/poll`** (public, body-carried secret —
`{"secret": "<request_secret>"}`): `200` with `{"state": "pending"}` / `{"state": "denied"}` /
`{"state": "approved", "api_key": "ldb_..."}` / `{"state": "collected"}`. The secret travels in the
POST body rather than a URL query parameter, because a URL is routinely recorded by reverse-proxy
and access logs; a leaked request secret would let whoever reads those logs poll first and collect
the one-time minted API key ahead of the real requester. This follows the OAuth 2.0 device
authorization grant (RFC 8628), whose device code is likewise sent in a POST body rather than a URL,
for the same reason. It is still trivially `curl`-able:
`curl -X POST <base>/v1/invites/requests/<id>/poll -H 'Content-Type: application/json' -d '{"secret":"<request_secret>"}'`
— the explicit header matters: `curl -d` alone sends `application/x-www-form-urlencoded`, which this
JSON-only route rejects. An unknown `id` and a wrong `secret` against a real one are **deliberately
indistinguishable** (`401 unauthorized`, identical body) — no existence oracle. A **freshly minted**
API key is handed back **exactly once**, on the poll that first observes the `approved` transition:
marking `AccessRequest.collected_at` and inserting that key commit together, as one transaction
(`AuthStore::collect_access_request`, an atomic single-use guard mirroring `consume_auth_code`) —
every later poll answers `collected` instead of re-issuing a credential, and a poll that loses the
race has nothing minted for it at all. `request_secret` itself never becomes a credential: it is
poll-only, scoped to proving knowledge of this one request, and is deliberately never accepted by
`AuthService::authenticate` — minting a fresh key at collection time (rather than promoting the
request secret, which is sent on every poll and so is unfit to serve as a long-lived credential) is
what closes that hole. See `AuthService::poll_request`'s doc comment for the full reasoning.

**Admin decision routes:** `GET /v1/invites/requests` (admin) lists every access request across
every invite (pending, approved, and denied alike; no pagination — this is a small admin-facing
surface). `POST /v1/invites/requests/{id}/approve` (admin) creates the user + grants (no credential
is minted here — that happens at the requester's next poll) and returns the new user. User creation,
grants, and the decision commit atomically; failure leaves the request pending. The stored requested
name is validated again at approval, like any new user name, and the trimmed form is used; an
invalid one is `invalid_request` and the request stays pending.
`POST /v1/invites/requests/{id}/deny` (admin) marks it denied; the requester's next poll observes
`denied`. Deleting the approved user before the requester collects withdraws the access the same
way: the request keeps `approved` but loses its user (`resulting_user_id` is set null), and every
poll answers `denied`, minting nothing — including a poll that read the request before the deletion:
the collection transaction checks the user still exists before marking anything collected.

**Concurrency (documented choice):** `redeem_invite`'s mint — reserving a use (a conditional update
checking remaining uses, revocation, and expiry) and either creating the user and applying grants
(`open` mode) or filing the access request (`closed` mode) — commits as a single transaction
(`AuthStore::redeem_open_invite`/`redeem_closed_invite`, modelled on `approve_access_request`). This
closes both hazards: concurrent redemptions — even under distinct requested names — can never
together push `uses` past `max_uses` (the atomic reservation is the gate, not the `users.name`
UNIQUE constraint), and a redemption that fails partway through (most commonly a duplicate
`requested_name` racing `create_user`'s UNIQUE constraint) never permanently burns that use — the
whole transaction, reservation included, rolls back, so a caller can retry with a different name
against the same `max_uses = 1` invite. See `AuthService::redeem_invite`'s doc comment for the full
reasoning.

**Join page:** `GET /join?invite=<token>` is where `consent_url` points — a standalone page for a
browser invitee with no OAuth client and no CLI running (an MCP user following an invite link, say).
A missing or empty `invite` is a `400` HTML error page. Submitting the name form redeems the invite:
`open` mode ends in a show-once page with the new API key and the granted stores; `closed` mode
shows a waiting page that polls the same collection endpoint as the consent page below and displays
the collected key once approved, rather than resuming anything. An empty name or a redemption
failure re-renders the form with the error. The invited user needs no CLI; OAuth and invite
responses disable caching and referrers.

**Server faults on the public pages:** on the join page and the consent page (both its credential
and invite branches), an internal-class failure — a storage error, a held write lock — is a `500`
page with a fixed "something went wrong" message; the error is logged, never rendered, since its
text can carry storage detail. A storage failure while checking a pasted setup code or API key is
such a fault, not "invalid setup code or API key". A failure to store the authorization code is
`500 server_error` on the OAuth error page. Errors the user can act on (a taken or invalid name, an
unknown or used-up invite, a wrong credential) keep rendering inline on the form.

**Consent page:** `GET /authorize?invite=<token>` carries an OAuth client's own authorization
request alongside the invite token, and renders an invite-redemption variant of the consent form (a
"your name" field instead of the setup-code/API-key credential field). Submitting it redeems the
invite: `open` mode continues OAuth as the newly created user; `closed` mode retains the request
secret and original OAuth parameters in the waiting page. JavaScript polls the existing collection
endpoint every 3s (backing off on a `429`, above). Denial ends the wait; request errors offer an
explicit retry. OAuth and invite responses disable caching and referrers.

Approval is a human action and can take hours, by which time the requesting app's sign-in may be
gone: its loopback listener closed, its PKCE verifier discarded, or its dynamically registered
client evicted under the registration cap or pruned as unused (no code has been issued to it while
the request waits, above). So on approval the waiting page collects the new API key once and shows
it, with a Copy button, before anything that can fail: the key is the user's fallback if the app's
sign-in has expired — they start sign-in again in the app and paste the key on the consent page it
opens. The page never submits by itself. An "I've saved this key" checkbox enables a **Continue
sign-in** button, which submits the original authorization request (the retained OAuth parameters,
the key as the credential, and an `invite_continue` marker field) to `POST /authorize`; a client
that still exists then gets its code and redirect as usual. A client that no longer exists is
rejected before any form field is acted on, as any unknown client is; for a submission carrying the
marker that rejection is a `400` HTML page saying the app's sign-in expired or was removed and to
start sign-in again in the app and paste the saved key — never a redirect, since the submitted
`redirect_uri` belongs to no known client. Without the marker, an unknown client still gets the bare
`unauthorized_client` error page. A second collection discloses nothing (`collected`), and a wrong
request secret is refused without disclosing the request's state. First-party clients never see this
page: `localdb login --invite` redeems and polls the JSON endpoints natively
(`perform_invite_login`, below).

`open` mode's redemption here (`AuthService::redeem_invite_for_authorize`) is deliberately not the
plain `redeem_invite` this page's other branches use: the mint and the first authorization code
issued to the newly created user commit as one transaction with `client_id`'s existence checked
inside it (`AuthStore::redeem_open_invite_and_issue_code`) — closing a race where a registration
that evicts `client_id` (the dynamic-client cap, above) between this page's own client validation
and the mint's commit would otherwise burn the invite's use and create a user for an authorization
that can never complete. If `client_id` is gone by commit time, nothing is committed and the page
shows the same `unauthorized_client` error an unknown client gets at validation time. `closed` mode
issues no code until an admin approves, so there is nothing to race here; a client lost while the
request waits is handled by the waiting page's Continue step above.

The CLI's `login --invite` redeems and polls the same JSON endpoints directly. Redemption and
polling preserve server error codes; only explicit successful `pending` responses keep polling.

## 4. MCP

**Decision:** v1 MCP is **read-only**: tools `search` (args: query, optional store names, limit,
optional content_length → Citation list as structured content; each citation carries full
`Metadata`), `get_document` (id or uri, optional store → block texts + `metadata: Metadata`),
`get_chunks` (resource_id, optional store, optional offset/limit, or optional
anchor_chunk_id/anchor_block_seq (§4.1) → the resource's chunks in order, paginated), `list_stores`
(names, visibility, counts), `list_documents` (args: store required, optional source, optional
offset/limit → `{store: {id, name}, total, offset, limit, returned, documents: DocumentInfo[]}`,
paginated the same way as `get_chunks`). **Mutating tools** (`add_source`, `reindex`, …) are a
follow-up behind an explicit opt-in flag (`localdb mcp --allow-write`), never on by default.

Once auth is enforced (§3.1), tool results on any authenticated transport are filtered by the
principal's store access — admins see every store, members only the `shared` stores they hold a
grant for (D7). The embedded stdio MCP (§4.2, no daemon running) stays unauthenticated: it is
already trusted as local-files-equivalent, the same trust boundary as every other daemonless
command. `search` also accepts `core::SearchFilters` flattened into its arguments — optional `path`,
`mime`, and `{added,updated,modified,document}_{after,before}` — see §4 of
[04-search-pipeline.md](04-search-pipeline.md) for the shared value grammar and the duration sign
convention shared with the CLI and HTTP surfaces. A malformed filter value is a tool-level
`invalid_request` error.

Because v1 registers no mutating tool at all, `--allow-write` currently has **no effect**: the tool
set is byte-identical with and without it. Passing it prints a non-fatal stderr warning saying so,
rather than exiting 2 the way a misapplied `-s` does. The asymmetry is deliberate — `-s` failing
open would silently _widen_ access, whereas `--allow-write` failing closed can only withhold a
capability the caller notices immediately as a missing tool, so refusing to start an MCP server over
it would be disproportionate.

**Rationale:** the dominant agent use case is retrieval; a read-only surface has a trivially
auditable blast radius, and write semantics through agents deserve their own design pass.
**Rejected:** full CRUD via MCP in v1.

Citations cross MCP as structured tool results (the JSON shape from
[02-domain-model.md](02-domain-model.md) §6), with a short text rendering alongside for
non-structured clients (text rendering includes `creator · date` where present). Resources/prompts:
none in v1; resources are reachable via `get_document` / `get_chunks`.

**Store disambiguation (#144).** `get_document` and `get_chunks` both accept an optional `store`
argument: a store **id or name**, resolved the same way as `search`'s `stores` argument. A `search`
citation carries the store it came from (`store.id` / `store.name`), so a client can round-trip a
citation back into either tool without ambiguity. Unknown store → `store_not_found`. When `store` is
**omitted**, both tools scan every available store and return the first match — the pre-#144
behavior, retained for backward compatibility. Omitting it when the same document id exists in more
than one store is therefore a coin flip; pass `store` whenever the id's origin is known.

### 4.1 `get_chunks`

Returns a resource's chunks in storage order — `(block_seq, seq_in_block)` — with pagination. Args:
`resource_id` (required), `offset` (integer ≥ 0, default 0), `limit` (integer 1..=200, default 50).
Like `get_document`, `uri`-based lookup is not supported in v1 — callers must use a resource ID
obtained from a prior `search` or `get_document` call. Unknown `resource_id` → `resource_not_found`.
An `offset` past the end of the chunk list returns an empty `chunks` array, not an error — this is
not a usage mistake worth surfacing as one.

**Anchor-relative pagination (#146):** as an alternative to `offset`, `get_chunks` accepts
`anchor_chunk_id` (string) or `anchor_block_seq` (integer ≥ 0). `offset`, `anchor_chunk_id`, and
`anchor_block_seq` are mutually exclusive — passing more than one of the three is a tool-level
`invalid_request` error, not a silent precedence rule.

Anchor resolution runs over the resource's full chunk list, sorted the same way as the
plain-`offset` path — `(block_seq, seq_in_block)`:

- `anchor_chunk_id` resolves to the chunk with that exact `chunk_id`. Unknown `anchor_chunk_id` →
  `chunk_not_found`.
- `anchor_block_seq` resolves via lower-bound: the first chunk with `block_seq >= anchor_block_seq`,
  tie-broken by the lowest `seq_in_block` at that `block_seq`. If `anchor_block_seq` is past every
  block in the resource (no chunk satisfies the lower-bound), this is also `chunk_not_found`.

Once an anchor resolves to a position in the full chunk list, the response window is `limit` chunks
**centered** on that position — the anchor sits at, or as close as possible to, the middle of the
returned page — clamped at the start/end of the resource's chunk list. The window never shrinks
below `limit` chunks purely because the anchor is near an edge (it shifts toward the interior
instead); it only returns fewer than `limit` chunks when the resource has fewer than `limit` chunks
in total. The response's `offset` field reports the effective offset the returned window corresponds
to (as if the caller had passed that `offset` directly), and a new `anchor_index` field reports the
0-based index of the anchor chunk within the returned `chunks` array — `null` when the request used
plain `offset` pagination instead of an anchor.

Response shape (plain `offset` pagination):

```json
{
  "resource_id": "...",
  "uri": "...",
  "title": "...",
  "store": { "id": "...", "name": "..." },
  "total_chunks": 0,
  "offset": 0,
  "limit": 0,
  "returned": 0,
  "anchor_index": null,
  "chunks": [
    {
      "chunk_id": "...",
      "block_seq": 0,
      "seq_in_block": 0,
      "block_kind": "...",
      "span": { "start": 0, "end": 0 },
      "heading_path": ["..."],
      "text": "..."
    }
  ]
}
```

`span` is block-relative, not a partition of the block: adjacent chunks' spans are not guaranteed
contiguous — see [02-domain-model.md](02-domain-model.md) §"Span semantics".

**Anchor example:** a resource with 20 chunks (`block_seq` 0–19, one chunk per block), requested
with `anchor_chunk_id` set to the `block_seq = 10` chunk and `limit: 5`. With an odd `limit`,
centering puts 2 chunks before the anchor and 2 after, so the returned window covers `block_seq`
8–12, `offset` is 8 (the position of the first returned chunk in the full ordered list), and the
anchor is the 3rd of the 5 returned chunks (`anchor_index: 2`):

Request:

```json
{ "resource_id": "...", "anchor_chunk_id": "...", "limit": 5 }
```

Response:

```json
{
  "resource_id": "...",
  "uri": "...",
  "title": "...",
  "store": { "id": "...", "name": "..." },
  "total_chunks": 20,
  "offset": 8,
  "limit": 5,
  "returned": 5,
  "anchor_index": 2,
  "chunks": [
    {
      "chunk_id": "...",
      "block_seq": 8,
      "seq_in_block": 0,
      "block_kind": "...",
      "span": { "start": 0, "end": 0 },
      "heading_path": ["..."],
      "text": "..."
    },
    {
      "chunk_id": "...",
      "block_seq": 9,
      "seq_in_block": 0,
      "block_kind": "...",
      "span": { "start": 0, "end": 0 },
      "heading_path": ["..."],
      "text": "..."
    },
    {
      "chunk_id": "...",
      "block_seq": 10,
      "seq_in_block": 0,
      "block_kind": "...",
      "span": { "start": 0, "end": 0 },
      "heading_path": ["..."],
      "text": "..."
    },
    {
      "chunk_id": "...",
      "block_seq": 11,
      "seq_in_block": 0,
      "block_kind": "...",
      "span": { "start": 0, "end": 0 },
      "heading_path": ["..."],
      "text": "..."
    },
    {
      "chunk_id": "...",
      "block_seq": 12,
      "seq_in_block": 0,
      "block_kind": "...",
      "span": { "start": 0, "end": 0 },
      "heading_path": ["..."],
      "text": "..."
    }
  ]
}
```

If the same `anchor_chunk_id` (`block_seq = 10`) were requested with `limit: 30` against this
20-chunk resource, the window would clamp to the whole list: `offset: 0`, `returned: 20`,
`anchor_index: 10`.

`content_length` (default 400) is a **soft cap**, not a hard truncation point: the JSON citation
payload always carries the full, untruncated snippet — only the human-readable text rendering is
shortened. The text rendering snaps its cut point to the nearest natural boundary at or below the
cap, checked in priority order: paragraph break (`\n\n`) → sentence terminator (`.`/`!`/`?`,
optionally followed by a closing quote/bracket, then whitespace or end-of-text) → word boundary
(last whitespace at or before the cap) → hard UTF-8 char-boundary cut as a last resort. A bounded
overshoot (up to ~20% over the cap) is allowed so a paragraph/sentence boundary just past the cap is
preferred over a mid-word hard cut; word/char fallback never overshoots. An ellipsis (`…`) is
appended whenever the snippet was actually shortened. This logic lives in `core`
(`localdb_core::snippet::truncate_snippet`) and also backs the CLI's `--content-length` (§2) — the
CLI additionally collapses whitespace before truncating, which removes `\n\n` paragraph breaks, so
only sentence/word snapping applies on that path. `context_sentences` (an alternative
sentence-count-based unit) is out of scope for this design.

### 4.2 Transports and process model

MCP is served over two transports, built on the official `rmcp` SDK:

- **Stdio** (`localdb mcp`): if no daemon is running, the CLI opens the store(s) embedded in-process
  and serves them directly. If a daemon is already running (detected the same way every other
  daemon-aware CLI command detects it, §1), `localdb mcp` instead **proxies** every request to that
  daemon's own `/mcp` HTTP route below, rather than opening the store a second time. Absent
  `--store`, the proxy is a verbatim relay and the stdio caller cannot tell which mode is in effect
  except by behavior: it exposes the current stores visible to the authenticated caller. A proxy
  whose connect handshake is rejected exits 6 (`unauthorized`) when no replacement token exists, but
  exits 5 (`rate_limited`) when the refresh itself was throttled — a `429` from `/token`, or a `503`
  with `Retry-After` from the in-flight cap (§3.1) — the refresh token is unspent and the cached
  login kept; the same holds for a rejection of the `list_stores` call a `--store`-scoped proxy
  makes at startup. A throttled refresh mid-session fails only that call. The proxy never follows a
  redirect from the daemon's `/mcp`, with or without a bearer.
- **HTTP** (`/mcp`, mounted alongside `/v1`): authentication runs on every HTTP request, and tool
  calls resolve the current store registry and principal's grants. Store additions, removals, and
  grant changes take effect without a restart. HTTP MCP sessions always run with
  `allow_write = false`.

Tool registration (the five read-only tools) and business logic are identical on both transports and
in both stdio modes — only the code path serving the request differs.

### 4.2.1 `--store` scoping over stdio

`localdb mcp -s <name>` (repeatable) narrows the store set the MCP session can reach, in **both**
stdio modes. Omitted, it means all stores (§2.2); an unknown name is `store_not_found`, exit 3,
before the server ever starts serving. A database with no stores at all is _not_ an error here — the
server starts and exposes zero stores (§2.2's empty-scope exception).

- **Embedded mode** resolves the scope against the local database and builds the handler over
  exactly those stores. Nothing else is reachable, because nothing else is open.
- **Proxied mode** enforces the scope per request, at the _tool-argument_ level, because that is the
  only channel that exists. rmcp's `StreamableHttpService` takes a synchronous
  `Fn() -> Result<S, io::Error>` service factory with no access to the HTTP request, so neither
  `/mcp?store=x` nor a custom header can select a scoped handler on the daemon side. The tool
  arguments already carry store scope, though — `search.stores`, `get_document.store`,
  `get_chunks.store`, `list_documents.store` — so `ProxyHandler` validates and injects them on each
  relayed `tools/call`, differently per tool depending on whether its `store` is optional or
  required: an explicit store argument outside the scope is always a tool-level `invalid_request`
  naming the allowed set, regardless of tool. For `get_document`/`get_chunks`, whose `store` is
  optional, an absent one is tried against each scoped store in turn, keeping the first non-error
  result, which preserves each tool's documented "omitted store scans every available store, first
  match wins" behavior narrowed to the scope. `list_documents.store` is required, not optional, so
  the proxy never injects it: an absent (or wrong-typed) `store` is relayed unmodified, and the
  upstream's own missing-required-argument error surfaces exactly as it would in embedded mode or an
  unscoped proxy. `list_stores`' response is filtered so an agent cannot even enumerate stores it
  may not read. While the tool set is fixed at five read-only tools, a scoped proxy relays _only_
  those five and rejects any other name with `invalid_request` — a future mutating tool must be
  given an explicit scoping rule before it can pass through.

**This is scoping, not a security boundary.** `--store` is enforced by the proxy, not the daemon: a
caller that reaches `/mcp` directly sees every store its own credential is authorized for. On an
open-mode daemon that is every store, to anything that can open a socket. It stops an agent from
_accidentally_ reading another project's docs; it does not contain a hostile one. Real containment
is the daemon's authorization (§3.1, D7). When the daemon enforces auth, the proxy authenticates
upstream with the CLI's saved credential and refreshes it mid-session (once per rejected call).

### 4.3 Error model

MCP failures split into exactly two tiers, by whether the request could be _routed_ to a tool at
all:

- **Protocol-level** (a JSON-RPC error): the tool name itself is unregistered. `rmcp`'s
  macro-generated dispatch returns `ErrorCode::INVALID_PARAMS` ("tool not found") for any name not
  in the tool router. This is the one case a caller cannot recover from within the tool result.
- **Tool-level** (`CallToolResult { isError: true, .. }`): everything else — including cases one
  might expect to be protocol-level. A missing or wrong-typed _required_ argument (e.g. `search`'s
  `query`, `get_chunks`'s `resource_id`) fails `rmcp`'s `Parameters<T>` deserialization, which
  itself produces a protocol-level `ErrorData::invalid_params` — but `rmcp` 1.8.0's tool router
  downgrades that specific case to a tool-level result via `into_tool_argument_error`, so the
  caller's MCP client can render it like any other tool result. This is a real behavior difference
  from what an initial reading of the `rmcp` API might suggest; it was verified empirically
  (`mcp/tests/mcp_protocol.rs`), not assumed. Our own semantic validation (empty strings,
  out-of-range `limit`/`offset`, unknown store names, not-found lookups) is always tool-level,
  carrying a `{"error": {"code", "message"}}` JSON body as its text content.

Proxied stdio mode forwards whichever tier the daemon's own `/mcp` route returns unchanged — the
proxy never re-tiers an error it received an answer for. A failure of the proxy hop itself (the
daemon unreachable, the connection dropped mid-request) is a distinct case: there is no upstream
answer to relay a tier from, so it surfaces as a fresh protocol-level error instead. A scope
rejection (§4.2.1) is a third case, and the only one the proxy authors itself: the request never
reaches the upstream, and it is tool-level `invalid_request`, matching the tier the upstream's own
store validation would have used.

## 5. Shared error taxonomy

One enum in `core`; every surface maps it mechanically (HTTP status / CLI exit code + stderr / MCP
tool error). Codes are stable API:

| Code                                                                                                | Meaning                                                                                                                                                                                                                                                                                                                                                                            | HTTP                                     |
| --------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------- |
| `store_not_found` / `source_not_found` / `resource_not_found` / `job_not_found` / `chunk_not_found` | Unknown entity                                                                                                                                                                                                                                                                                                                                                                     | 404                                      |
| `runtime_state_locked`                                                                              | Unified database locked by another process (busy timeout exceeded)                                                                                                                                                                                                                                                                                                                 | 409                                      |
| `daemon_running` / `daemon_unreachable`                                                             | Process-model conflicts                                                                                                                                                                                                                                                                                                                                                            | 409 / 502                                |
| `invalid_config`                                                                                    | Config failed validation (path-precise message)                                                                                                                                                                                                                                                                                                                                    | 422                                      |
| `invalid_request`                                                                                   | Bad arguments/body                                                                                                                                                                                                                                                                                                                                                                 | 400                                      |
| `unauthorized`                                                                                      | No credentials presented, or the presented token doesn't verify                                                                                                                                                                                                                                                                                                                    | 401                                      |
| `forbidden`                                                                                         | Caller is authenticated but not entitled to the resource (role or `StoreGrant` denies it)                                                                                                                                                                                                                                                                                          | 403                                      |
| `unsupported_format`                                                                                | Extraction can't handle the file type (informational in job stats)                                                                                                                                                                                                                                                                                                                 | 422                                      |
| `extraction_failed`                                                                                 | Recognized, supported format whose contents could not be extracted (corrupt/truncated). Counted in `error_count` in job stats; produces a WARN per file.                                                                                                                                                                                                                           | 422                                      |
| `provider_unavailable`                                                                              | External embedding endpoint or fetched host down/misconfigured; upstream retries exhausted on a `5xx` or timeout                                                                                                                                                                                                                                                                   | 502                                      |
| `model_missing`                                                                                     | Local model not yet downloaded; message includes the fix                                                                                                                                                                                                                                                                                                                           | 503                                      |
| `rate_limited`                                                                                      | Too many requests. From the daemon's own per-address auth limiter (§3.1): `429` with `Retry-After`, before the route's handler runs; the CLI waits the clamped wait and retries (invite poll, `/token` exchange) and exits 5 with `rate_limited` once it gives up. From an upstream host: retries exhausted on a `429` only (an exhausted `5xx`/timeout is `provider_unavailable`) | 429 (own limiter); 502 (upstream)        |
| `index_in_progress`                                                                                 | Conflicting job already running for the scope                                                                                                                                                                                                                                                                                                                                      | 409                                      |
| `job_already_terminal`                                                                              | `DELETE /v1/jobs/{id}` requested for a job already `done`/`failed`; cancellation never overwrites a recorded outcome (issue #218)                                                                                                                                                                                                                                                  | 409                                      |
| `job_cancelled`                                                                                     | A job's `Failed` state whose cause was cancellation via `DELETE /v1/jobs/{id}` (issue #218); not a request's own error — it appears as the job's `error_code`, and a daemon-attached CLI (e.g. `localdb index`) reconstructs it via `Error::from_code` to exit 4 the same way a direct `job cancel` caller does                                                                    | n/a (job outcome, never a live response) |
| `internal`                                                                                          | Bug; includes correlation id, logged with backtrace                                                                                                                                                                                                                                                                                                                                | 500                                      |

CLI exit codes: `0` ok, `1` internal, `2` invalid usage/config, `3` not found, `4` conflict/locked,
`5` unavailable (daemon/provider/model, or rate-limited by the daemon's own limiter or upstream),
`6` unauthorized/forbidden.

`chunk_not_found` is MCP-local, not part of the core taxonomy above: it is authored directly by the
`get_chunks` tool's anchor-resolution paths (§4.1) rather than a `core::Error` variant, so it never
appears on an HTTP response body or a job's `error_code`, and has no CLI exit code of its own.

`core::Error::from_code(code, message)` is the one mapping back from a `{code, message}` pair to a
typed `Error` (the inverse of `code()` above), shared by every surface that receives an error this
way rather than as the enum itself: a daemon HTTP error body's `code` field
(`cli::daemon_client::decode_daemon_error`) and a failed `IndexJob`'s `error_code`/`error` fields
(`cli::job_attach::finish_job`, §3's `POST /v1/jobs` entry — issue #187 review, finding 3). Both
call sites fall back to `internal` for a code `from_code` doesn't recognize (an unknown/newer code,
or one of the three variants — `internal`, `unsupported_format`, `extraction_failed` — whose fields
don't fit a single `message` string).

Producers pair `message` with `from_code`'s expectations: for the 9 codes `from_code` rebuilds from
a single field (the four `*_not_found` codes, plus `invalid_config` / `invalid_request` /
`provider_unavailable` / `model_missing` / `rate_limited`), `message` is that bare field with no
`Display` prefix — a daemon HTTP error body (`server::error::ApiError`) and a failed `IndexJob`'s
`error` field both store `Error::raw_message()`, not `Error::to_string()`, so `from_code` can re-add
the prefix once on reconstruction instead of doubling it. Every other code's `message` is the full
`Display` string, since `from_code` decodes those either to a fixed no-message variant or not at
all.

### `localdb index --strict`

By default `index` is **best-effort**: unsupported files are silently counted; extraction failures
produce a per-file WARN but the run continues and exits `0`. Pass `--strict` to exit `2` when any
resource failed (`error_count > 0`). The run always completes — `--strict` never aborts mid-run; it
only affects the final exit code and JSON `"status"` field.

### `localdb index --delete`

`index` **never removes anything** unless `--delete` is passed, following `rsync --delete`. A
document whose file was deleted, or whose URL now returns 404/410, stays indexed and searchable; the
run reports the count as `docs_prunable` (text:
`N no longer at source (kept; use --delete to remove)`) so nothing goes stale silently. With
`--delete`, those documents are removed and counted in `docs_deleted`.

`--delete` is a request, not an override: the enumeration guards in
[04-search-pipeline.md](04-search-pipeline.md) §1 still suppress the sweep for a source whose
contents could not be observed, and warn when they do. Documents a guard is protecting are _not_
counted as prunable — `--delete` would not remove them either.

Both counters appear in `--json` output as `docs_deleted` and `docs_prunable`.

### `localdb index` — metadata-only updates

A document whose content and policy are unchanged but whose metadata (Dublin Core fields,
`external_id`/`external_etag`/`modified_at`) differs from what's stored gets its resource row
rewritten in place — no chunk/embedding write (issue #176; see
[04-search-pipeline.md](04-search-pipeline.md) §1's "Metadata-only update"). Counted separately from
`docs_indexed` and `docs_skipped` as `docs_metadata_updated`, present in `--json` output
unconditionally (default 0, same posture as `docs_deleted`/`docs_prunable`) and folded into the
human-readable summary line as `, N metadata updated` only when non-zero — the same
append-only-when-nonzero convention `docs_deleted`/`docs_prunable` already follow, so a run with
none reads exactly as it always has.

`--delete` works identically against a running daemon (maintainer decision D6, issue #187):
`POST /v1/jobs` carries a `deletion_policy` field (`"retain"` default, `"delete"` for `--delete`;
§3), so the CLI sends the real policy and the daemon's job engine honors it exactly as the embedded
path does. Stopping the daemon before indexing is no longer required for `--delete` or for `index`
in general.

### `localdb index` — recheck gate

A feed discovery entry that is already known, inside its recheck floor, and whose feed-supplied
claim still reproduces its stored `metadata_hash` is skipped without making an HTTP request at all —
see [04-search-pipeline.md](04-search-pipeline.md) §1 "Recheck gate" for the three checks and the
floor derivation. It counts like any other skip in `docs_skipped` (the `docs_seen` partition is
unchanged) and additionally in its own sub-counter, `docs_recheck_deferred`, present in `--json`
output unconditionally (default 0) for any store with at least one source — a store with no sources
keeps the legacy `{"status": "ok", "message": "no sources to index"}` shape instead, which carries
no counters at all — and folded into the human-readable summary as `, N rechecks deferred` only when
non-zero — the same append-only-when-nonzero convention
`docs_deleted`/`docs_prunable`/`docs_metadata_updated`/`feed_entries_liveness_checked` already
follow. Always 0 for a `file`/`url` source, since the gate applies to feed discovery entries only.
`index --refetch` bypasses the floor check for the run, so `docs_recheck_deferred` is always 0 on a
`--refetch` run too. Exit codes are unchanged: a gate-skipped entry is not an error and does not
affect `--strict`.

### `localdb index` — feed liveness sweep

A feed source's entries falling out of the feed's window are never, on their own, a deletion signal
(see [04-search-pipeline.md](04-search-pipeline.md) §1's feed exemption). Under `--delete`, a
bounded liveness sweep instead probes a batch of aged-out entries' own links and prunes only the
ones a probe positively confirms gone (404/410) — see [04-search-pipeline.md](04-search-pipeline.md)
§1 "Aged-out feed entries: the liveness sweep" for the batch cap, recheck floor, and per-outcome
rules. Prunes this performs fold into `docs_deleted` like any other delete; the number of candidates
it probed this run — regardless of whether any were deleted — is its own counter,
`feed_entries_liveness_checked`, present in `--json` output unconditionally (default 0) and folded
into the human-readable summary as `, N feed entries checked for liveness` only when non-zero, the
same append-only-when-nonzero convention `docs_deleted`/`docs_prunable`/`docs_metadata_updated`
already follow. Always 0 for a non-feed source and for any run without `--delete` — there is no free
preview signal for this mechanism, since the sweep can only learn anything by making a network
request per candidate.

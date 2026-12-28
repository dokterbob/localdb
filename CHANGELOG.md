# Changelog

All notable changes to this project are documented in this file.

The format follows [Common Changelog](https://common-changelog.org).

## [0.3.0-rc.1] - 2026-12-28

Shared stores get authentication: the daemon and the MCP server now know who is asking, and
non-loopback binds require it. Search collapses repeated passages into one ranked result with
every occurrence cited, and the MCP tools return structured content. Release candidate: the
Homebrew tap keeps serving 0.2.1 until the final 0.3.0.

**Upgrading:** this release adds one schema migration (v9: the auth tables plus the built-in CLI
OAuth client). Run `localdb db migrate` once — localdb never migrates on open and refuses with a
hint until you do. Result `metadata` objects no longer list fields without a value; consumers that
expected every key to be present need adjusting. The macOS binary now declares a minimum of
macOS 14.0.

### Added

- Authentication across CLI, HTTP and MCP: bearer tokens, OAuth authorization-code login with
  PKCE (`localdb login` / `logout`), users and roles (`localdb user`), API keys (`localdb key`),
  per-store grants (`store grant` / `revoke`) and open or approval-based invites
  (`localdb invite`). `server.auth` defaults to `auto`: loopback stays trusted, any other bind
  enforces, and `off` on a non-loopback bind is a startup error
  ([#98](https://github.com/dokterbob/localdb/pull/98),
  [#150](https://github.com/dokterbob/localdb/pull/150))
- Store visibility from the CLI: `store add --visibility <private|shared>` and
  `store set-visibility`, with `store list` showing it; `store grant` and `invite create --store`
  on a private store now say how to proceed
  ([#424](https://github.com/dokterbob/localdb/pull/424))
- Passage grouping in search: repeated passages (equal stored text after Unicode and whitespace
  normalization, or identical stored vectors) return as one ranked result with compact occurrence
  citations; `--dedup off|text|text_and_vector` on CLI, HTTP and MCP
  ([#356](https://github.com/dokterbob/localdb/pull/356))
- MCP tools return `structuredContent` with a matching compact-JSON text block and advertise an
  `outputSchema`; `search` drops its trailing human-readable rendering and its `content_length`
  argument ([#425](https://github.com/dokterbob/localdb/pull/425))

### Changed

- Result `metadata` omits `null`, empty lists and empty objects on every surface (CLI `--json`,
  HTTP, MCP); stored metadata and its hash keep the full form
  ([#428](https://github.com/dokterbob/localdb/pull/428))
- The embedded ONNX Runtime is fetched at build time from Microsoft's signed NuGet package
  instead of the GitHub release assets that went away; same version, same sha256 verification
  ([#378](https://github.com/dokterbob/localdb/pull/378))
- Intel Macs build from source without the local ONNX backend (the pinned runtime ships no macOS
  x64 library); CoreML remains, and errors no longer suggest a rebuild that cannot work
  ([#414](https://github.com/dokterbob/localdb/pull/414))
- The macOS deployment target is pinned to 14.0 for Rust and the C/C++ dependencies alike, and
  macOS CI runs on `macos-26` ([#420](https://github.com/dokterbob/localdb/pull/420))

### Fixed

- Daemon-attached commands distinguish "no credential sent" and "`LOCALDB_API_KEY` rejected" from
  "cached login rejected" instead of always advising `localdb login`; exit code 6 throughout
  ([#416](https://github.com/dokterbob/localdb/pull/416))


## [0.2.1] - 2026-11-09

### Changed

- Security dependency bumps for 0.2.1; verify TLS against the OS trust store ([#363](https://github.com/dokterbob/localdb/pull/363)) ([`18dffed`](https://github.com/dokterbob/localdb/commit/18dffed70cc9904f26ebcce06ab3925bf4b5c3bf))


## [0.2.0] - 2026-09-06

Indexing gets dramatically cheaper on unchanged content: conditional GETs, a feed entry recheck
gate, and metadata-aware skips mean a re-index run now touches the network and the embedder only
for documents that actually changed. Search grows metadata filters, including all four date axes.

**Upgrading:** this release adds two schema migrations (v7: nullable source-claimed `modified_at`
plus `index_updated_at`; v8: conditional-GET validators and `last_checked_at`). Run
`localdb db migrate` once — localdb never migrates on open and refuses with a hint until you do.

### Added

- Search filters, identical across CLI, HTTP, and MCP: `--path`, `--mime`, and `-after`/`-before`
  bounds on all four date axes (`added`, `updated`, `modified`, `document`)
  ([#247](https://github.com/dokterbob/localdb/pull/247),
  [#298](https://github.com/dokterbob/localdb/pull/298),
  [#303](https://github.com/dokterbob/localdb/pull/303))
- Conditional GET for URL and feed fetches: `ETag`/`Last-Modified` validators are captured and
  replayed, so an unchanged document costs a `304` instead of a refetch and re-extraction
  ([#307](https://github.com/dokterbob/localdb/pull/307),
  [#308](https://github.com/dokterbob/localdb/pull/308),
  [#309](https://github.com/dokterbob/localdb/pull/309),
  [#310](https://github.com/dokterbob/localdb/pull/310))
- A recheck gate on feed entries: an entry whose feed claim is unchanged and whose last successful
  origin contact is within the recheck floor (the source’s refresh interval, floored at 24h) is
  skipped without any HTTP request, reported as "N rechecks deferred"; a quiet `304`-answering feed
  still drains overdue entries through a bounded due-entry revisit
  ([#331](https://github.com/dokterbob/localdb/pull/331),
  [#333](https://github.com/dokterbob/localdb/pull/333),
  [#334](https://github.com/dokterbob/localdb/pull/334),
  [#335](https://github.com/dokterbob/localdb/pull/335))
- `localdb index --refetch`: bypass the recheck gate and feed validators for one run, forcing a
  full re-check even when nothing looks stale
  ([#336](https://github.com/dokterbob/localdb/pull/336))
- Feed sources register with the daemon’s refresh scheduler, so a running daemon re-polls them on
  their configured interval ([#311](https://github.com/dokterbob/localdb/pull/311))
- A bounded liveness sweep under `index --delete` probes feed entries that scrolled off the feed
  window and prunes the ones the origin confirms gone (404/410)
  ([#312](https://github.com/dokterbob/localdb/pull/312))
- Document dates as first-class metadata: `dc:date` (with provenance) extracted from PDF, Office,
  HTML, EPUB and Markdown front matter, exposed on every document surface alongside the other
  three axes ([#280](https://github.com/dokterbob/localdb/pull/280),
  [#282](https://github.com/dokterbob/localdb/pull/282))

### Changed

- Incremental indexing is metadata-aware: a metadata-only change (title, authors, dates) updates
  the stored document without refetching, re-extracting, or re-embedding its content
  ([#176](https://github.com/dokterbob/localdb/pull/176),
  [#279](https://github.com/dokterbob/localdb/pull/279),
  [#281](https://github.com/dokterbob/localdb/pull/281))
- A source that claims no modification time no longer gets a fabricated one: `modified_at` is
  nullable end-to-end ([#283](https://github.com/dokterbob/localdb/pull/283),
  [#286](https://github.com/dokterbob/localdb/pull/286))
- `localdb init` is optional and honest: every command scaffolds implicitly on first use, and
  `init` reports exactly what it did ([#225](https://github.com/dokterbob/localdb/pull/225),
  [#256](https://github.com/dokterbob/localdb/pull/256))

### Fixed

- Search filter values are bound as SQL parameters instead of being interpolated
  ([#255](https://github.com/dokterbob/localdb/pull/255),
  [#295](https://github.com/dokterbob/localdb/pull/295))
- Search flags typed after the query words are parsed as flags instead of being swallowed into
  the query text ([#296](https://github.com/dokterbob/localdb/pull/296))
- `--json` error envelopes print to stdout, where the rest of the JSON output goes
  ([#263](https://github.com/dokterbob/localdb/pull/263))


## [0.1.0] - 2026-08-18

_First release._

localdb is a local-first knowledge server: one binary that indexes your files and URLs into a
local store and answers hybrid search queries with verifiable citations — from the terminal or
from any MCP-capable AI assistant. No Python, no Docker, no cloud, no API key; nothing needs to
be running for search.

### Added

- Hybrid search: BM25 (FTS5) + dense vectors (DiskANN, binary-quantized) fused with RRF,
  returning structured citations — URI, heading path, exact snippet, byte span, content hash and
  Dublin Core document metadata ([#92](https://github.com/dokterbob/localdb/pull/92),
  [#202](https://github.com/dokterbob/localdb/pull/202))
- In-process extraction to Markdown for plain text, HTML, PDF (with page-number citations),
  Office documents (DOCX/PPTX/XLSX/XLS/CSV) and EPUB
  ([#151](https://github.com/dokterbob/localdb/pull/151),
  [#169](https://github.com/dokterbob/localdb/pull/169))
- Sources: local files and directories, URLs, and Atom/RSS feeds with per-source refresh
  intervals ([#170](https://github.com/dokterbob/localdb/pull/170))
- Local embeddings by default — `pplx-embed-context-v1-0.6b`, a context-aware late-chunking
  model (ONNX on CPU; CoreML on the Apple Silicon Neural Engine automatically) — with hosted
  alternatives (OpenAI-compatible, Perplexity, Voyage)
- MCP server (`localdb mcp`) with `search`, `get_document`, `get_chunks` and `list_stores`
  tools, over stdio or HTTP ([#145](https://github.com/dokterbob/localdb/pull/145))
- CLI: `init`, `add`, `store`, `source`, `document`, `index`, `search`, `status`, `db`, `job`,
  `completions` — human-readable output with `--json` everywhere, stable exit codes, and
  multi-store scoping via a repeatable `--store` filter
  ([#203](https://github.com/dokterbob/localdb/pull/203),
  [#231](https://github.com/dokterbob/localdb/pull/231))
- Experimental HTTP daemon (`localdb serve`): REST API under `/v1`, shared unified database with
  the CLI, async ingestion job queue with live SSE progress, cancellation and a configurable
  worker pool, plus file watching ([#212](https://github.com/dokterbob/localdb/pull/212),
  [#226](https://github.com/dokterbob/localdb/pull/226),
  [#227](https://github.com/dokterbob/localdb/pull/227))
- Explicit, reversible schema migrations (`localdb db migrate` / `downgrade` / `vacuum`)
  ([#152](https://github.com/dokterbob/localdb/pull/152))
- Implicit first-run scaffolding and a versioned, JSON-Schema-validated YAML config
  ([#215](https://github.com/dokterbob/localdb/pull/215))
- Distribution: Homebrew tap (`brew install dokterbob/localdb/localdb`) with shell completions
  and opt-in `brew services` daemon, shell installer, and signed/attested tarballs for macOS
  (Apple Silicon, CoreML built in) and Linux (x86_64 + arm64, glibc ≥ 2.35)
  ([#232](https://github.com/dokterbob/localdb/pull/232),
  [#233](https://github.com/dokterbob/localdb/pull/233))

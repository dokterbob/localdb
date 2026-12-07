use std::path::{Path, PathBuf};
use std::sync::Arc;

use fetch::HttpUrlFetcher;
use tokio::sync::RwLock;

use crate::auth::rate_limit::AbuseLimiter;
use crate::auth::{AuthMode, ServerAuthService};
use localdb_core::auth::{resolve_store_refs, StoreRef};
use localdb_core::{
    config::{
        policy::compute_policy_version,
        schema::{EmbeddingPolicy, HttpConfig, IndexingPolicyConfig, ProviderConfig, RawConfig},
    },
    get_document_detail_scoped,
    ingestion::now_rfc3339,
    store_factory, DeletionPolicy, DocumentDetail, DocumentInfo, Embedder, Error, IndexJobScope,
    IndexJobStats, ProgressSink, SourceRow, Store, StoreBackend, StoreBackendConfig, StoreRow,
    StoreVisibility,
};
use store_libsql::{LibsqlAuthStore, SqliteBackend};

use crate::{job_exec, job_queue::JobQueue, scheduler::UrlRefreshScheduler};

/// Effective config built from the DB.
#[derive(Debug, Clone)]
pub struct EffectiveConfig {
    pub stores: Vec<EffectiveStore>,
}

/// A DB-backed store record for search/status use.
#[derive(Debug, Clone)]
pub struct EffectiveStore {
    pub name: String,
    pub id: String,
    pub visibility: String,
    pub backend: String,
    pub indexing: localdb_core::config::schema::IndexingPolicyConfig,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SourceRecord {
    pub id: String,
    pub store_id: String,
    pub kind: String,
    pub spec: serde_json::Value,
    pub preset: String,
    /// Raw refresh-interval string as given at creation time (e.g. "24h").
    /// Persisted for url and feed sources; `None` otherwise. #116: surfaced
    /// here so both surfaces (server response, `cli source list --json`)
    /// can report it without a separate lookup.
    #[serde(default)]
    pub refresh: Option<String>,
}

/// Shared application state for all handlers.
#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

/// Cached embedder plus the `(EmbeddingPolicy, providers snapshot, http
/// config)` key that produced it. See `Inner::embedder_cache` /
/// `AppState::get_or_build_embedder`.
type EmbedderCacheEntry = (
    EmbeddingPolicy,
    Vec<ProviderConfig>,
    HttpConfig,
    Arc<dyn Embedder>,
);

/// Cached HTTP fetcher pair (`(unrestricted, public_only)`, the split
/// `fetch::HttpUrlFetcher::new_pair` returns — see `job_exec::JobExecDeps::fetchers`'s
/// doc comment for why that split must never collapse) plus the `HttpConfig`
/// that produced it. See `Inner::fetcher_cache` / `AppState::get_or_build_fetchers`.
type FetcherCacheEntry = (HttpConfig, Arc<(HttpUrlFetcher, HttpUrlFetcher)>);

#[derive(Clone)]
pub struct AuthContext {
    auth: Arc<ServerAuthService>,
    auth_store: Arc<LibsqlAuthStore>,
    mode: AuthMode,
    setup_code_hash: Arc<std::sync::RwLock<Option<String>>>,
}

impl AuthContext {
    pub fn new(auth_store: Arc<LibsqlAuthStore>, mode: AuthMode) -> Self {
        Self {
            auth: Arc::new(ServerAuthService::new(auth_store.clone())),
            auth_store,
            mode,
            setup_code_hash: Arc::new(std::sync::RwLock::new(None)),
        }
    }
}

struct Inner {
    auth_context: AuthContext,
    yaml_config: RawConfig,
    data_dir: PathBuf,
    models_dir: PathBuf,
    backend: Arc<dyn StoreBackend>,
    default_indexing_policy: IndexingPolicyConfig,
    default_policy_version: String,
    job_queue: JobQueue,
    url_scheduler: UrlRefreshScheduler,
    /// Per-client-IP rate limiter for the public auth routes
    /// (specs/05-surfaces.md §3.1), built once from `yaml_config.server.
    /// abuse_limits` at construction time (there is no config hot-reload,
    /// §3-config §5, so this never needs rebuilding for the process's
    /// lifetime).
    abuse_limiter: AbuseLimiter,
    /// Shared embedder keyed by model policy, providers, and HTTP settings.
    embedder_cache: RwLock<Option<EmbedderCacheEntry>>,
    /// Shared HTTP fetchers keep per-host pacing and cooldowns process-wide.
    fetcher_cache: RwLock<Option<FetcherCacheEntry>>,
    /// Test-only construction counter for the `embed::create_embedder` call
    /// made by `get_or_build_embedder`, so tests can assert the embedder is
    /// built once per distinct `EmbeddingPolicy` rather than once per job.
    /// Scoped to this `AppState`'s own `Inner` rather than a shared
    /// process-wide static (contrast `cli::cmds::index::EMBEDDER_BUILD_COUNT`,
    /// which is safe as a static only because it is exercised by exactly one
    /// test in that crate) — nearly every job-executing test in this crate
    /// exercises `get_or_build_embedder` indirectly, so a shared static would
    /// have every one of them stomp on the same counter under `cargo test`'s
    /// default parallel test threads. Per-instance sidesteps that: each
    /// test's own `AppState` counts only its own builds. Compiled out
    /// entirely in non-test builds.
    #[cfg(test)]
    embedder_build_count: std::sync::atomic::AtomicUsize,
}

impl AppState {
    /// Create a new `AppState`, opening its own connection to `localdb.db`.
    ///
    /// This is the daemon's own constructor — used by `start_daemon`, where
    /// no connection to the store exists yet. Delegates the actual field
    /// assembly to [`Self::from_backend`] once the connection is open.
    pub async fn new(
        yaml_config: RawConfig,
        data_dir: PathBuf,
        models_dir: PathBuf,
        job_queue: JobQueue,
        url_scheduler: UrlRefreshScheduler,
        auth_mode: AuthMode,
    ) -> Result<Self, Error> {
        let embedding_policy = &yaml_config.defaults.indexing.embedding;
        let providers = &yaml_config.providers;
        let (dim, encoding) =
            embed::infer_dim_encoding(embedding_policy, providers).map_err(|e| {
                Error::InvalidConfig {
                    message: format!("cannot determine embedding shape for daemon: {e}"),
                }
            })?;
        let db_path = data_dir.join("localdb.db");
        let config = StoreBackendConfig::local_path(db_path, dim, encoding);
        let backend = Arc::new(SqliteBackend::open(config).await?);
        let auth_store = Arc::new(backend.auth_store());
        let auth_context = AuthContext::new(auth_store, auth_mode);

        Ok(Self::from_backend(
            yaml_config,
            data_dir,
            models_dir,
            backend,
            job_queue,
            url_scheduler,
            auth_context,
        ))
    }

    /// Create a new `AppState` around an already-open backend (issue #187
    /// stage 3).
    ///
    /// For embedded/in-process use: the CLI's `index` and `source add`
    /// commands already hold an open `StoreBackend` connection to
    /// `localdb.db` (via `AppDb::open`/`load_app_db`) by the time they need
    /// to run a job through `job_exec::run_job` — opening a second
    /// connection here would be wasteful, and more importantly,
    /// `SqliteBackend::open` (what `Self::new` calls) enforces a
    /// schema-version migration guard on every open; embedded mode must pay
    /// that cost at most once per process, not once for the CLI's own
    /// `AppDb::open` *and again* for a second `AppState`-owned connection to
    /// the same file.
    ///
    /// No I/O happens here — everything this constructor does is derived
    /// from `yaml_config` alone (mirroring `Self::new`'s
    /// `default_indexing_policy`/`default_policy_version` derivation
    /// exactly, so the two constructors can never drift apart on what an
    /// `AppState`'s default indexing policy is) or is simply stored as
    /// given. In particular, nothing here assumes the backend was *just*
    /// opened: `default_indexing_policy`/`default_policy_version` come from
    /// the YAML config, not from a query against the backend, and every
    /// other `Inner` field is either caller-supplied already or has no
    /// dependency on connection freshness.
    pub fn from_backend(
        yaml_config: RawConfig,
        data_dir: PathBuf,
        models_dir: PathBuf,
        backend: Arc<dyn StoreBackend>,
        job_queue: JobQueue,
        url_scheduler: UrlRefreshScheduler,
        auth_context: AuthContext,
    ) -> Self {
        let default_indexing_policy = yaml_config.defaults.indexing.clone();
        let default_policy_version = compute_policy_version(&default_indexing_policy);
        let abuse_limiter = AbuseLimiter::new(&yaml_config.server.abuse_limits);

        Self {
            inner: Arc::new(Inner {
                yaml_config,
                auth_context,
                data_dir,
                models_dir,
                backend,
                default_indexing_policy,
                default_policy_version,
                job_queue,
                url_scheduler,
                abuse_limiter,
                embedder_cache: RwLock::new(None),
                fetcher_cache: RwLock::new(None),
                #[cfg(test)]
                embedder_build_count: std::sync::atomic::AtomicUsize::new(0),
            }),
        }
    }

    /// Access the job queue.
    pub fn job_queue(&self) -> &JobQueue {
        &self.inner.job_queue
    }

    pub fn data_dir(&self) -> &PathBuf {
        &self.inner.data_dir
    }

    /// The directory `embed::create_embedder` should cache/load local model
    /// weights from (mirrors the CLI's `ResolvedPaths::models_dir`).
    pub fn models_dir(&self) -> &Path {
        &self.inner.models_dir
    }

    pub fn backend(&self) -> &dyn StoreBackend {
        self.inner.backend.as_ref()
    }

    pub fn backend_arc(&self) -> Arc<dyn StoreBackend> {
        self.inner.backend.clone()
    }

    /// Get the effective config (DB-backed stores only).
    pub async fn effective_config(&self) -> Result<EffectiveConfig, Error> {
        let runtime_stores = self.inner.backend.list_stores().await?;
        let mut stores = Vec::new();
        for store in runtime_stores {
            let indexing: localdb_core::config::schema::IndexingPolicyConfig =
                serde_json::from_str(&store.indexing_policy).map_err(|e| Error::Internal {
                    message: format!(
                        "invalid indexing_policy JSON for store '{}': {e}",
                        store.name
                    ),
                    correlation_id: "effective_config_policy_parse".into(),
                })?;
            stores.push(EffectiveStore {
                name: store.name,
                id: store.id,
                visibility: store_visibility_to_str(&store.visibility).to_string(),
                backend: store.backend,
                indexing,
            });
        }
        Ok(EffectiveConfig { stores })
    }

    /// The YAML config as loaded at startup. There is no hot-reload
    /// (specs/03-config.md §5): this reflects startup state for the process
    /// lifetime.
    pub fn yaml_config(&self) -> &RawConfig {
        &self.inner.yaml_config
    }

    /// The configured `server.public_url`, if any (specs/03-config.md §1) —
    /// the OAuth discovery base-URL resolution's preferred source
    /// (`server::auth::base_url::resolve_base_url`).
    pub fn public_url(&self) -> Option<&str> {
        self.inner.yaml_config.server.public_url.as_deref()
    }

    /// The auth policy service, backed by the same persistent unified
    /// database as `backend()`.
    pub fn auth(&self) -> &Arc<ServerAuthService> {
        &self.inner.auth_context.auth
    }

    /// The raw `AuthStore` behind `auth()` (setup-code bootstrap, tests).
    pub fn auth_store(&self) -> &Arc<LibsqlAuthStore> {
        &self.inner.auth_context.auth_store
    }

    /// The auth enforcement mode resolved at startup.
    pub fn auth_mode(&self) -> AuthMode {
        self.inner.auth_context.mode
    }

    /// The per-client-IP rate limiter for the public auth routes.
    pub fn abuse_limiter(&self) -> &AbuseLimiter {
        &self.inner.abuse_limiter
    }

    /// Record the blake3 hash of the one-time setup code (D3b). Called once
    /// at startup by `auth::generate_setup_code_if_needed`.
    pub fn set_setup_code_hash(&self, hash: String) {
        *self
            .inner
            .auth_context
            .setup_code_hash
            .write()
            .expect("setup_code_hash lock poisoned") = Some(hash);
    }

    /// The held setup-code hash, if a code was generated at startup.
    /// `/authorize` verifies a presented code against this hash to
    /// bootstrap the first admin user.
    pub fn setup_code_hash(&self) -> Option<String> {
        self.inner
            .auth_context
            .setup_code_hash
            .read()
            .expect("setup_code_hash lock poisoned")
            .clone()
    }

    pub fn auth_context(&self) -> AuthContext {
        self.inner.auth_context.clone()
    }

    /// Get the embedder for `yaml`'s embedding policy, building it only when
    /// the policy, the provider settings it resolves against, or the
    /// outbound HTTP policy have changed since the last build (Codex review
    /// finding F2, issue #187; extended for finding H1, issue #212, and for
    /// `http:` at finding 1 of the issue #207 adversarial review).
    ///
    /// Before this cache existed, every job execution called
    /// `embed::create_embedder` from scratch — for the default local
    /// ONNX/CoreML provider that reloads the model weights on every single
    /// job. The single-slot cache below is keyed by `EmbeddingPolicy`
    /// (`yaml.defaults.indexing.embedding`, the model+provider pair that
    /// determines embedder identity), the full `yaml.providers` snapshot,
    /// and `yaml.http`: the same policy over an unchanged providers list and
    /// `http:` block hits the cache; a changed policy, a changed `providers`
    /// entry (e.g. a hosted provider's `base_url`/`api_key_env` edited under
    /// an otherwise unchanged policy), or a changed `http:` block (e.g.
    /// `max_retries`/`user_agent` edited for a hosted provider's client),
    /// misses and rebuilds. Comparing the whole `Vec`/`HttpConfig` rather
    /// than isolating "the provider this policy resolves to" is deliberate —
    /// simpler, and an unrelated provider/http edit costing one extra
    /// rebuild is an acceptable trade. The daemon passes its startup configuration.
    pub async fn get_or_build_embedder(
        &self,
        yaml: &RawConfig,
    ) -> Result<Arc<dyn Embedder>, Error> {
        let policy = &yaml.defaults.indexing.embedding;
        let providers = &yaml.providers;
        let http = &yaml.http;

        // Fast path: an unchanged policy + providers + http snapshot only
        // ever needs a read lock.
        {
            let cache = self.inner.embedder_cache.read().await;
            if let Some((cached_policy, cached_providers, cached_http, embedder)) = cache.as_ref() {
                if cached_policy == policy && cached_providers == providers && cached_http == http {
                    return Ok(embedder.clone());
                }
            }
        }

        let mut cache = self.inner.embedder_cache.write().await;
        // Re-check under the write lock: another caller may have already
        // rebuilt for this exact policy + providers + http snapshot while we
        // were waiting on it.
        if let Some((cached_policy, cached_providers, cached_http, embedder)) = cache.as_ref() {
            if cached_policy == policy && cached_providers == providers && cached_http == http {
                return Ok(embedder.clone());
            }
        }

        // Build while still holding the write lock. This is deliberate: it
        // guarantees at most one embedder is ever built per policy change —
        // the write-lock + double-checked-cache pattern serializes concurrent
        // builders safely. With `server.job_workers` > 1 (issue #208), two
        // cross-store jobs can race to build the cache on a cold start (or
        // after a policy change) and one simply waits behind the lock;
        // correctness is unchanged, the only cost is transient latency for
        // whichever job waits.
        let policy_owned = policy.clone();
        let providers_owned = providers.clone();
        let providers_for_build = providers_owned.clone();
        let http_owned = http.clone();
        let http_settings_for_build = fetch::http::HttpSettings::from(&http_owned);
        let models_dir = self.inner.models_dir.clone();
        let built = localdb_core::run_blocking(move || {
            embed::create_embedder(
                &policy_owned,
                &providers_for_build,
                Some(&models_dir),
                &http_settings_for_build,
            )
        })?;
        let embedder: Arc<dyn Embedder> = Arc::from(built);

        #[cfg(test)]
        self.inner
            .embedder_build_count
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

        *cache = Some((
            policy.clone(),
            providers_owned,
            http_owned,
            embedder.clone(),
        ));
        Ok(embedder)
    }

    /// Get the HTTP fetcher pair for `yaml.http`, building it only when the
    /// outbound HTTP policy has changed since the last build (issue #208 PR
    /// #227 review — see `Inner::fetcher_cache`'s doc comment for the full
    /// rationale).
    ///
    /// Same double-checked-locking shape as [`Self::get_or_build_embedder`]
    /// immediately above, for the same reason: with `server.job_workers` > 1
    /// two cross-store jobs can race to build the cache on a cold start (or
    /// with different HTTP settings), and one simply waits behind the
    /// write lock — correctness is unchanged, the only cost is transient
    /// latency for whichever job waits. Returns the cache's own `Arc` (not
    /// an unwrapped tuple) so a caller building many jobs in sequence only
    /// ever pays one cheap `Arc::clone` per call, and so a test can assert
    /// sharing directly via `Arc::ptr_eq` — see
    /// `get_or_build_fetchers_builds_once_across_repeated_calls` below.
    pub async fn get_or_build_fetchers(
        &self,
        yaml: &RawConfig,
    ) -> Result<Arc<(HttpUrlFetcher, HttpUrlFetcher)>, Error> {
        let http = &yaml.http;

        // Fast path: an unchanged http snapshot only ever needs a read lock.
        {
            let cache = self.inner.fetcher_cache.read().await;
            if let Some((cached_http, pair)) = cache.as_ref() {
                if cached_http == http {
                    return Ok(pair.clone());
                }
            }
        }

        let mut cache = self.inner.fetcher_cache.write().await;
        // Re-check under the write lock: another caller may have already
        // rebuilt for this exact http snapshot while we were waiting on it.
        if let Some((cached_http, pair)) = cache.as_ref() {
            if cached_http == http {
                return Ok(pair.clone());
            }
        }

        let http_owned = http.clone();
        let settings = fetch::http::HttpSettings::from(&http_owned);
        // `new_pair` shares one `HostLimiter` between the two fetchers
        // (issue #207) so per-host pacing holds across both surfaces a run
        // touches a host through — see `job_exec::JobExecDeps::fetchers`'s
        // doc comment for why the unrestricted/public-only split itself
        // must be preserved by every caller of this cache.
        let pair = Arc::new(HttpUrlFetcher::new_pair(&settings)?);

        *cache = Some((http_owned, pair.clone()));
        Ok(pair)
    }

    /// Run one scoped index job end to end: resolve `scope`'s sources,
    /// build/reuse the cached embedder only if there's actually something to
    /// index, assemble `JobExecDeps`, and hand off to `job_exec::run_job`.
    ///
    /// Factored out of `handlers::jobs::create_job` and
    /// `UrlRefreshScheduler::tick` (#187 review, DRY finding): both ran this
    /// exact sequence — differing only in `deletion` (an HTTP caller's
    /// explicit policy vs. the scheduler's hardcoded `Retain`, issues
    /// #156/#185), `refetch` (an HTTP caller's explicit flag vs. the
    /// scheduler's hardcoded `false` — a scheduled refresh is never the
    /// `--refetch` bypass), and in what happens to the result afterward (the HTTP path
    /// returns it as the job's stats; the scheduler also stamps
    /// `last_refreshed` once it settles). Both call sites still resolve
    /// `sources` before deciding whether to build an embedder or fetch a
    /// fetcher pair — never pay for a (potentially huge) embedding model, or
    /// populate the fetcher cache, just to discover the scope is empty or
    /// unresolvable (Codex review finding G1, issue #187).
    ///
    /// This is *the* call site (issue #208 PR #227 review) that makes every
    /// daemon job share one `AppState`-cached fetcher pair per `http:`
    /// config, closing the per-host pacing gap `server.job_workers` > 1
    /// otherwise opened — see `Inner::fetcher_cache`'s doc comment.
    pub(crate) async fn run_scoped_job(
        &self,
        store_row: &StoreRow,
        scope: IndexJobScope,
        deletion: DeletionPolicy,
        refetch: bool,
        progress: ProgressSink,
    ) -> Result<IndexJobStats, Error> {
        let yaml = self.yaml_config();
        let sources = job_exec::resolve_job_sources(self.backend(), &store_row.id, &scope).await?;
        let embedder = if sources.is_empty() {
            None
        } else {
            Some(self.get_or_build_embedder(yaml).await?)
        };
        let fetchers = if sources.is_empty() {
            None
        } else {
            Some((*self.get_or_build_fetchers(yaml).await?).clone())
        };
        let deps = job_exec::JobExecDeps {
            backend: self.backend(),
            yaml,
            models_dir: self.models_dir(),
            embedder,
            fetchers,
            progress: Some(progress),
            on_source_error: None,
        };
        job_exec::run_job(store_row, scope, deletion, refetch, deps)
            .await
            .map(|(stats, _embedder)| stats)
    }

    /// Add a runtime-owned store.
    ///
    /// Returns `Error::InvalidRequest` if a store with the same name already exists.
    pub async fn add_store(&self, name: &str, visibility: &str) -> Result<Store, Error> {
        if self.inner.backend.get_store_by_name(name).await?.is_some() {
            return Err(Error::InvalidRequest {
                message: format!("store '{name}' already exists"),
            });
        }

        let vis_enum = match visibility {
            "shared" => StoreVisibility::Shared,
            "private" => StoreVisibility::Private,
            _ => {
                return Err(Error::InvalidRequest {
                    message: format!(
                        "unknown visibility '{visibility}'; expected 'private' or 'shared'"
                    ),
                })
            }
        };
        let row = store_factory::default_store_row(
            name,
            vis_enum.clone(),
            &self.inner.default_indexing_policy,
            &self.inner.default_policy_version,
        )?;
        let id = row.id.clone();

        self.inner.backend.upsert_store(&row).await?;

        Ok(Store {
            id,
            name: name.to_string(),
            visibility: vis_enum,
            backend: localdb_core::BackendConfig {
                kind: "libsql".to_string(),
                connection: Default::default(),
            },
            indexing: localdb_core::IndexingPolicy {
                chunking: localdb_core::ChunkingConfig {
                    preset: "prose".to_string(),
                    max_chars: None,
                    overlap_chars: None,
                },
                embedding: localdb_core::EmbeddingConfig {
                    provider: "local-onnx".to_string(),
                    model: "default".to_string(),
                },
            },
        })
    }

    /// Remove a runtime-owned store by name.
    ///
    /// Returns `Error::StoreNotFound` if the store doesn't exist.
    /// Returns `Error::Internal` when polled outside a Tokio runtime, before
    /// touching anything: the removal runs on a spawned task (below), and
    /// spawning needs a runtime to spawn onto.
    pub async fn remove_store(&self, name: &str) -> Result<(), Error> {
        let runtime = tokio::runtime::Handle::try_current().map_err(|e| Error::Internal {
            message: format!("store removal needs a Tokio runtime: {e}"),
            correlation_id: "server_remove_store_task".to_string(),
        })?;
        let row = self
            .inner
            .backend
            .get_store_by_name(name)
            .await?
            .ok_or_else(|| Error::StoreNotFound {
                id: name.to_string(),
            })?;
        // The delete and the unregister after it run on a task of their own,
        // so a caller dropped part-way (an HTTP client disconnecting from
        // `DELETE /v1/stores/{name}`) cannot leave the store deleted with its
        // sources still scheduled — a retry would answer 404 before reaching
        // them, and every tick would keep submitting refreshes for them.
        let state = self.clone();
        let deleted = runtime
            .spawn(async move { state.delete_store_row(&row.id).await })
            .await
            .map_err(|e| Error::Internal {
                message: format!("store removal task did not complete: {e}"),
                correlation_id: "server_remove_store_task".to_string(),
            })??;
        if !deleted {
            return Err(Error::StoreNotFound {
                id: name.to_string(),
            });
        }
        Ok(())
    }

    /// Delete store row `row_id`, then unregister its sources from the
    /// refresh scheduler. Returns whether the row was still there to delete.
    ///
    /// The sources are unregistered only once the delete has succeeded (or
    /// found the row already gone): a failed delete leaves the store and its
    /// sources in place, and they keep refreshing.
    async fn delete_store_row(&self, row_id: &str) -> Result<bool, Error> {
        let src_rows = self.inner.backend.list_sources(row_id).await?;
        let deleted = self.inner.backend.delete_store(row_id).await?;
        self.inner
            .url_scheduler
            .unregister_all(src_rows.iter().map(|src| src.id.as_str()))
            .await;
        Ok(deleted)
    }

    /// Get a store by name.
    pub async fn get_store_by_name(&self, name: &str) -> Result<StoreRecord, Error> {
        let effective = self.effective_config().await?;
        effective
            .stores
            .iter()
            .find(|s| s.name == name)
            .map(|s| StoreRecord {
                name: s.name.clone(),
                id: s.id.clone(),
                visibility: s.visibility.clone(),
                backend: s.backend.clone(),
            })
            .ok_or_else(|| Error::StoreNotFound {
                id: name.to_string(),
            })
    }

    /// Add a source to a store.
    ///
    /// Returns `Error::StoreNotFound` if the store doesn't exist.
    pub async fn add_source(
        &self,
        store_name: &str,
        kind: &str,
        spec: serde_json::Value,
        preset: &str,
        refresh: Option<&str>,
    ) -> Result<SourceRecord, Error> {
        let store_row = self
            .inner
            .backend
            .get_store_by_name(store_name)
            .await?
            .ok_or_else(|| Error::StoreNotFound {
                id: store_name.to_string(),
            })?;
        let store_id = store_row.id;
        let localdb_core::source::ParsedSourceSpec {
            kind: kind_enum,
            root,
            url,
            include,
            exclude,
            config_json,
        } = localdb_core::source::parse_source_spec(kind, &spec)?;

        // Validate refresh interval before persisting anything.
        let interval_secs = match refresh {
            Some(r) => localdb_core::config::validate_refresh_interval(r)?,
            None => None,
        };

        // Feed sources persist+validate `refresh` exactly like url sources,
        // and are registered with the scheduler below on the same terms.
        if refresh.is_some()
            && kind_enum != localdb_core::types::SourceKind::Url
            && kind_enum != localdb_core::types::SourceKind::Feed
        {
            return Err(Error::InvalidRequest {
                message: "refresh is only supported for URL and feed sources".to_string(),
            });
        }

        let id = localdb_core::new_ulid();
        let source_row = SourceRow {
            id: id.clone(),
            store_id: store_id.clone(),
            kind: kind_enum.clone(),
            root,
            url: url.clone(),
            include,
            exclude,
            preset: preset.to_string(),
            refresh: refresh.map(|s| s.to_string()),
            created_at: now_rfc3339(),
            config_json,
            // A freshly created source has no prior conditional-GET history
            // to replay — only `job_exec`'s validator-refresh persistence
            // hop ever writes these columns, against an existing row.
            feed_etag: None,
            feed_last_modified: None,
            feed_inputs_digest: None,
        };
        self.inner.backend.upsert_source(&source_row).await?;

        // Register URL and feed sources with the scheduler so refresh runs without a restart.
        if matches!(
            kind_enum,
            localdb_core::types::SourceKind::Url | localdb_core::types::SourceKind::Feed
        ) {
            if let Some(u) = url {
                self.inner
                    .url_scheduler
                    .register(
                        id.clone(),
                        store_id.clone(),
                        store_name.to_string(),
                        u,
                        interval_secs,
                    )
                    .await;
            }
        }

        // Return the row as persisted, not the raw request — defaults filled
        // in during persistence (or future normalization) must be reflected
        // in the 201 body so it matches a subsequent GET (#197).
        source_row_to_record(source_row)
    }

    /// Look up a store's row by name.
    ///
    /// Returns `Error::StoreNotFound` if no store has that name. Handlers
    /// resolve the name once through this (or `list_stores`) and hand the
    /// row to the data calls below, so an authorization check and the data
    /// it guards always concern the same store id.
    pub async fn store_row(&self, name: &str) -> Result<StoreRow, Error> {
        self.inner
            .backend
            .get_store_by_name(name)
            .await?
            .ok_or_else(|| Error::StoreNotFound {
                id: name.to_string(),
            })
    }

    /// Resolve persisted store ids to `{id, name}` refs for output: one
    /// `list_stores` read, then `resolve_store_refs` (sorted by name; an id
    /// whose store no longer exists is dropped).
    pub async fn store_refs(&self, ids: &[String]) -> Result<Vec<StoreRef>, Error> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let stores = self.inner.backend.list_stores().await?;
        Ok(resolve_store_refs(ids, &stores))
    }

    /// List the sources of an already-resolved store, by its id.
    pub async fn list_sources(&self, store: &StoreRow) -> Result<Vec<SourceRecord>, Error> {
        self.inner
            .backend
            .list_sources(&store.id)
            .await?
            .into_iter()
            .map(source_row_to_record)
            .collect()
    }

    /// List a page of documents in an already-resolved store, ordered by
    /// `uri`, optionally filtered to a single source, plus the un-paginated
    /// total.
    ///
    /// Only `store.id` is consulted. An unknown `source_id` is a pure filter,
    /// not an error — see `StoreBackend::list_documents`'s doc comment.
    /// `limit`/`offset` are forwarded to the backend, which performs the
    /// pagination in its own query rather than this loading every document
    /// in the store.
    pub async fn list_documents(
        &self,
        store: &StoreRow,
        source_id: Option<&str>,
        limit: Option<usize>,
        offset: usize,
    ) -> Result<(Vec<DocumentInfo>, u64), Error> {
        let items = self
            .inner
            .backend
            .list_documents(&store.id, source_id, limit, offset)
            .await?;
        let total = self
            .inner
            .backend
            .count_documents(&store.id, source_id)
            .await?;
        Ok((items, total))
    }

    /// Look up a single document by id among `store_ids`, the caller's
    /// selected readable stores, already resolved.
    ///
    /// Only those stores are searched: one id SQL-scopes the lookup, and
    /// several are searched one by one, so the ambiguity error means two or
    /// more of the *selected* stores hold the id, and a document held only
    /// elsewhere is `ResourceNotFound`. Callers pass a non-empty list —
    /// `get_document_detail_scoped` treats an empty one as an unscoped,
    /// every-store lookup, which no caller-scoped read may make.
    pub async fn get_document(
        &self,
        doc_id: &str,
        store_ids: &[String],
    ) -> Result<DocumentDetail, Error> {
        get_document_detail_scoped(self.backend(), doc_id, store_ids, true).await
    }

    /// Remove a source by ID.
    ///
    /// Returns `Error::SourceNotFound` if the source doesn't exist.
    pub async fn remove_source(&self, source_id: &str) -> Result<(), Error> {
        let deleted = self.inner.backend.delete_source(source_id).await?;
        if !deleted {
            return Err(Error::SourceNotFound {
                id: source_id.to_string(),
            });
        }
        self.inner.url_scheduler.unregister(source_id).await;
        Ok(())
    }

    /// Get a source by ID.
    pub async fn get_source(&self, source_id: &str) -> Result<SourceRecord, Error> {
        let source = self
            .inner
            .backend
            .get_source(source_id)
            .await?
            .ok_or_else(|| Error::SourceNotFound {
                id: source_id.to_string(),
            })?;
        source_row_to_record(source)
    }

    /// Update a runtime-owned store's mutable fields.
    ///
    /// Returns `Error::StoreNotFound` if the store doesn't exist.
    pub async fn update_store(&self, name: &str, visibility: Option<&str>) -> Result<(), Error> {
        let row = self
            .inner
            .backend
            .get_store_by_name(name)
            .await?
            .ok_or_else(|| Error::StoreNotFound {
                id: name.to_string(),
            })?;
        let vis_new = match (visibility, &row.visibility) {
            (Some("shared"), _) => StoreVisibility::Shared,
            (Some("private"), _) => StoreVisibility::Private,
            (Some(other), _) => {
                return Err(Error::InvalidRequest {
                    message: format!("unknown visibility '{other}'"),
                })
            }
            (None, v) => v.clone(),
        };
        let updated = StoreRow {
            visibility: vis_new,
            ..row
        };
        self.inner.backend.upsert_store(&updated).await?;
        Ok(())
    }
}

pub(crate) fn store_visibility_to_str(visibility: &StoreVisibility) -> &'static str {
    match visibility {
        StoreVisibility::Private => "private",
        StoreVisibility::Shared => "shared",
    }
}

fn source_row_to_record(row: SourceRow) -> Result<SourceRecord, Error> {
    let (kind, spec) = match row.kind {
        localdb_core::types::SourceKind::Path => {
            let root = row.root.ok_or_else(|| Error::Internal {
                message: format!("path source '{}' has no root", row.id),
                correlation_id: "server_source_row_path".to_string(),
            })?;
            (
                "path".to_string(),
                serde_json::json!({"root": root, "include": row.include, "exclude": row.exclude}),
            )
        }
        localdb_core::types::SourceKind::Url => {
            let url = row.url.ok_or_else(|| Error::Internal {
                message: format!("url source '{}' has no url", row.id),
                correlation_id: "server_source_row_url".to_string(),
            })?;
            ("url".to_string(), serde_json::json!({"url": url}))
        }
        // Mechanical fix to keep this match exhaustive after adding
        // `SourceKind::Feed` (issue #116) — full feed HTTP wiring
        // (scheduler registration, refresh handling) is done elsewhere;
        // this only shapes the JSON `spec` for list/get responses.
        localdb_core::types::SourceKind::Feed => {
            let url = row.url.ok_or_else(|| Error::Internal {
                message: format!("feed source '{}' has no url", row.id),
                correlation_id: "server_source_row_feed".to_string(),
            })?;
            let feed_config =
                localdb_core::source::parse_feed_config_json(row.config_json.as_deref());
            (
                "feed".to_string(),
                serde_json::json!({
                    "url": url,
                    "max_entries": feed_config.max_entries,
                    "fetch_full_content": feed_config.fetch_full_content,
                }),
            )
        }
    };
    Ok(SourceRecord {
        id: row.id,
        store_id: row.store_id,
        kind,
        spec,
        preset: row.preset,
        refresh: row.refresh,
    })
}

/// A store record as returned by the API.
///
/// `id` (issue #187 stage 5): needed so `POST /v1/stores`'s response can
/// carry the same `{status, name, id}` shape the embedded `store add` path
/// has always returned in `--json` mode — without it, the CLI's daemon-aware
/// dispatch table would have no way to render an identical `Outcome` for both
/// transports. Populated on every handler (`list_stores`, `create_store`,
/// `get_store`, `patch_store`) rather than only `create_store`, so the type
/// never has a "sometimes has an id" ambiguity.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StoreRecord {
    pub name: String,
    pub id: String,
    pub visibility: String,
    pub backend: String,
}

#[cfg(test)]
mod tests;

# Release engineering

This document captures how the release pipeline works, what each artifact contains, and how to cut a
new release.

## Overview

The pipeline has two halves:

1. **release-plz** (`.github/workflows/release-plz.yml`, config `release-plz.toml`) maintains a
   rolling **release PR** on every push to `main`: it bumps `[workspace.package].version` (all
   crates inherit it — never hand-bump, with the one exception described under "Cutting the final
   after an rc" below), rewrites the internal `version = "X.Y.Z"` dependency requirements, and
   updates `CHANGELOG.md` via `cliff.toml` (Common Changelog style). **Merging that PR cuts the
   release**: the same workflow then pushes the bare `vX.Y.Z` tag.
2. **dist / cargo-dist** (`.github/workflows/release.yml`, config `dist-workspace.toml`) fires on
   that tag: builds the three target tarballs plus the shell installer, uploads checksums and GitHub
   build-provenance attestations, creates the GitHub Release (body from the version's `CHANGELOG.md`
   section), and runs our custom jobs.

```
push to main ─→ release-plz-pr  (maintains rolling release PR)
merge release PR ─→ release-plz-release  (pushes tag vX.Y.Z)
tag vX.Y.Z ─→ release.yml (dist):
    plan ─→ build-local-artifacts (3 runners) ─→ build-global-artifacts
         ─→ custom-release-checks   (release-checks.yml — artifact gate)
         ─→ host                    (uploads artifacts, creates GitHub Release)
         ─→ custom-homebrew-tap-publish  (needs host + checks — pushes tap formula)
         ─→ announce ─→ custom-smoke-test (smoke-test.yml — post-announce, informational)
```

`release.yml` is **generated** by `dist generate` from `dist-workspace.toml` — never hand-edit it;
edit the config and regenerate (`dist generate --check` guards drift). The custom jobs live in
hand-maintained `workflow_call` workflows:

- `release-checks.yml` — dynamic-dependency allowlist (`ldd`/`otool -L`), a declared minimum of
  macOS 14.0 on the macOS binary, GLIBC ≤ 2.35 floor on the binary **and** the embedded ONNX Runtime
  (extracted at runtime by a real tiny index run), and a `--version` smoke. Gates the tap publish.
  (dist 0.32 offers no pre-`host` hook, so the GitHub Release itself is created regardless — a
  failed check means: fix, delete the release/tag, re-tag.)
- `homebrew-tap-publish.yml` — renders `homebrew/localdb.rb.erb` via `homebrew/render.rb` from
  dist's final `dist-manifest.json` (URLs/sha256s verbatim) and pushes `Formula/localdb.rb` to
  `dokterbob/homebrew-localdb`. Single writer of the tap. Needs the `HOMEBREW_TAP_TOKEN` secret
  (fine-grained PAT, `contents: write` on the tap).
- `smoke-test.yml` — `smoke_test.sh` (install → init → index → search) on ubuntu-22.04 (the
  glibc-2.35 floor, ≈ Mint 21.x), ubuntu-latest and macos-26. Post-announce, informational.

## Version and changelog policy

- `[workspace.package].version` is **release-plz-owned**. All 10 crates use
  `version.workspace = true`; internal path deps carry a `version = "X.Y.Z"` requirement
  (`cargo package` demands one), which release-plz keeps in sync on each bump.
- **Package names are namespaced** (`localdb-extract`, `localdb-embed`, …) while each crate's
  `[lib] name` stays short, so imports are unprefixed (`use extract::…`) but nothing in the
  workspace can ever be resolved against an unrelated crates.io package — the short names
  (`extract`, `fetch`, `embed`, …) are all taken by strangers there, and release-plz's `git_only`
  change detection runs `cargo package`, which resolves internal deps through an overlay registry
  that only shadows crates.io at the _same_ name and version. The `localdb-*` names are currently
  unclaimed on crates.io; the plan is to claim them once the project matures. Until then a squatter
  publishing a higher-versioned `localdb-*` crate could confuse that overlay resolution — if that
  ever becomes a live concern before the names are claimed, tightening the internal requirements to
  exact `=X.Y.Z` pins closes it.
- `release-plz.toml` uses the single-tag scheme: every package shares
  `git_tag_name = "v{% raw %}{{ version }}{% endraw %}"` (that template is how `git_only` mode finds
  each package's last released version), but only `localdb` creates the tag.
- `CHANGELOG.md` follows [Common Changelog](https://common-changelog.org), rendered by `cliff.toml`
  (shared by release-plz and the `git-cliff` CLI). Commits are grouped by first-word heuristics
  (Add/Fix/Remove/…); docs/chore/ci/test commits are skipped. The release PR is hand-editable —
  curate the generated section before merging.
- Version bumps are patch-level by default (the repo does not use conventional commits, so
  release-plz cannot infer minor/major). To cut a minor or major instead, push a commit to the
  release PR's branch that edits, in the same commit:
  1. `[workspace.package].version` in the root `Cargo.toml`.
  2. Every internal path-dependency `version = "X.Y.Z"` requirement — in the root `Cargo.toml`'s
     `[workspace.dependencies]` table and across the crate `Cargo.toml`s (`cargo package` demands
     these stay in sync; release-plz normally owns them).
  3. `Cargo.lock`, via `cargo update --workspace` (touches only workspace members, not third-party
     dependency versions).
  4. The new `CHANGELOG.md` section heading release-plz already generated (`## [X.Y.Z] - date`), to
     match the version chosen above.

  This must be the last step before merging: any other push to `main` in the meantime makes
  release-plz refresh (or, if the PR now carries foreign commits, close and recreate) the release
  PR, discarding the hand-edit — see the footgun below. Freeze merges to `main` between curating the
  release PR and merging it.

## Release targets

| Platform            | Target triple               | Runner             | Notes                               |
| ------------------- | --------------------------- | ------------------ | ----------------------------------- |
| macOS Apple Silicon | `aarch64-apple-darwin`      | `macos-26`         | CoreML built in, minimum macOS 14.0 |
| Linux x86_64        | `x86_64-unknown-linux-gnu`  | `ubuntu-22.04`     | glibc-2.35 floor                    |
| Linux arm64         | `aarch64-unknown-linux-gnu` | `ubuntu-22.04-arm` | native build, no cross              |

Runner pinning lives in `[dist.github-custom-runners]` in `dist-workspace.toml`. The ubuntu-22.04
pins are the glibc-floor mechanism (issue #133): our own Rust code inherits the build machine's
glibc floor. Pinning also keeps dist off its default zigbuild cross path for aarch64.

The macOS floor does **not** come from the runner. `.cargo/config.toml` sets
`MACOSX_DEPLOYMENT_TARGET = "14.0"` for every cargo build in the repo, and both rustc and the `cc`
crate read it. Without it, rustc targets 11.0 while `cc` compiles the C and C++ dependencies for
whatever SDK version the build machine has, so the binary's declared minimum would not cover the C
code inside it. 14.0 matches the minimum declared by the embedded ONNX Runtime library. An exported
`MACOSX_DEPLOYMENT_TARGET` takes precedence over the file. `cargo install --git` does not read a
repository's `.cargo/config.toml`, so such a build is only meant for the machine it was built on.

Not every dependency's build script reruns when the deployment target changes, so an existing
`target/` can keep C objects built for another version. Release builds start from an empty `target/`
and the CoreML CI job's cache key includes `.cargo/config.toml`; locally, `cargo clean -p <crate>`
rebuilds a stale one.

Artifacts are built with the `dist` cargo profile (`[profile.dist]`: release + `strip = true`).

## Embedding backends per artifact

| Artifact                    | Backend                                                                  |
| --------------------------- | ------------------------------------------------------------------------ |
| `aarch64-apple-darwin`      | CoreML (ANE/GPU) built in — auto-selected at runtime; falls back to ONNX |
| `x86_64-unknown-linux-gnu`  | ONNX CPU only                                                            |
| `aarch64-unknown-linux-gnu` | ONNX CPU only                                                            |

**How CoreML gets into the macOS binary** — `cli/Cargo.toml` declares a
`[target.'cfg(target_os = "macos")'.dependencies]` block that depends on `embed` with
`features = ["local-coreml"]`. A second target table enables `local-onnx` everywhere except
`x86_64-apple-darwin`. Cargo unions the two, so on Apple Silicon `embed` builds with both. No
`--features` flag is needed anywhere.

Intel Macs are not a release target. A source build there compiles CoreML only, because the pinned
ONNX Runtime package has no macOS x64 library.

Models are downloaded from HuggingFace at runtime on first use (~706 MB for the default model) and
cached under `paths.models`. Nothing is bundled in the binary.

## Native deps and static-linking guarantees

**ONNX Runtime is embedded, never system-provided**: `embed/build.rs` downloads and sha256-verifies
Microsoft's official NuGet package `Microsoft.ML.OnnxRuntime` at compile time, extracts the target
platform's shared library from it, and embeds that library; the binary extracts it to the user cache
dir on first use (`embed::ort_runtime`). The Homebrew formula deliberately has **no**
`depends_on "onnxruntime"` — brew's onnxruntime bumps every few weeks while `ort` v2 pins 1.24.x,
and Ubuntu 24.04 has no apt package, so a system-lib approach would fork the build per channel and
accept untested version skew. Embedded keeps one artifact and one tested combo everywhere.

`release-checks.yml` enforces the guarantees on the built tarballs:

- **Linux (both arches, natively)**: `ldd` allowlist (platform baseline only), `objdump -T` GLIBC ≤
  2.35 on the binary and the runtime-extracted `libonnxruntime`.
- **macOS**: `otool -L` allowlist — only `/usr/lib/`, `/System/Library/`, `@rpath`, `@loader_path`
  (CoreML/Foundation frameworks live under `/System/Library/` and pass) — and `vtool -show-build`
  must report `minos 14.0`. This checks the declared minimum; it does not run the binary on
  macOS 14.
- `--version` must report a commit SHA (vergen; `unknown` would mean a git-less pipeline build).

## Install channels

- **Homebrew tap**: `brew install dokterbob/localdb/localdb` — prebuilt-binary formula with shell
  completions (`generate_completions_from_executable`, backed by `localdb completions <shell>`) and
  an opt-in `brew services start localdb` daemon (`service do`). A from-source formula is off the
  table while `embed/build.rs` downloads ONNX Runtime at build time (Homebrew builds are
  network-free), and homebrew-core is out of reach at current notability.
- **Shell installer**: `curl ... | sh` one-liner generated by dist, linked from each GitHub Release.
- **Tarballs**: three per release, each containing `localdb`, `README.md`, `LICENSE`, plus
  `sha256.sum` checksums and GitHub build-provenance attestations
  (`gh attestation verify <file> --repo dokterbob/localdb`).

## MSRV

The workspace MSRV is **Rust 1.88** on every platform, declared as `rust-version` in the root
`Cargo.toml` (floor set by `image` 0.25 via the `pdf_oxide` PDF parser). CI and the release pipeline
use current stable.

## How to cut a release

1. Merge the rolling **release PR** that release-plz maintains (curate its changelog section and, if
   the default patch bump is wrong, edit the version in the PR first).
2. That's it. The merge triggers the tag push; the tag triggers dist. Monitor the `Release` run in
   the Actions tab: 3 tarballs + shell installer + checksums + attestations on the GitHub Release,
   tap formula updated, smoke test green.

**Do not** hand-bump the version or hand-push `vX.Y.Z` tags outside this flow (a hand-pushed tag
does work — dist only needs the tag — but the changelog and version pins won't have been updated).
The one exception is the final release after a release candidate, below.

### Cutting the final after an rc

Once an `X.Y.Z-rc.N` has shipped, **release-plz opens no further release PR on its own.** Its
`git_only` mode locates the last release through the `v{% raw %}{{ version }}{% endraw %}` tag
template, which it matches as a bare `vMAJOR.MINOR.PATCH` tag, so `vX.Y.Z-rc.N` is invisible to it
and it keeps reporting the previous stable tag as the latest release. Every run then logs, in this
order:

```
Latest release of package localdb: tag `vA.B.C`
local version (X.Y.Z-rc.N) > registry version (A.B.C). Only changelog will be updated
the repository is already up-to-date
```

followed by `{"prs":[]}`: the manifest already exceeds what it considers released, so it proposes no
bump, and `cliff.toml`'s `tag_pattern` excludes rc tags for the same reason — the changelog range it
would render is already covered by the `## [X.Y.Z-rc.N]` section the rc PR added, so the changelog
update is a no-op too. Post-rc merges to `main` accumulate silently until someone cuts the final by
hand. This is the one case where the version is hand-bumped:

1. Enumerate what landed since the rc: `git log vX.Y.Z-rc.N..main --no-merges`.
2. On a branch off `main`, set the version to `X.Y.Z` everywhere `cargo package` needs it:
   `[workspace.package].version` in the root `Cargo.toml`, the internal requirements in the root
   `[workspace.dependencies]` table, and every crate manifest's path-dependency requirements.
   `grep -rl 'version = "X.Y.Z-rc.N"' --include=Cargo.toml .` lists the files; the root manifest
   plus the nine crate manifests carry 36 occurrences between them. Then `cargo update --workspace`
   so `Cargo.lock` follows.
3. Fold the changelog: rename the `## [X.Y.Z-rc.N] - date` heading to `## [X.Y.Z] - date` (Common
   Changelog has one section per shipped version, and the final supersedes the rc), add entries for
   the post-rc changes from step 1, drop the "Release candidate:" sentence from the summary, and
   re-check anything the rc notes said about the current state of the install channels — the rc.1
   notes named the version the Homebrew tap was serving, and got it wrong.
4. Open the PR as `chore: release vX.Y.Z` and merge it. The push to `main` with an untagged manifest
   version makes release-plz tag `vX.Y.Z` (the first footgun below, working for you), and the tag
   fires dist. That is also why the changelog edit has to ride in the same PR: dist builds the
   release body from the `CHANGELOG.md` section for the tagged version at the moment of tagging.
   Afterwards the latest tag matches the manifest again and release-plz is back to normal.

A second candidate is the same procedure with `X.Y.Z-rc.2` as the version and a new
`## [X.Y.Z-rc.2]` section above the rc.1 one; the fold in step 3 then collapses every rc section
into the final.

## Operational notes

- release-plz's `git_only` change detection runs `cargo package --workspace` (with verification
  builds) in a temp worktree on every `release-plz` run — this is a full workspace build; the
  workflow warms it with `Swatinem/rust-cache` and a fixed `CARGO_TARGET_DIR`.
- `RELEASE_PLZ_TOKEN` must be a PAT: tags pushed with the default `GITHUB_TOKEN` do not trigger
  `release.yml`.
- Legacy `v0.1.0preN` tags predate this pipeline; both `cliff.toml`'s `tag_pattern` and
  release-plz's tag template ignore them.

## Footguns (each of these has bitten once — the behaviors are permanent)

- **release-plz tags any untagged manifest version on the next push to main.** That is the release
  mechanism itself (release-PR merge = new version on main = tag), but it has two sharp edges.
  First, adopting release-plz in a repo whose current version was never tagged releases that version
  immediately — this is exactly how v0.1.0 shipped. Second, **deleting a `vX.Y.Z` tag while
  `Cargo.toml` still says `X.Y.Z` re-tags and re-releases it on the next push**. To retire a botched
  release, land the version bump past it (merge the next release PR) _before_ deleting its tag.
- **Hand-edits to a release PR survive only until the next push to main.** release-plz
  force-push-refreshes its PR on every main push; a release PR containing commits from anyone else
  is **closed and recreated fresh** instead (the edits stay in the closed PR). Curate the changelog
  as the last step before merging, and merge promptly.
- **Release PRs track packaged files only.** Merges touching nothing inside a crate (docs, CI,
  workflows, qlty/cliff config, this file) neither open nor update a release PR — "release-plz ran
  but nothing happened" is the expected outcome for such pushes.
- **`CARGO_TARGET_DIR` in release-plz.yml must end in `/target`.** release-plz's `git_only` change
  detection lists extracted comparison packages straight from disk only when they sit under a
  literal `target/package/` path; any other basename makes it fall back to `cargo package --list`
  inside the extracted standalone package, where path deps are stripped and our unpublished crates
  fail to resolve against crates.io. Reported upstream:
  [release-plz/release-plz#2995](https://github.com/release-plz/release-plz/issues/2995).
- **Prereleases never touch the Homebrew tap** (`publish-prereleases = false` in
  `dist-workspace.toml`). To cut one: edit the release PR's version to `X.Y.Z-rc.N` (workspace
  version + the internal dep requirements, same mechanics as a minor/major bump above) — the
  resulting `vX.Y.Z-rc.N` tag makes dist mark the GitHub Release as a prerelease automatically, with
  the full set of build artifacts, but `custom-homebrew-tap-publish` skips itself for it. That keeps
  `brew install dokterbob/localdb/localdb` resolving to the latest stable release regardless of how
  many rc tags have shipped since. Once the rc is tagged, release-plz stops opening release PRs
  until the final is cut by hand — see "Cutting the final after an rc" above.

## Known gaps / future work

- **CUDA**: today the ONNX sessions register no execution providers (CPU-only). A `local-cuda`
  feature and CUDA release artifact are tracked separately.
- **launchd / systemd units outside brew**: `brew services` covers Homebrew installs; bare-tarball
  installs still have no unit files. See `specs/06-roadmap.md §5`.
- **Intel Mac** (`x86_64-apple-darwin`): source-build only, without the ONNX backend; no CI job or
  release artifact. CoreML is compiled in, but embedding with it on Intel hardware is unverified.
- **Windows**: no target yet.

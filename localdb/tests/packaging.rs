//! T12 — Packaging & release tests.
//!
//! These tests verify the acceptance criteria from the T12 ticket:
//!   - versioned `--version` output (semver format)
//!   - smoke workflow: install → init → index fixture → search returns citations
//!   - the release workflow YAML exists and targets the three required platforms
//!   - binary has no unexpected dynamic deps (checked by examining the binary type)
//!
//! Coverage gates: N/A for T12 (no product code); the smoke script is the test.

use assert_cmd::Command;
use predicates::prelude::*;
use std::path::Path;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helper: build a Command for the localdb binary.
// ---------------------------------------------------------------------------

fn cmd() -> Command {
    Command::cargo_bin("localdb").expect("localdb binary must exist")
}

fn cmd_with_dir(dir: &TempDir) -> Command {
    let mut c = cmd();
    c.env("LOCALDB_CONFIG", dir.path().join("config.yaml"));
    c
}

fn write_default_config(dir: &TempDir) {
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let config = format!(
        "version: 1\npaths:\n  data: {}\ndefaults:\n  indexing:\n    embedding:\n      provider: fake\n      model: bge-small-en-v1.5\n",
        data_dir.to_string_lossy()
    );
    std::fs::write(dir.path().join("config.yaml"), &config).unwrap();
}

// ---------------------------------------------------------------------------
// T12-AC1: versioned `--version`
// ---------------------------------------------------------------------------

/// `--version` must exit 0 and emit a semver-style version.
#[test]
fn version_flag_exits_zero_with_semver() {
    let out = cmd()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains("localdb"));

    // The version line must contain a semver version, optionally with a
    // prerelease suffix: dot-separated numbers, then `-` and anything.
    let stdout = String::from_utf8_lossy(&out.get_output().stdout);
    let has_semver = stdout.split_whitespace().any(|tok| {
        let core = tok.split_once('-').map_or(tok, |(core, _)| core);
        let parts: Vec<&str> = core.split('.').collect();
        parts.len() >= 2
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
    });
    assert!(
        has_semver,
        "--version output must contain a semver version, optionally with a prerelease suffix \
         (e.g. 0.3.0-rc.1); got: {stdout}",
    );
}

/// The version reported by `--version` matches the workspace Cargo.toml version.
#[test]
fn version_matches_cargo_toml() {
    // workspace version is baked in at build time via clap's `version`.
    let cargo_version = env!("CARGO_PKG_VERSION");

    cmd()
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::contains(cargo_version));
}

/// `--version` (long form) must identify the exact build: either a git SHA
/// (7+ hex chars, from vergen) or the literal `unknown` when built outside a
/// git checkout (e.g. from a source tarball).
#[test]
fn long_version_contains_commit_sha_or_unknown() {
    let out = cmd().arg("--version").assert().success();
    let stdout = String::from_utf8_lossy(&out.get_output().stdout).to_lowercase();

    let has_sha = stdout
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok.len() >= 7 && tok.chars().all(|c| c.is_ascii_hexdigit()));
    assert!(
        has_sha || stdout.contains("unknown"),
        "--version must contain a commit SHA (or 'unknown' for git-less builds); got: {stdout}",
    );
}

/// The workspace license must match what LICENSE/README/docs declare.
#[test]
fn workspace_license_is_agpl() {
    assert_eq!(
        env!("CARGO_PKG_LICENSE"),
        "AGPL-3.0-or-later",
        "workspace [workspace.package].license must match the LICENSE file (AGPL-3.0-or-later)",
    );
}

// ---------------------------------------------------------------------------
// T12-AC2: release pipeline shape — dist config + custom workflows
// ---------------------------------------------------------------------------

/// The runner image every macOS job names.
const MACOS_RUNNER: &str = "macos-26";

/// The oldest macOS the release binary declares support for.
const MACOS_MIN_OS: &str = "14.0";

/// The dist-generated release workflow must exist at
/// `.github/workflows/release.yml`.
#[test]
fn release_workflow_file_exists() {
    // Walk up from the test binary location to find the workspace root.
    // The worktree/project root is the parent of .github/.
    let workflow_path = workspace_root().join(".github/workflows/release.yml");
    assert!(
        workflow_path.exists(),
        "release workflow not found at: {}",
        workflow_path.display(),
    );
}

/// release.yml is generated from dist-workspace.toml; the three required
/// platform targets are declared there.
#[test]
fn dist_config_has_required_targets() {
    let config_path = workspace_root().join("dist-workspace.toml");
    let content = std::fs::read_to_string(&config_path)
        .unwrap_or_else(|_| panic!("cannot read {}", config_path.display()));

    for required_target in &[
        "aarch64-apple-darwin",
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
    ] {
        assert!(
            content.contains(required_target),
            "dist-workspace.toml missing target '{required_target}'",
        );
    }
}

/// dist config must keep the Homebrew channel: both installers plus our tap.
#[test]
fn dist_config_has_homebrew_installer_and_tap() {
    let content = std::fs::read_to_string(workspace_root().join("dist-workspace.toml"))
        .expect("dist-workspace.toml must exist");
    assert!(
        content.contains("\"homebrew\"") && content.contains("\"shell\""),
        "dist-workspace.toml must keep the homebrew + shell installers",
    );
    assert!(
        content.contains("dokterbob/homebrew-localdb"),
        "dist-workspace.toml must name the tap",
    );
}

/// The release workflow must be triggered on tag pushes (dist's version-tag
/// pattern, which matches release-plz's bare vX.Y.Z tags).
#[test]
fn release_workflow_triggers_on_tags() {
    let workflow_path = workspace_root().join(".github/workflows/release.yml");
    let content = std::fs::read_to_string(&workflow_path)
        .unwrap_or_else(|_| panic!("cannot read {}", workflow_path.display()));

    assert!(
        content.contains("tags:"),
        "release workflow must trigger on tag pushes",
    );
    assert!(
        content.contains("[0-9]+.[0-9]+.[0-9]+"),
        "release workflow tag pattern must match vX.Y.Z",
    );
}

/// The release workflow must upload artifacts (tarballs).
#[test]
fn release_workflow_uploads_artifacts() {
    let workflow_path = workspace_root().join(".github/workflows/release.yml");
    let content = std::fs::read_to_string(&workflow_path)
        .unwrap_or_else(|_| panic!("cannot read {}", workflow_path.display()));

    // Either upload-artifact or gh release upload step must be present.
    let has_upload = content.contains("upload-artifact")
        || content.contains("softprops/action-gh-release")
        || content.contains("gh release upload")
        || content.contains("release_assets");
    assert!(has_upload, "release workflow must upload release artifacts",);
}

/// Every custom job the dist config references must exist as a reusable
/// (`workflow_call`) workflow, and release.yml must actually call it —
/// otherwise `dist generate` was run without the companion files.
#[test]
fn custom_workflows_exist_and_are_wired() {
    let root = workspace_root();
    let release = std::fs::read_to_string(root.join(".github/workflows/release.yml"))
        .expect("release.yml must exist");

    for (file, job) in &[
        ("release-checks.yml", "custom-release-checks"),
        ("homebrew-tap-publish.yml", "custom-homebrew-tap-publish"),
        ("smoke-test.yml", "custom-smoke-test"),
    ] {
        let path = root.join(".github/workflows").join(file);
        let content = std::fs::read_to_string(&path)
            .unwrap_or_else(|_| panic!("cannot read {}", path.display()));
        assert!(
            content.contains("workflow_call"),
            "{file} must be a reusable workflow (workflow_call)",
        );
        assert!(
            release.contains(job),
            "release.yml must wire the {job} job (regenerate with `dist generate`)",
        );
    }
}

/// The tap-publish job must run for prereleases rather than be skipped by
/// dist's `if:` guard: a skipped job makes GitHub skip every downstream job
/// in its `needs` chain, announce and the post-announce smoke test included.
/// The job runs for every release and decides inside what a prerelease gets.
#[test]
fn dist_config_runs_the_publish_job_for_prereleases() {
    let content = std::fs::read_to_string(workspace_root().join("dist-workspace.toml"))
        .expect("dist-workspace.toml must exist");
    assert!(
        content.contains("publish-prereleases = true"),
        "dist-workspace.toml must set `publish-prereleases = true` so the tap-publish job \
         runs (and the jobs after it are not skipped) on a prerelease tag",
    );
}

/// On a prerelease the tap-publish workflow must take the other branch: no
/// formula push, but the stray `localdb.rb` asset is removed and the release
/// body's Homebrew section is replaced with a note. The stable branch keeps
/// rendering the formula.
#[test]
fn tap_publish_workflow_branches_on_prerelease() {
    let content = std::fs::read_to_string(
        workspace_root().join(".github/workflows/homebrew-tap-publish.yml"),
    )
    .expect("homebrew-tap-publish.yml must exist");

    for (needle, why) in &[
        (
            "announcement_is_prerelease",
            "read the prerelease flag from the dist plan",
        ),
        (
            "gh release delete-asset",
            "remove the formula asset dist uploaded to the prerelease",
        ),
        ("gh release edit", "rewrite the prerelease body"),
        (
            "homebrew/prerelease_notes.rb",
            "run the prerelease body rewrite script",
        ),
        (
            "homebrew/render.rb",
            "still render the formula for stable releases",
        ),
    ] {
        assert!(
            content.contains(needle),
            "homebrew-tap-publish.yml must {why} (expected to find `{needle}`)",
        );
    }
}

/// The prerelease branch deletes a release asset and edits the release body
/// with `GITHUB_TOKEN`, which needs `contents: write`. A called workflow
/// cannot exceed its caller's grant, so the grant must be on the job in
/// release.yml — and that file is generated, so the grant has to come from
/// `dist-workspace.toml` via `dist generate`.
#[test]
fn release_workflow_grants_tap_publish_contents_write() {
    let release = std::fs::read_to_string(workspace_root().join(".github/workflows/release.yml"))
        .expect("release.yml must exist");

    let start = release.find("custom-homebrew-tap-publish:").expect(
        "release.yml must define the custom-homebrew-tap-publish job \
         (regenerate with `dist generate`)",
    );
    let job = &release[start..];
    let end = job.find("\n  announce:").expect(
        "release.yml must define the announce job after custom-homebrew-tap-publish \
         (regenerate with `dist generate`)",
    );
    let job = &job[..end];

    assert!(
        job.contains("\"contents\": \"write\""),
        "the custom-homebrew-tap-publish job in release.yml must have `contents: write` \
         permissions; set [dist.github-custom-job-permissions.homebrew-tap-publish] in \
         dist-workspace.toml and rerun `dist generate`. Job block:\n{job}",
    );
}

/// Every macOS job runs on one explicitly named image, so the build machine
/// only changes when this repo changes it. Covers runner labels wherever they
/// appear (`runs-on`, matrix entries, cache keys, comments).
#[test]
fn macos_jobs_all_use_the_pinned_runner_image() {
    let root = workspace_root();
    let mut files: Vec<_> = std::fs::read_dir(root.join(".github/workflows"))
        .expect("workflow directory must exist")
        .map(|entry| entry.expect("workflow entry must be readable").path())
        .collect();
    files.push(root.join("dist-workspace.toml"));

    for path in files {
        let content = std::fs::read_to_string(&path)
            .unwrap_or_else(|_| panic!("cannot read {}", path.display()));
        for (start, _) in content.match_indices("macos-") {
            let label: String = content[start..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
                .collect();
            assert_eq!(
                label.trim_end_matches(['-', '.']),
                MACOS_RUNNER,
                "{} names a macOS runner other than {MACOS_RUNNER}",
                path.display(),
            );
        }
    }

    let dist = std::fs::read_to_string(root.join("dist-workspace.toml"))
        .expect("dist-workspace.toml must exist");
    assert!(
        dist.contains(&format!("aarch64-apple-darwin = \"{MACOS_RUNNER}\"")),
        "dist-workspace.toml must build the macOS target on {MACOS_RUNNER}",
    );
}

/// The macOS deployment target is pinned for every cargo build, and the
/// release gate checks the built binary against the same version.
#[test]
fn macos_deployment_target_is_pinned_and_checked() {
    let root = workspace_root();
    let cargo_config = std::fs::read_to_string(root.join(".cargo/config.toml"))
        .expect(".cargo/config.toml must exist");
    assert!(
        cargo_config
            .lines()
            .any(|line| line == format!("MACOSX_DEPLOYMENT_TARGET = \"{MACOS_MIN_OS}\"")),
        ".cargo/config.toml must pin MACOSX_DEPLOYMENT_TARGET to {MACOS_MIN_OS}",
    );

    let checks = std::fs::read_to_string(root.join(".github/workflows/release-checks.yml"))
        .expect("release-checks.yml must exist");
    assert!(
        checks.contains("vtool -show-build \"$BINARY\""),
        "release-checks.yml must read the macOS binary's declared minimum OS",
    );
    assert!(
        checks.contains(&format!("EXPECTED_MINOS: \"{MACOS_MIN_OS}\"")),
        "release-checks.yml must expect a minimum OS of {MACOS_MIN_OS}",
    );
}

/// The release-plz workflow (rolling bump+changelog PR; tag on merge) must
/// exist — it is what feeds tags to the dist pipeline.
#[test]
fn release_plz_workflow_exists() {
    let content =
        std::fs::read_to_string(workspace_root().join(".github/workflows/release-plz.yml"))
            .expect("release-plz.yml must exist");
    assert!(
        content.contains("release-pr"),
        "release-plz workflow must maintain the release PR",
    );
    assert!(
        content.contains("command: release"),
        "release-plz workflow must tag on merge",
    );
}

/// The tap formula template must keep the brew-services and completions
/// integrations that justify hand-maintaining it over dist's generated one.
#[test]
fn homebrew_template_has_service_and_completions() {
    let root = workspace_root();
    let template = std::fs::read_to_string(root.join("homebrew/localdb.rb.erb"))
        .expect("homebrew/localdb.rb.erb must exist");
    assert!(
        template.contains("service do"),
        "formula template must declare a brew-services `service do` block",
    );
    assert!(
        template.contains("generate_completions_from_executable"),
        "formula template must install shell completions",
    );
    assert!(
        template.contains("AGPL-3.0-or-later"),
        "formula template must carry the license",
    );
    assert!(
        root.join("homebrew/render.rb").exists(),
        "formula render script must exist",
    );
}

/// Joins `lines` with the CRLF terminators GitHub stores release bodies with.
fn crlf(lines: &[&str]) -> String {
    lines.iter().map(|line| format!("{line}\r\n")).collect()
}

/// The shell-installer section dist writes into every release body; the
/// prerelease rewrite must leave it untouched.
const SHELL_INSTALL_SECTION: &[&str] = &[
    "### Install prebuilt binaries via shell script",
    "",
    "```sh",
    "curl --proto '=https' --tlsv1.2 -LsSf https://github.com/dokterbob/localdb/releases/download/v0.3.0-rc.1/localdb-installer.sh | sh",
    "```",
];

/// The download table dist writes after the install sections; the prerelease
/// rewrite must leave it untouched too.
const DOWNLOAD_SECTION: &[&str] = &[
    "## Download localdb 0.3.0-rc.1",
    "",
    "|  File  | Platform | Checksum |",
    "|--------|----------|----------|",
    "| [localdb-aarch64-apple-darwin.tar.xz](https://example.invalid/a) | Apple Silicon macOS | [checksum](https://example.invalid/a.sha256) |",
];

/// Pipes `body` through `homebrew/prerelease_notes.rb` and returns its stdout,
/// panicking with the script's stderr when it exits non-zero.
fn run_prerelease_notes(body: &str) -> String {
    use std::io::Write as _;
    use std::process::Stdio;

    let mut child = std::process::Command::new("ruby")
        .arg("homebrew/prerelease_notes.rb")
        .current_dir(workspace_root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("ruby must be installed to run homebrew/prerelease_notes.rb");
    child
        .stdin
        .take()
        .expect("stdin is piped")
        .write_all(body.as_bytes())
        .expect("release body must reach the script's stdin");
    let output = child
        .wait_with_output()
        .expect("prerelease_notes.rb must run to completion");
    assert!(
        output.status.success(),
        "prerelease_notes.rb failed ({}):\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8(output.stdout).expect("prerelease_notes.rb prints UTF-8")
}

/// The prerelease body rewrite must swap only the Homebrew install section
/// for the note: the shell installer above it and the download table below it
/// come through verbatim, and the body keeps GitHub's CRLF line endings so
/// `gh release edit` does not re-upload a body that differs on every line.
#[test]
fn prerelease_notes_script_replaces_only_the_homebrew_section() {
    let shell_section = crlf(SHELL_INSTALL_SECTION);
    let download_section = crlf(DOWNLOAD_SECTION);
    let body = [
        crlf(&["## Install localdb 0.3.0-rc.1", ""]),
        shell_section.clone(),
        crlf(&[
            "",
            "### Install prebuilt binaries via Homebrew",
            "",
            "```sh",
            "brew install dokterbob/localdb/localdb",
            "```",
            "",
        ]),
        download_section.clone(),
    ]
    .concat();

    let output = run_prerelease_notes(&body);

    assert!(
        !output.contains("Install prebuilt binaries via Homebrew"),
        "the Homebrew heading must be gone; got:\n{output}",
    );
    assert!(
        !output.contains("```sh\r\nbrew install"),
        "the fenced `brew install` must be gone; got:\n{output}",
    );
    assert!(
        output.contains("### Homebrew\r\n"),
        "the note heading must be present with a CRLF terminator; got:\n{output}",
    );
    assert!(
        output.contains("Prereleases are not published to the Homebrew tap"),
        "the note body must be present; got:\n{output}",
    );
    assert!(
        output.contains(&shell_section),
        "the shell-installer section must come through verbatim; got:\n{output}",
    );
    assert!(
        output.ends_with(&download_section),
        "everything from the Download heading to the end must come through verbatim; \
         got:\n{output}",
    );
    assert!(
        !output.replace("\r\n", "").contains('\n'),
        "every line must still end in CRLF; got:\n{output:?}",
    );
}

/// A body without a Homebrew section (one the rewrite already ran on, or a
/// release dist built without the Homebrew installer) must pass through byte
/// for byte, so re-running the tap-publish job on a prerelease is a no-op.
#[test]
fn prerelease_notes_script_passes_through_a_body_without_the_section() {
    let body = [
        crlf(&["## Install localdb 0.3.0-rc.1", ""]),
        crlf(SHELL_INSTALL_SECTION),
        crlf(&[""]),
        crlf(DOWNLOAD_SECTION),
    ]
    .concat();

    let output = run_prerelease_notes(&body);

    assert_eq!(
        output, body,
        "a body without a Homebrew section must pass through unchanged",
    );
}

// ---------------------------------------------------------------------------
// Shell completions: `localdb completions <shell>` (specs/05-surfaces.md §2)
// ---------------------------------------------------------------------------

/// Every supported shell generates a non-empty completion script mentioning
/// the binary name, exit 0. Pure codegen: must work without config or store.
#[test]
fn completions_generate_for_all_shells() {
    for shell in &["bash", "zsh", "fish", "elvish", "powershell"] {
        let out = cmd()
            .args(["completions", shell])
            .output()
            .expect("completions must run");
        assert!(
            out.status.success(),
            "completions {shell} must exit 0; stderr: {}",
            String::from_utf8_lossy(&out.stderr),
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("localdb"),
            "completions {shell} output must mention 'localdb'; got {} bytes",
            stdout.len(),
        );
    }
}

/// An unknown shell is a usage error (clap rejects it, exit 2).
#[test]
fn completions_unknown_shell_is_usage_error() {
    cmd().args(["completions", "tcsh"]).assert().code(2);
}

// ---------------------------------------------------------------------------
// T12-AC3: smoke workflow — init → index fixture → search returns citations
// ---------------------------------------------------------------------------

/// Smoke test: init a fresh config, index a markdown fixture, search and
/// get back at least one citation.  This is the same logical flow the
/// smoke_test.sh script performs, but driven from Rust for CI reliability.
#[test]
fn smoke_init_index_search() {
    let dir = TempDir::new().unwrap();
    write_default_config(&dir);

    // 1. init
    cmd_with_dir(&dir).arg("init").assert().success();

    // 2. store add
    cmd_with_dir(&dir)
        .args(["store", "add", "smoke"])
        .assert()
        .success();

    // 3. write fixture document
    let docs = dir.path().join("smoke_docs");
    std::fs::create_dir_all(&docs).unwrap();
    std::fs::write(
        docs.join("localdb_intro.md"),
        "# localdb\n\nlocaldb is a local-first knowledge server with hybrid search.\n\
         It indexes files and URLs into a local store and provides natural-language search.\n",
    )
    .unwrap();

    // 4. source add
    cmd_with_dir(&dir)
        .args(["--store", "smoke", "source", "add"])
        .arg(docs.to_str().unwrap())
        .assert()
        .success();

    // 5. index
    cmd_with_dir(&dir)
        .args(["--store", "smoke", "index"])
        .assert()
        .success();

    // 6. search
    let out = cmd_with_dir(&dir)
        .args([
            "--json",
            "--store",
            "smoke",
            "search",
            "knowledge server search",
        ])
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "smoke search must exit 0; stderr: {}",
        String::from_utf8_lossy(&out.stderr),
    );

    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|_| panic!("smoke search must emit valid JSON; got: {stdout}"));

    let citations = v["citations"]
        .as_array()
        .expect("search output must have citations array");

    assert!(
        !citations.is_empty(),
        "smoke search must return at least one citation after indexing fixture doc",
    );

    // Citation must reference our fixture file.
    let uri = citations[0]["uri"].as_str().unwrap_or("");
    assert!(
        uri.contains("localdb_intro.md"),
        "top citation should reference the indexed fixture; uri={uri}",
    );
}

// ---------------------------------------------------------------------------
// T12-AC4: smoke script exists and is executable
// ---------------------------------------------------------------------------

/// The smoke_test.sh script must exist at the workspace root.
#[test]
fn smoke_script_exists() {
    let script = workspace_root().join("smoke_test.sh");
    assert!(
        script.exists(),
        "smoke_test.sh not found at workspace root: {}",
        script.display(),
    );
}

/// The smoke_test.sh script must be executable (on Unix).
#[cfg(unix)]
#[test]
fn smoke_script_is_executable() {
    use std::os::unix::fs::PermissionsExt;

    let script = workspace_root().join("smoke_test.sh");
    let meta =
        std::fs::metadata(&script).unwrap_or_else(|_| panic!("cannot stat {}", script.display()));
    let mode = meta.permissions().mode();
    assert!(
        mode & 0o111 != 0,
        "smoke_test.sh must be executable (chmod +x); current mode: {mode:o}",
    );
}

// ---------------------------------------------------------------------------
// serde_json number parsing in the built binary
// ---------------------------------------------------------------------------

/// `serde_json` features that change how numbers are parsed.
const NUMBER_PARSING_FEATURES: [&str; 2] = ["float_roundtrip", "arbitrary_precision"];

/// The blocks of an inverted `cargo tree -e features -i serde_json` listing
/// that show a number-parsing feature enabled: each feature line followed by
/// the more deeply indented lines naming what enables it.
fn number_parsing_blocks(tree: &str) -> Vec<String> {
    // Each level of the tree is drawn by widening the prefix before the name.
    let depth = |line: &str| line.chars().take_while(|c| !c.is_alphanumeric()).count();
    let mut lines = tree.lines().peekable();
    let mut blocks = Vec::new();
    while let Some(line) = lines.next() {
        let enables = NUMBER_PARSING_FEATURES
            .iter()
            .any(|f| line.contains(&format!("serde_json feature \"{f}\"")));
        if !enables {
            continue;
        }
        let mut block = vec![line];
        while let Some(dependent) = lines.next_if(|next| depth(next) > depth(line)) {
            block.push(dependent);
        }
        blocks.push(block.join("\n"));
    }
    blocks
}

/// Cargo unifies a dependency's features across everything linked into the
/// binary, so one crate, ours or third-party, enabling either feature changes
/// how every crate parses floats: identical provider responses would yield
/// different embedding vectors than those already indexed, and relayed scores
/// would print different digits.
///
/// The test asks cargo because its resolved feature set is the only complete
/// answer: features arrive through third-party manifests, inherited and renamed
/// entries and members that are never listed. Only normal and build edges are
/// followed, as dev-dependencies are not linked into the binary.
///
/// Dependency tables for targets other than the host are not covered:
/// `--target all` needs every platform's crates downloaded, which a checkout
/// that has only built for its host cannot satisfy offline.
#[test]
fn the_binary_resolves_serde_json_without_number_parsing_features() {
    let output = std::process::Command::new(env!("CARGO"))
        .args(["tree", "--package", "localdb"])
        .args(["--edges", "normal,build,features", "--invert", "serde_json"])
        .args(["--locked", "--offline", "--color", "never"])
        .current_dir(workspace_root())
        .output()
        .expect("cargo must run");
    assert!(
        output.status.success(),
        "cargo tree failed ({}):\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
    let tree = String::from_utf8(output.stdout).expect("cargo tree prints UTF-8");
    // Guards against passing on a listing that shows no features at all.
    assert!(tree.contains("serde_json feature \"std\""), "{tree}");

    let blocks = number_parsing_blocks(&tree);
    assert!(
        blocks.is_empty(),
        "the localdb binary enables a serde_json feature that changes how every \
         crate in it parses numbers, altering embedding vectors and scores. \
         Enabled through:\n{}",
        blocks.join("\n"),
    );
}

#[test]
fn number_parsing_features_are_read_from_cargo_tree_output() {
    // Excerpt of the listing the test above inspects.
    let clean = r#"
├── serde_json feature "indexmap"
│   └── serde_json feature "preserve_order" (*)
├── serde_json feature "preserve_order" (*)
├── serde_json feature "raw_value"
│   └── axum v0.8.9 (*)
└── serde_json feature "std"
"#;
    assert_eq!(number_parsing_blocks(clean), Vec::<String>::new());

    // Excerpt from `cargo tree --workspace -e features -i serde_json`, which
    // follows dev edges too and so reaches `jsonschema`.
    let with_dev_edges = r#"
│   └── safetensors feature "std" (*)
├── serde_json feature "float_roundtrip"
│   ├── jsonschema v0.49.9 (*)
│   └── jsonschema-value v0.49.9 (*)
├── serde_json feature "indexmap"
"#;
    let block = r#"├── serde_json feature "float_roundtrip"
│   ├── jsonschema v0.49.9 (*)
│   └── jsonschema-value v0.49.9 (*)"#;
    assert_eq!(number_parsing_blocks(with_dev_edges), [block]);
    assert_eq!(
        number_parsing_blocks(&with_dev_edges.replace("float_roundtrip", "arbitrary_precision")),
        [block.replace("float_roundtrip", "arbitrary_precision")]
    );
}

// ---------------------------------------------------------------------------
// Utility: locate workspace root relative to manifest directory
// ---------------------------------------------------------------------------

fn workspace_root() -> std::path::PathBuf {
    // CARGO_MANIFEST_DIR for the `localdb` crate is <workspace>/localdb.
    // The workspace root is one level up.
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    Path::new(manifest_dir)
        .parent()
        .expect("manifest dir has a parent (workspace root)")
        .to_path_buf()
}

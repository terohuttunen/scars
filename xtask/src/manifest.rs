use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Board {
    pub name: String,
    pub target: String,
    pub package: String,
    /// Features always forwarded — to the kernel crate (`check`,
    /// `test`, `bench`) and to example crates (`run`, `flash`).
    /// Shared examples must declare these in their own `[features]`
    /// table; cargo errors loudly on mismatch.
    pub features: Vec<String>,
    /// Features added only when targeting the kernel crate. Used for
    /// kernel-internal flags (e.g. `bench-large`, which gates
    /// memory-heavy `[[bench]]` entries via `required-features`)
    /// that have no meaning for example crates.
    #[serde(default)]
    pub kernel_features: Vec<String>,
    /// When false, cargo is invoked with `--no-default-features`; the
    /// board must then re-list any scars default it still wants in
    /// `features`/`kernel_features`. RAM-constrained boards use this to
    /// drop opt-out features like `raii-locks`, `priority-inheritance`,
    /// and `multi-core`.
    #[serde(default = "default_true", rename = "default-features")]
    pub default_features: bool,
    /// When true, `xtask test` runs only the crate's lib unit tests
    /// (`cargo test --lib`), skipping the integration `[[test]]` targets.
    /// The synchronous test-harness board sets this: its backend records
    /// rather than executes context switches, so it cannot run the
    /// thread-driven integration tests.
    #[serde(default)]
    pub lib_only: bool,
    /// When false, `xtask test` builds and runs the integration test
    /// targets the board's features enable, each named by `--test`,
    /// without the crate's lib unit tests. A board whose flash does not
    /// hold the unit tests' image sets this; the `test` board runs them.
    #[serde(default = "default_true")]
    pub lib_tests: bool,
    /// Seconds `xtask test` lets one test binary run: the binary, or the
    /// board's runner with it, runs under `xtask timeout`, which fails a
    /// binary that outlives this.
    #[serde(default = "default_test_timeout")]
    pub test_timeout: u64,
    /// When true, `xtask test` builds each test with the khal's layout of
    /// an image a debugger loads into RAM (`SCARS_MEMORY=ram`) and runs it
    /// from RAM, without flashing; a test whose image does not fit in RAM
    /// runs from flash. The board's khal provides the layout.
    #[serde(default)]
    pub ram: bool,
    pub test_runner: TestRunner,
    pub examples_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub linker: Option<Linker>,
    #[serde(default)]
    pub runner: Option<Runner>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

fn default_true() -> bool {
    true
}

fn default_test_timeout() -> u64 {
    120
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum TestRunner {
    Native,
    Qemu,
    #[serde(rename = "probe-rs")]
    ProbeRs,
    /// No channel carries test output off the board (no debug probe,
    /// no simulator); `test` and `bench` skip the board.
    None,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Linker {
    /// The linker script's name on the link search path, where the
    /// khal's build script installs it: `scars-khal.x`.
    #[serde(default)]
    pub script: Option<String>,
    #[serde(default)]
    pub rustflags: Vec<String>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Runner {
    pub program: String,
    #[serde(default)]
    pub args: Vec<String>,
}

pub fn load_board(workspace_root: &Path, name: &str) -> Result<Board> {
    let path = workspace_root.join("boards").join(format!("{name}.toml"));
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let board: Board =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    if board.name != name {
        return Err(anyhow!(
            "board file {} declares name = {:?}, expected {:?}",
            path.display(),
            board.name,
            name
        ));
    }
    Ok(board)
}

/// One `[[bench]]` stanza from a package's Cargo.toml. Used by
/// `cmd_bench` to drive per-bench `cargo test --bench NAME` invocations.
#[derive(Debug, Deserialize)]
pub struct BenchEntry {
    pub name: String,
    #[serde(default, rename = "required-features")]
    pub required_features: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct PackageManifest {
    #[serde(default)]
    bench: Vec<BenchEntry>,
}

/// Read the `[[bench]]` stanzas from the given workspace package's
/// `Cargo.toml`. Returns an empty vec if there are no benches declared.
pub fn load_bench_entries(workspace_root: &Path, package: &str) -> Result<Vec<BenchEntry>> {
    let path = workspace_root.join(package).join("Cargo.toml");
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let manifest: PackageManifest =
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(manifest.bench)
}

pub fn load_all(workspace_root: &Path) -> Result<Vec<Board>> {
    let dir = workspace_root.join("boards");
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("toml") {
                p.file_stem().and_then(|s| s.to_str()).map(String::from)
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names
        .iter()
        .map(|n| load_board(workspace_root, n))
        .collect()
}

mod cargo;
mod manifest;
mod publish;
mod upload;

use anyhow::{Context, Result, anyhow, bail};
use cargo::CargoTarget;
use clap::{Parser, Subcommand};
use manifest::{Board, Runner, TestRunner, load_all, load_bench_entries, load_board};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use xshell::Shell;

#[derive(Parser)]
#[command(about = "SCARS build orchestration")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List configured boards.
    Boards,
    /// `cargo check` for one or all boards.
    Check {
        #[arg(long)]
        board: BoardSel,
        /// Skip boards whose target is not installed in the active
        /// toolchain's sysroot.
        #[arg(long)]
        skip_missing_targets: bool,
        /// Turn off these features of the board's package (comma-separated
        /// or repeated), with every feature that enables one of them.
        #[arg(long, value_delimiter = ',')]
        disable: Vec<String>,
        /// Turn on these features of the board's package (comma-separated
        /// or repeated), on the paths that target the package.
        #[arg(long, value_delimiter = ',')]
        enable: Vec<String>,
    },
    /// `cargo build` for one or all boards.
    ///
    /// With `--example NAME`, builds a specific example crate against
    /// the board (does not run it). Useful for producing an ELF you
    /// hand to external tools like `picotool`. `--example` requires
    /// a specific `--board` (not `all`) and is mutually exclusive
    /// with `--package`.
    Build {
        #[arg(long)]
        board: BoardSel,
        #[arg(long, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true", default_value_t = true)]
        release: bool,
        /// Override the package built (default: the board's `package`).
        #[arg(long, conflicts_with = "example")]
        package: Option<String>,
        /// Build a specific example for this board. Produces the
        /// example's ELF without invoking the board's runner.
        #[arg(long)]
        example: Option<String>,
        /// Turn off these features of the board's package (comma-separated
        /// or repeated), with every feature that enables one of them.
        #[arg(long, value_delimiter = ',', conflicts_with = "example")]
        disable: Vec<String>,
        /// Turn on these features of the board's package (comma-separated
        /// or repeated), on the paths that target the package.
        #[arg(long, value_delimiter = ',', conflicts_with = "example")]
        enable: Vec<String>,
    },
    /// `cargo test` for one or all boards. probe-rs boards skipped unless --include-hw.
    Test {
        #[arg(long)]
        board: BoardSel,
        /// Optional test name filter passed through to cargo test.
        filter: Option<String>,
        /// Include hardware (probe-rs) boards in `--board all`.
        #[arg(long)]
        include_hw: bool,
        /// Run every test of a `ram` board from flash.
        #[arg(long)]
        flash: bool,
        /// Turn off these features of the board's package (comma-separated
        /// or repeated), with every feature that enables one of them.
        #[arg(long, value_delimiter = ',')]
        disable: Vec<String>,
        /// Turn on these features of the board's package (comma-separated
        /// or repeated), on the paths that target the package.
        #[arg(long, value_delimiter = ',')]
        enable: Vec<String>,
    },
    /// `cargo bench` for one or all boards. probe-rs boards skipped unless --include-hw.
    Bench {
        #[arg(long)]
        board: BoardSel,
        /// Optional bench name (e.g. "sched") — selects a single `[[bench]]` target.
        filter: Option<String>,
        /// Include hardware (probe-rs) boards in `--board all`.
        #[arg(long)]
        include_hw: bool,
        /// Turn off these features of the board's package (comma-separated
        /// or repeated), with every feature that enables one of them.
        #[arg(long, value_delimiter = ',')]
        disable: Vec<String>,
        /// Turn on these features of the board's package (comma-separated
        /// or repeated), on the paths that target the package.
        #[arg(long, value_delimiter = ',')]
        enable: Vec<String>,
    },
    /// `cargo run` for a single board+example.
    Run {
        #[arg(long)]
        board: String,
        #[arg(long)]
        example: String,
        #[arg(long, action = clap::ArgAction::Set, num_args = 0..=1, default_missing_value = "true", default_value_t = true)]
        release: bool,
    },
    /// Build and flash a single board+example. Currently same as `run --release`.
    Flash {
        #[arg(long)]
        board: String,
        #[arg(long)]
        example: String,
    },
    /// Upload an ELF through a PX4/ArduPilot serial bootloader.
    ///
    /// Board manifests without a debug probe name this as their
    /// `[runner]` (`program = "cargo"`, `args = ["xtask", "upload", ...]`);
    /// cargo appends the ELF path.
    Upload(upload::Args),
    /// Publish the workspace's crates to crates.io in dependency order.
    ///
    /// `--dry-run` packages every crate and builds each package,
    /// uploading nothing.
    Publish(publish::Args),
    /// Run `command`, and once it outlives `secs` seconds, kill it and
    /// exit with status 124. Otherwise exit with the command's status, or
    /// 1 when a signal ended it. `test` runs each test binary under it.
    #[command(hide = true)]
    Timeout {
        secs: u64,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
}

#[derive(Clone, Debug)]
enum BoardSel {
    One(String),
    All,
}

impl std::str::FromStr for BoardSel {
    type Err = std::convert::Infallible;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(if s == "all" {
            BoardSel::All
        } else {
            BoardSel::One(s.to_string())
        })
    }
}

fn workspace_root() -> Result<PathBuf> {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    Path::new(manifest_dir)
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| anyhow!("xtask must live one directory below the workspace root"))
}

/// The boards `sel` names, each with the features `disable` names turned
/// off (`without_features`) and those `enable` names turned on
/// (`with_features`).
fn boards_for(
    sel: &BoardSel,
    root: &Path,
    disable: &[String],
    enable: &[String],
) -> Result<Vec<Board>> {
    let boards = match sel {
        BoardSel::One(name) => vec![load_board(root, name)?],
        BoardSel::All => load_all(root)?,
    };
    boards
        .into_iter()
        .map(|b| with_features(root, without_features(root, b, disable)?, disable, enable))
        .collect()
}

fn cmd_boards(root: &Path) -> Result<()> {
    let boards = load_all(root)?;
    for b in boards {
        if b.kernel_features.is_empty() {
            println!(
                "{:<12} target={:<35} features={}",
                b.name,
                b.target,
                b.features.join(","),
            );
        } else {
            println!(
                "{:<12} target={:<35} features={} kernel={}",
                b.name,
                b.target,
                b.features.join(","),
                b.kernel_features.join(","),
            );
        }
    }
    Ok(())
}

/// Union of `board.features` and `board.kernel_features`. Used by
/// commands that target the kernel crate; `bench-large` and similar
/// kernel-only flags live in `kernel_features` and only activate on
/// these paths.
fn kernel_feature_union(b: &Board) -> Vec<String> {
    let mut v = b.features.clone();
    v.extend(b.kernel_features.iter().cloned());
    v
}

/// The directory of `b`'s package, which is named after it, and its
/// parsed `Cargo.toml`.
fn package_manifest(root: &Path, b: &Board) -> Result<(PathBuf, toml::Value)> {
    let dir = root.join(&b.package);
    let cargo_toml = dir.join("Cargo.toml");
    let text = std::fs::read_to_string(&cargo_toml)
        .with_context(|| format!("reading {}", cargo_toml.display()))?;
    let value: toml::Value =
        toml::from_str(&text).with_context(|| format!("parsing {}", cargo_toml.display()))?;
    Ok((dir, value))
}

/// The strings of a TOML array, or none.
fn strings(v: Option<&toml::Value>) -> Vec<String> {
    v.and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// The features of the package `manifest` describes that `b` enables:
/// the board's features and kernel features, the package's `default`
/// unless the board opts out, and every feature they enable in turn
/// through the package's `[features]` table. A `dep:` or
/// `crate/feature` entry enables no feature of the package.
fn enabled_features(manifest: &toml::Value, b: &Board) -> BTreeSet<String> {
    let mut roots = kernel_feature_union(b);
    if b.default_features {
        roots.push("default".into());
    }
    expand_features(manifest, roots)
}

/// `roots` and every feature of the package `manifest` describes that
/// they enable in turn through its `[features]` table. A `dep:` or
/// `crate/feature` entry enables no feature of the package.
fn expand_features(manifest: &toml::Value, roots: Vec<String>) -> BTreeSet<String> {
    let table = manifest.get("features");
    let mut enabled: BTreeSet<String> = BTreeSet::new();
    let mut pending = roots;
    while let Some(feature) = pending.pop() {
        if feature.starts_with("dep:") || feature.contains('/') || !enabled.insert(feature.clone())
        {
            continue;
        }
        pending.extend(strings(table.and_then(|t| t.get(&feature))));
    }
    enabled
}

/// `b` with the features of its package that `disable` names turned off,
/// with every feature that enables one of them: the features
/// `enabled_features` finds, less those, listed explicitly with the
/// package defaults off. A name the board does not enable changes
/// nothing; one that is no feature of the package fails.
fn without_features(root: &Path, b: Board, disable: &[String]) -> Result<Board> {
    if disable.is_empty() {
        return Ok(b);
    }
    let (_, manifest) = package_manifest(root, &b)?;
    let table = manifest.get("features");
    for feature in disable {
        if table.and_then(|t| t.get(feature)).is_none() {
            bail!("`{feature}` is no feature of package {}", b.package);
        }
    }
    let features = enabled_features(&manifest, &b)
        .into_iter()
        .filter(|feature| {
            feature != "default"
                && expand_features(&manifest, vec![feature.clone()])
                    .iter()
                    .all(|enabled| !disable.contains(enabled))
        })
        .collect();
    Ok(Board {
        features,
        kernel_features: Vec::new(),
        default_features: false,
        ..b
    })
}

/// `b` with the features of its package that `enable` names added to
/// its kernel features, which reach the package alone. One that is no
/// feature of the package fails, as does one that enables a feature
/// `disable` names.
fn with_features(
    root: &Path,
    mut b: Board,
    disable: &[String],
    enable: &[String],
) -> Result<Board> {
    if enable.is_empty() {
        return Ok(b);
    }
    let (_, manifest) = package_manifest(root, &b)?;
    let table = manifest.get("features");
    for feature in enable {
        if table.and_then(|t| t.get(feature)).is_none() {
            bail!("`{feature}` is no feature of package {}", b.package);
        }
        if let Some(off) = expand_features(&manifest, vec![feature.clone()])
            .into_iter()
            .find(|enabled| disable.contains(enabled))
        {
            bail!("`{feature}` enables `{off}`, which --disable turns off");
        }
        if !b.kernel_features.contains(feature) {
            b.kernel_features.push(feature.clone());
        }
    }
    Ok(b)
}

/// The integration test targets of `b`'s package that the board's
/// features enable (`enabled_features`): its `[[test]]` entries whose
/// `required-features` the board enables, and the `tests/*.rs` files no
/// entry names, which cargo discovers with none required.
fn enabled_test_targets(root: &Path, b: &Board) -> Result<Vec<String>> {
    let (dir, value) = package_manifest(root, b)?;
    let enabled = enabled_features(&value, b);

    let mut targets = Vec::new();
    let mut named_paths = BTreeSet::new();
    for test in value
        .get("test")
        .and_then(|t| t.as_array())
        .into_iter()
        .flatten()
    {
        let name = test
            .get("name")
            .and_then(|n| n.as_str())
            .ok_or_else(|| anyhow!("{}/Cargo.toml: [[test]] without a name", dir.display()))?;
        let path = test
            .get("path")
            .and_then(|p| p.as_str())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(format!("tests/{name}.rs")));
        named_paths.insert(path);
        if strings(test.get("required-features"))
            .iter()
            .all(|f| enabled.contains(f))
        {
            targets.push(name.to_owned());
        }
    }
    let autotests = value
        .get("package")
        .and_then(|p| p.get("autotests"))
        .and_then(|a| a.as_bool())
        .unwrap_or(true);
    if autotests {
        let tests_dir = dir.join("tests");
        for entry in std::fs::read_dir(&tests_dir)
            .with_context(|| format!("listing {}", tests_dir.display()))?
        {
            let path = entry?.path();
            let relative = path.strip_prefix(&dir)?.to_path_buf();
            if path.extension().is_some_and(|e| e == "rs") && !named_paths.contains(&relative) {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    targets.push(stem.to_owned());
                }
            }
        }
    }
    Ok(targets)
}

/// Whether the active toolchain has the standard library for `target`:
/// rustup places each installed target under `lib/rustlib/<triple>/lib`
/// in the sysroot.
fn target_installed(sh: &Shell, target: &str) -> Result<bool> {
    let sysroot = xshell::cmd!(sh, "rustc --print sysroot")
        .read()
        .context("querying the rustc sysroot")?;
    Ok(Path::new(sysroot.trim())
        .join("lib/rustlib")
        .join(target)
        .join("lib")
        .is_dir())
}

fn cmd_check(
    sh: &Shell,
    root: &Path,
    sel: BoardSel,
    skip_missing_targets: bool,
    disable: &[String],
    enable: &[String],
) -> Result<()> {
    for b in boards_for(&sel, root, disable, enable)? {
        if skip_missing_targets && !target_installed(sh, &b.target)? {
            eprintln!(
                "==> skip check {} (target {} not installed)",
                b.name, b.target
            );
            continue;
        }
        eprintln!("==> check {}", b.name);
        let pkg = b.package.clone();
        let features = kernel_feature_union(&b);
        cargo::run_cargo(
            sh,
            root,
            &b,
            "check",
            CargoTarget::Package(&pkg),
            true,
            &[],
            &features,
        )?;
    }
    Ok(())
}

fn cmd_build(
    sh: &Shell,
    root: &Path,
    sel: BoardSel,
    release: bool,
    package: Option<String>,
    example: Option<String>,
    disable: &[String],
    enable: &[String],
) -> Result<()> {
    if let Some(example) = example {
        // Example build: resolve via the same path as `run`, but stop
        // at the link step. Pass only `board.features` (chip-* flags,
        // same as `cmd_run`); kernel-only features like `bench-large`
        // don't belong on example crates.
        let board_name = match sel {
            BoardSel::One(name) => name,
            BoardSel::All => bail!("`--example` requires a specific `--board` (not `all`)"),
        };
        let board = load_board(root, &board_name)?;
        let dir = resolve_example(root, &board, &example)?;
        eprintln!(
            "==> build {} :: {} ({})",
            board.name,
            example,
            dir.display()
        );
        let manifest = dir.join("Cargo.toml");
        cargo::run_cargo(
            sh,
            root,
            &board,
            "build",
            CargoTarget::Manifest(&manifest),
            release,
            &[],
            &board.features,
        )?;
        return Ok(());
    }
    for b in boards_for(&sel, root, disable, enable)? {
        eprintln!("==> build {}", b.name);
        let pkg = package.clone().unwrap_or_else(|| b.package.clone());
        let features = kernel_feature_union(&b);
        cargo::run_cargo(
            sh,
            root,
            &b,
            "build",
            CargoTarget::Package(&pkg),
            release,
            &[],
            &features,
        )?;
    }
    Ok(())
}

fn cmd_test(
    sh: &Shell,
    root: &Path,
    sel: BoardSel,
    filter: Option<String>,
    include_hw: bool,
    flash: bool,
    disable: &[String],
    enable: &[String],
) -> Result<()> {
    let mut boards = boards_for(&sel, root, disable, enable)?;
    if matches!(sel, BoardSel::All) && !include_hw {
        boards.retain(|b| b.test_runner != TestRunner::ProbeRs);
    }
    for mut b in boards {
        if b.test_runner == TestRunner::None {
            eprintln!("==> skip tests on {} (no test runner)", b.name);
            continue;
        }
        eprintln!("==> test {}", b.name);
        let pkg = b.package.clone();
        let features = kernel_feature_union(&b);
        let mut extra: Vec<String> = Vec::new();
        // `lib_only` boards run just the crate's unit tests, whose custom
        // runner takes no filter, so a filter is dropped for them.
        if b.lib_only {
            extra.push("--lib".into());
        }
        // When a filter is given, select the target via `--test NAME`
        // rather than passing it as a positional. Positional filters are
        // forwarded to the libtest harness on the runner's argv, and
        // probe-rs (test_runner = ProbeRs) rejects unknown args on
        // harness=false binaries.
        if let Some(name) = &filter {
            if !b.lib_only {
                extra.push("--test".into());
                extra.push(name.clone());
            }
        } else if !b.lib_tests {
            for name in enabled_test_targets(root, &b)? {
                extra.push("--test".into());
                extra.push(name);
            }
        }
        // Each test binary runs under `xtask timeout`, in front of the
        // board's runner or as the runner of a native binary. Cargo splits
        // a runner on whitespace.
        let xtask = std::env::current_exe().context("locating the xtask binary")?;
        let xtask = xtask.to_str().filter(|p| !p.contains(char::is_whitespace));
        let xtask = xtask.ok_or_else(|| anyhow!("xtask path unusable in a cargo runner"))?;
        let mut args = vec!["timeout".to_owned(), b.test_timeout.to_string()];
        if let Some(runner) = b.runner.take() {
            args.push(runner.program);
            args.extend(runner.args);
        }
        b.runner = Some(Runner {
            program: xtask.to_owned(),
            args,
        });
        if b.ram && !flash && !b.lib_only {
            test_from_ram(sh, root, &b, filter.as_deref(), &features)?;
            continue;
        }
        cargo::run_cargo(
            sh,
            root,
            &b,
            "test",
            CargoTarget::Package(&pkg),
            true,
            &extra,
            &features,
        )?;
    }
    Ok(())
}

/// Run `b`'s tests from RAM: each target builds with the khal's layout of
/// an image loaded into RAM (`SCARS_MEMORY=ram`, under `target/ram`, apart
/// from the flash build), and the runner loads it there. A target whose
/// image does not fit in RAM runs from flash, as on a board without
/// `ram`. The targets are `filter`'s test, or the lib unit tests unless
/// the board sets `lib_tests = false` and every test target it enables.
fn test_from_ram(
    sh: &Shell,
    root: &Path,
    b: &Board,
    filter: Option<&str>,
    features: &[String],
) -> Result<()> {
    let mut ram_board = b.clone();
    ram_board.env.insert("SCARS_MEMORY".into(), "ram".into());
    let target_dir = root.join("target").join("ram");
    ram_board
        .env
        .insert("CARGO_TARGET_DIR".into(), target_dir.display().to_string());

    let mut ram: Vec<Vec<String>> = match filter {
        Some(name) => vec![vec!["--test".into(), name.into()]],
        None => {
            let mut targets = Vec::new();
            if b.lib_tests {
                targets.push(vec!["--lib".into()]);
            }
            for name in enabled_test_targets(root, b)? {
                targets.push(vec!["--test".into(), name]);
            }
            targets
        }
    };
    let mut flash: Vec<Vec<String>> = Vec::new();
    // Cargo stops at the first target that fails to link, so each pass
    // moves the targets it found too large for RAM to the flash run and
    // builds the rest again.
    while !ram.is_empty() {
        let unfit = cargo::unfit_test_targets(sh, root, &ram_board, &b.package, &ram, features)?;
        if unfit.is_empty() {
            break;
        }
        for target in unfit {
            let Some(position) = ram.iter().position(|t| *t == target) else {
                bail!("cargo reported {} unselected", target.join(" "));
            };
            eprintln!(
                "==> {} does not fit in RAM on {}; runs from flash",
                target.join(" "),
                b.name
            );
            flash.push(ram.remove(position));
        }
    }
    if !ram.is_empty() {
        eprintln!("==> test {} from RAM", b.name);
        cargo::run_cargo(
            sh,
            root,
            &ram_board,
            "test",
            CargoTarget::Package(&b.package),
            true,
            &ram.concat(),
            features,
        )?;
    }
    if !flash.is_empty() {
        eprintln!("==> test {} from flash", b.name);
        cargo::run_cargo(
            sh,
            root,
            b,
            "test",
            CargoTarget::Package(&b.package),
            true,
            &flash.concat(),
            features,
        )?;
    }
    Ok(())
}

fn cmd_bench(
    sh: &Shell,
    root: &Path,
    sel: BoardSel,
    filter: Option<String>,
    include_hw: bool,
    disable: &[String],
    enable: &[String],
) -> Result<()> {
    let mut boards = boards_for(&sel, root, disable, enable)?;
    if matches!(sel, BoardSel::All) && !include_hw {
        boards.retain(|b| b.test_runner != TestRunner::ProbeRs);
    }
    for b in boards {
        if b.test_runner == TestRunner::None {
            eprintln!("==> skip benches on {} (no test runner)", b.name);
            continue;
        }
        if b.lib_only {
            // The synchronous test-harness backend records context
            // switches instead of executing them; bench binaries
            // would spin in the idle loop forever.
            eprintln!("==> skip benches on {} (lib_only board)", b.name);
            continue;
        }
        let entries = load_bench_entries(root, &b.package)?;
        let selected: Vec<&manifest::BenchEntry> = match filter.as_ref() {
            Some(name) => entries.iter().filter(|e| e.name == *name).collect(),
            None => entries.iter().collect(),
        };
        if selected.is_empty() {
            if let Some(name) = &filter {
                bail!("no bench named {:?} in package {}", name, b.package);
            } else {
                eprintln!("==> bench {}: no [[bench]] entries", b.name);
                continue;
            }
        }
        // Drive each bench via `cargo test --bench NAME` (not `cargo
        // bench`). cargo bench appends `--bench` to the runner argv to
        // signal libtest's bench mode — but our harness=false binaries
        // don't run libtest, and probe-rs rejects the unknown arg.
        // Using `cargo test --bench NAME` per bench also avoids cargo
        // pulling in the lib's unit-test target on every run.
        let features = kernel_feature_union(&b);
        let enabled = enabled_features(&package_manifest(root, &b)?.1, &b);
        for entry in selected {
            let unmet: Vec<&String> = entry
                .required_features
                .iter()
                .filter(|f| !enabled.contains(*f))
                .collect();
            if !unmet.is_empty() {
                eprintln!(
                    "==> skip bench {} on {} (requires {:?})",
                    entry.name, b.name, unmet
                );
                continue;
            }
            eprintln!("==> bench {} on {}", entry.name, b.name);
            let extra = vec![
                "--bench".into(),
                entry.name.clone(),
                "--".into(),
                "--nocapture".into(),
            ];
            cargo::run_cargo(
                sh,
                root,
                &b,
                "test",
                CargoTarget::Package(&b.package),
                true,
                &extra,
                &features,
            )?;
        }
    }
    Ok(())
}

fn resolve_example(root: &Path, board: &Board, slug: &str) -> Result<PathBuf> {
    let candidates: Vec<PathBuf> = board
        .examples_dirs
        .iter()
        .map(|d| root.join(d).join(slug))
        .collect();
    for dir in &candidates {
        let cargo_toml = dir.join("Cargo.toml");
        if !cargo_toml.exists() {
            continue;
        }
        // Convention: example crate name == directory name. Sanity-check the manifest
        // so a future drift fails loud rather than silently picking the wrong crate.
        let text = std::fs::read_to_string(&cargo_toml)
            .with_context(|| format!("reading {}", cargo_toml.display()))?;
        let value: toml::Value =
            toml::from_str(&text).with_context(|| format!("parsing {}", cargo_toml.display()))?;
        let pkg_name = value
            .get("package")
            .and_then(|p| p.get("name"))
            .and_then(|n| n.as_str())
            .ok_or_else(|| anyhow!("{} missing package.name", cargo_toml.display()))?;
        if pkg_name != slug {
            bail!(
                "example {} declares package.name = {:?}; convention requires it to match the directory ({:?})",
                cargo_toml.display(),
                pkg_name,
                slug
            );
        }
        return Ok(dir.clone());
    }
    bail!(
        "example '{slug}' not found in any of {:?}",
        candidates
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
    );
}

fn cmd_run(sh: &Shell, root: &Path, board: &str, example: &str, release: bool) -> Result<()> {
    let board = load_board(root, board)?;
    if board.runner.is_none() && board.target != "x86_64-unknown-linux-gnu" {
        bail!("board {} has no [runner] config", board.name);
    }
    let dir = resolve_example(root, &board, example)?;
    eprintln!("==> run {} :: {} ({})", board.name, example, dir.display());
    // Examples may live outside workspace.members (e.g. same-named
    // `tasking` per chip family), so drive them by manifest path. This
    // works equally for in-workspace and standalone example crates.
    let manifest = dir.join("Cargo.toml");
    // Strict pass-through of `board.features` only — `kernel_features`
    // (e.g. `bench-large`) stay kernel-side. Examples must declare
    // every feature in `board.features`; cargo errors loudly on
    // mismatch.
    cargo::run_cargo(
        sh,
        root,
        &board,
        "run",
        CargoTarget::Manifest(&manifest),
        release,
        &[],
        &board.features,
    )?;
    Ok(())
}

fn cmd_flash(sh: &Shell, root: &Path, board: &str, example: &str) -> Result<()> {
    let b = load_board(root, board)?;
    if b.runner.is_none() {
        bail!("board {} has no [runner] config to flash through", b.name);
    }
    cmd_run(sh, root, board, example, true)
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let root = workspace_root()?;
    let sh = Shell::new()?;
    match cli.cmd {
        Cmd::Boards => cmd_boards(&root),
        Cmd::Check {
            board,
            skip_missing_targets,
            disable,
            enable,
        } => cmd_check(&sh, &root, board, skip_missing_targets, &disable, &enable),
        Cmd::Build {
            board,
            release,
            package,
            example,
            disable,
            enable,
        } => cmd_build(
            &sh, &root, board, release, package, example, &disable, &enable,
        ),
        Cmd::Test {
            board,
            filter,
            include_hw,
            flash,
            disable,
            enable,
        } => cmd_test(
            &sh, &root, board, filter, include_hw, flash, &disable, &enable,
        ),
        Cmd::Bench {
            board,
            filter,
            include_hw,
            disable,
            enable,
        } => cmd_bench(&sh, &root, board, filter, include_hw, &disable, &enable),
        Cmd::Run {
            board,
            example,
            release,
        } => cmd_run(&sh, &root, &board, &example, release),
        Cmd::Flash { board, example } => cmd_flash(&sh, &root, &board, &example),
        Cmd::Upload(args) => upload::run(args),
        Cmd::Publish(args) => publish::run(&sh, &root, args),
        Cmd::Timeout { secs, command } => cmd_timeout(secs, &command),
    }
}

fn cmd_timeout(secs: u64, command: &[String]) -> Result<()> {
    let (program, args) = command
        .split_first()
        .ok_or_else(|| anyhow!("timeout: no command"))?;
    let mut child = std::process::Command::new(program)
        .args(args)
        .spawn()
        .with_context(|| format!("starting {program}"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        if let Some(status) = child.try_wait()? {
            std::process::exit(status.code().unwrap_or(1));
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            eprintln!("error: {program} timed out after {secs} s");
            std::process::exit(124);
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

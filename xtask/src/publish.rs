//! Packaging and publishing of the workspace's crates to crates.io.
//!
//! The published crates are the workspace members without `publish =
//! false`. A crate publishes after every published crate it depends on
//! (a normal or build dependency, optional ones included), so `cargo
//! publish` of each resolves the crates ahead of it from crates.io.
//!
//! Each crate builds with the target and features of its
//! `[package.metadata.docs.rs]` table: the first of its `targets`, the
//! host without one. The `RUSTUP_TOOLCHAIN` and `CARGO_UNSTABLE_*`
//! entries of the `[env]` of the boards on that target select the
//! toolchain; the boards on one target agree on them.
//!
//! A dry run uploads nothing. One `cargo package` packages every crate,
//! resolving each against the others' packages, and each package builds
//! unpacked under `<target-dir>/publish`, its workspace dependencies
//! patched to their unpacked packages. A dry run reports every crate
//! whose package fails to build.

use crate::manifest::load_all;
use anyhow::{Context, Result, anyhow, bail};
use clap::Args as ClapArgs;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use xshell::{Shell, cmd};

#[derive(ClapArgs, Debug)]
pub struct Args {
    /// Package every crate and build each package, uploading nothing.
    #[arg(long)]
    dry_run: bool,
    /// Publish from this crate on, in dependency order: the crates
    /// ahead of it are on crates.io from an earlier publish.
    #[arg(long, conflicts_with = "dry_run")]
    from: Option<String>,
}

/// A published crate of the workspace.
struct Crate {
    name: String,
    version: String,
    /// The published crates of the workspace it depends on.
    deps: BTreeSet<String>,
    /// The first of its docs.rs `targets`; the host without one.
    target: Option<String>,
    /// Its docs.rs `features`.
    features: Vec<String>,
}

/// Publish the workspace's published crates in dependency order, or with
/// `--dry-run` package and build them.
pub fn run(sh: &Shell, root: &Path, args: Args) -> Result<()> {
    let _dir = sh.push_dir(root);
    let metadata = cmd!(sh, "cargo metadata --format-version 1 --no-deps")
        .read()
        .context("reading the workspace metadata")?;
    let metadata: serde_json::Value =
        serde_json::from_str(&metadata).context("parsing the workspace metadata")?;
    let order = dependency_order(published_crates(&metadata)?)?;
    let names: Vec<&str> = order.iter().map(|c| c.name.as_str()).collect();
    eprintln!("==> publish order: {}", names.join(" "));
    let target_dir = metadata["target_directory"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("cargo metadata names no target directory"))?;
    if args.dry_run {
        dry_run(sh, root, &target_dir, &order)
    } else {
        publish(sh, root, &order, args.from.as_deref())
    }
}

/// The workspace members `metadata` describes that are published: those
/// whose `publish` is unset or names a registry.
fn published_crates(metadata: &serde_json::Value) -> Result<Vec<Crate>> {
    let packages = metadata["packages"]
        .as_array()
        .ok_or_else(|| anyhow!("cargo metadata lists no packages"))?;
    let published: Vec<&serde_json::Value> = packages
        .iter()
        .filter(|p| p["publish"].as_array().is_none_or(|r| !r.is_empty()))
        .collect();
    let names: BTreeSet<&str> = published
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    published
        .iter()
        .map(|p| {
            let name = p["name"].as_str().unwrap_or_default().to_owned();
            let deps = p["dependencies"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|d| d["kind"].as_str() != Some("dev"))
                .filter_map(|d| d["name"].as_str())
                .filter(|d| names.contains(d))
                .map(str::to_owned)
                .collect();
            let docs = &p["metadata"]["docs"]["rs"];
            let strings = |v: &serde_json::Value| -> Vec<String> {
                v.as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|s| s.as_str().map(str::to_owned))
                    .collect()
            };
            Ok(Crate {
                version: p["version"]
                    .as_str()
                    .ok_or_else(|| anyhow!("package {name} has no version"))?
                    .to_owned(),
                deps,
                target: strings(&docs["targets"]).into_iter().next(),
                features: strings(&docs["features"]),
                name,
            })
        })
        .collect()
}

/// `crates` with each after every crate it depends on; crates whose
/// dependencies are all ahead of them go in name order.
fn dependency_order(mut crates: Vec<Crate>) -> Result<Vec<Crate>> {
    crates.sort_by(|a, b| a.name.cmp(&b.name));
    let mut order: Vec<Crate> = Vec::with_capacity(crates.len());
    let mut placed: BTreeSet<String> = BTreeSet::new();
    while !crates.is_empty() {
        let Some(next) = crates.iter().position(|c| c.deps.is_subset(&placed)) else {
            let names: Vec<&str> = crates.iter().map(|c| c.name.as_str()).collect();
            bail!("dependency cycle among {}", names.join(", "));
        };
        let next = crates.remove(next);
        placed.insert(next.name.clone());
        order.push(next);
    }
    Ok(order)
}

/// The toolchain `[env]` entries, `RUSTUP_TOOLCHAIN` and
/// `CARGO_UNSTABLE_*`, of the boards on `target`, which agree on them.
/// None for the host or a target no board names.
fn toolchain_env(root: &Path, target: Option<&str>) -> Result<BTreeMap<String, String>> {
    let Some(target) = target else {
        return Ok(BTreeMap::new());
    };
    let mut chosen: Option<(String, BTreeMap<String, String>)> = None;
    for board in load_all(root)?.into_iter().filter(|b| b.target == target) {
        let env: BTreeMap<String, String> = board
            .env
            .into_iter()
            .filter(|(k, _)| k == "RUSTUP_TOOLCHAIN" || k.starts_with("CARGO_UNSTABLE_"))
            .collect();
        match &chosen {
            Some((other, chosen_env)) if *chosen_env != env => bail!(
                "boards {other} and {} select different toolchains for {target}",
                board.name
            ),
            Some(_) => {}
            None => chosen = Some((board.name, env)),
        }
    }
    Ok(chosen.map(|(_, env)| env).unwrap_or_default())
}

/// The cargo arguments that select `c`'s target and features.
fn target_args(c: &Crate) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(target) = &c.target {
        args.push("--target".to_owned());
        args.push(target.clone());
    }
    if !c.features.is_empty() {
        args.push("--features".to_owned());
        args.push(c.features.join(","));
    }
    args
}

/// Package every crate of `order` in one `cargo package`, and build each
/// package unpacked under `<target_dir>/publish`. Fails naming every crate
/// whose package does not build.
fn dry_run(sh: &Shell, root: &Path, target_dir: &Path, order: &[Crate]) -> Result<()> {
    let mut args: Vec<String> = vec![
        "package".into(),
        "--no-verify".into(),
        "--allow-dirty".into(),
    ];
    for c in order {
        args.push("-p".into());
        args.push(c.name.clone());
    }
    eprintln!("==> package");
    cmd!(sh, "cargo {args...}")
        .run()
        .context("cargo package failed")?;

    let src = target_dir.join("publish").join("src");
    if src.exists() {
        std::fs::remove_dir_all(&src).with_context(|| format!("removing {}", src.display()))?;
    }
    std::fs::create_dir_all(&src).with_context(|| format!("creating {}", src.display()))?;
    let unpacked = |c: &Crate| src.join(format!("{}-{}", c.name, c.version));
    for c in order {
        let package = target_dir
            .join("package")
            .join(format!("{}-{}.crate", c.name, c.version));
        cmd!(sh, "tar -xzf {package} -C {src}")
            .run()
            .with_context(|| format!("unpacking {}", package.display()))?;
        // The unpacked package lies under the workspace root; its own
        // `[workspace]` makes it the root of its build.
        let manifest = unpacked(c).join("Cargo.toml");
        let text = std::fs::read_to_string(&manifest)
            .with_context(|| format!("reading {}", manifest.display()))?;
        std::fs::write(&manifest, text + "\n[workspace]\n")
            .with_context(|| format!("writing {}", manifest.display()))?;
    }

    let by_name: BTreeMap<&str, &Crate> = order.iter().map(|c| (c.name.as_str(), c)).collect();
    let build_dir = target_dir.join("publish").join("target");
    let mut failed: Vec<&str> = Vec::new();
    for c in order {
        eprintln!("==> build package {} {}", c.name, c.version);
        let manifest = unpacked(c).join("Cargo.toml");
        let mut args: Vec<String> = vec!["build".into(), "--manifest-path".into()];
        args.push(manifest.display().to_string());
        args.extend(target_args(c));
        // Every crate the package reaches through workspace crates
        // resolves to its unpacked package.
        let mut reached: BTreeSet<&str> = BTreeSet::new();
        let mut pending: Vec<&str> = c.deps.iter().map(String::as_str).collect();
        while let Some(dep) = pending.pop() {
            if reached.insert(dep) {
                pending.extend(by_name[dep].deps.iter().map(String::as_str));
            }
        }
        for dep in reached {
            args.push("--config".into());
            args.push(format!(
                "patch.crates-io.{dep}.path='{}'",
                unpacked(by_name[dep]).display()
            ));
        }
        let mut command = cmd!(sh, "cargo {args...}").env("CARGO_TARGET_DIR", &build_dir);
        for (k, v) in toolchain_env(root, c.target.as_deref())? {
            command = command.env(k, v);
        }
        if command.run().is_err() {
            failed.push(&c.name);
        }
    }
    if !failed.is_empty() {
        bail!("the packages of {} fail to build", failed.join(", "));
    }
    eprintln!("==> every package builds");
    Ok(())
}

/// `cargo publish` each crate of `order` from `from` on, stopping at the
/// first that fails.
fn publish(sh: &Shell, root: &Path, order: &[Crate], from: Option<&str>) -> Result<()> {
    let start = match from {
        Some(name) => order
            .iter()
            .position(|c| c.name == name)
            .ok_or_else(|| anyhow!("{name} is no published crate of the workspace"))?,
        None => 0,
    };
    for c in &order[start..] {
        eprintln!("==> publish {} {}", c.name, c.version);
        let mut args: Vec<String> = vec!["publish".into(), "-p".into(), c.name.clone()];
        args.extend(target_args(c));
        let mut command = cmd!(sh, "cargo {args...}");
        for (k, v) in toolchain_env(root, c.target.as_deref())? {
            command = command.env(k, v);
        }
        command.run().with_context(|| {
            format!(
                "cargo publish failed for {}; resume with --from {}",
                c.name, c.name
            )
        })?;
    }
    Ok(())
}

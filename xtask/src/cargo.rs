use crate::manifest::Board;
use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::path::Path;
use xshell::{Shell, cmd};

/// Translate a board manifest into the environment variables cargo respects:
/// - `CARGO_TARGET_<TRIPLE>_RUSTFLAGS` for linker script + extra rustflags
/// - `CARGO_TARGET_<TRIPLE>_RUNNER` for the qemu / probe-rs / etc. runner
/// - any `[env]` keys verbatim
///
/// The linker script path is resolved against `workspace_root` so the
/// flag works regardless of where rust-lld is ultimately invoked from
/// (notably: example crates outside the workspace run with their own
/// build CWD, not the workspace root).
pub fn project_env(board: &Board, workspace_root: &Path) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    // Cargo's `CARGO_TARGET_<triple>_*` lookup uppercases the triple
    // and replaces every non-alphanumeric byte with `_` — not just
    // `-`. Targets with a `.` (e.g. `thumbv8m.main-none-eabihf`)
    // silently miss if we only swap dashes, and the linker script /
    // runner never apply.
    let triple_key: String = board
        .target
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();

    if let Some(linker) = &board.linker {
        let mut flags: Vec<String> = Vec::new();
        if let Some(script) = &linker.script {
            let script_path = workspace_root.join(script);
            flags.push(format!("-Clink-arg=-T{}", script_path.display()));
        }
        flags.extend(linker.rustflags.iter().cloned());
        if !flags.is_empty() {
            // CARGO_TARGET_<TRIPLE>_RUSTFLAGS is split on whitespace; flags must not contain spaces.
            env.insert(
                format!("CARGO_TARGET_{triple_key}_RUSTFLAGS"),
                flags.join(" "),
            );
        }
    }

    if let Some(r) = &board.runner {
        let mut parts = Vec::with_capacity(1 + r.args.len());
        parts.push(r.program.clone());
        parts.extend(r.args.iter().cloned());
        env.insert(format!("CARGO_TARGET_{triple_key}_RUNNER"), parts.join(" "));
    }

    for (k, v) in &board.env {
        env.insert(k.clone(), v.clone());
    }

    env
}

/// How to point cargo at the target crate. Workspace members (the
/// `scars` lib, in-workspace examples) come in by `-p name`; standalone
/// example crates that live outside the workspace come in by
/// `--manifest-path Cargo.toml` so cargo can find them without a
/// matching workspace member.
pub enum CargoTarget<'a> {
    Package(&'a str),
    Manifest(&'a Path),
}

/// The arguments of a cargo subcommand against `target` for `board`.
fn cargo_args(
    board: &Board,
    sub: &str,
    target: CargoTarget<'_>,
    release: bool,
    extra: &[String],
    features: &[String],
) -> Vec<String> {
    let features = features.join(",");
    let mut args: Vec<String> = vec![sub.into()];
    match target {
        CargoTarget::Package(name) => {
            args.push("-p".into());
            args.push(name.into());
        }
        CargoTarget::Manifest(path) => {
            args.push("--manifest-path".into());
            args.push(path.display().to_string());
        }
    }
    args.push("--target".into());
    args.push(board.target.clone());
    if !board.default_features {
        args.push("--no-default-features".into());
    }
    args.push("--features".into());
    args.push(features);
    if release {
        args.push("--release".into());
    }
    args.extend(extra.iter().cloned());
    args
}

/// Drive a cargo subcommand against `target`, forwarding the
/// explicit `features` list (caller decides whether to use
/// `board.features` only or the union with `board.kernel_features`).
pub fn run_cargo(
    sh: &Shell,
    workspace_root: &Path,
    board: &Board,
    sub: &str,
    target: CargoTarget<'_>,
    release: bool,
    extra: &[String],
    features: &[String],
) -> Result<()> {
    let env = project_env(board, workspace_root);
    let args = cargo_args(board, sub, target, release, extra, features);

    let _dir = sh.push_dir(workspace_root);
    let mut command = cmd!(sh, "cargo {args...}");
    for (k, v) in &env {
        command = command.env(k, v);
    }
    command
        .run()
        .with_context(|| format!("cargo {sub} failed for board {}", board.name))?;
    Ok(())
}

/// Build the release test targets `targets` of `package` for `board` with
/// `cargo test --no-run`, and return those whose image does not fit the
/// board's memory: the linker reports a section that will not fit in its
/// region. Each target is the cargo arguments that select it, `--lib` or
/// `--test NAME`. Cargo stops at the first target that fails, so one past
/// it is neither built nor returned. Any other error fails.
pub fn unfit_test_targets(
    sh: &Shell,
    workspace_root: &Path,
    board: &Board,
    package: &str,
    targets: &[Vec<String>],
    features: &[String],
) -> Result<Vec<Vec<String>>> {
    let env = project_env(board, workspace_root);
    let mut extra: Vec<String> = vec!["--no-run".into(), "--message-format=json".into()];
    extra.extend(targets.concat());
    let args = cargo_args(
        board,
        "test",
        CargoTarget::Package(package),
        true,
        &extra,
        features,
    );

    let _dir = sh.push_dir(workspace_root);
    let mut command = cmd!(sh, "cargo {args...}").ignore_status();
    for (k, v) in &env {
        command = command.env(k, v);
    }
    let output = command
        .read()
        .with_context(|| format!("cargo test --no-run failed for board {}", board.name))?;

    // The errors of each failed target, and whether one of them is a
    // region overflow.
    let mut failed: Vec<(Vec<String>, bool, Vec<String>)> = Vec::new();
    let mut success = false;
    for line in output.lines() {
        let Ok(message) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match message["reason"].as_str() {
            Some("build-finished") => success = message["success"].as_bool() == Some(true),
            Some("compiler-message") if message["message"]["level"] == "error" => {
                let kinds = message["target"]["kind"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let target: Vec<String> = if kinds.iter().any(|k| k == "lib") {
                    vec!["--lib".into()]
                } else {
                    let name = message["target"]["name"].as_str().unwrap_or_default();
                    vec!["--test".into(), name.into()]
                };
                let rendered = message["message"]["rendered"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let overflow = rendered.contains("will not fit in region");
                match failed.iter_mut().find(|(t, _, _)| *t == target) {
                    Some((_, unfit, errors)) => {
                        *unfit |= overflow;
                        errors.push(rendered);
                    }
                    None => failed.push((target, overflow, vec![rendered])),
                }
            }
            _ => {}
        }
    }
    if success {
        return Ok(Vec::new());
    }
    let mut unfit = Vec::new();
    let mut errors = Vec::new();
    for (target, overflow, rendered) in failed {
        if overflow {
            unfit.push(target);
        } else {
            errors.extend(rendered);
        }
    }
    if !errors.is_empty() || unfit.is_empty() {
        for error in errors {
            eprint!("{error}");
        }
        bail!("cargo test --no-run failed for board {}", board.name);
    }
    Ok(unfit)
}

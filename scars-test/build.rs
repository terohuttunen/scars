//! Emits the test thread stack sizes of `scars_test::stack` into
//! `OUT_DIR/stack_sizes.rs`. Each tier's size comes from its variable
//! in `TIERS`, which a board sets in its manifest's `[env]`; unset, it
//! is the tier's default for a hosted or a bare-metal target. Panics on
//! a size that is not a number of bytes, or on tiers out of order.

use std::env;
use std::fs;
use std::path::PathBuf;

/// Tier name, its variable, and its default on a hosted and on a
/// bare-metal target.
const TIERS: [(&str, &str, usize, usize); 3] = [
    ("SMALL", "SCARS_TEST_STACK_SMALL", 16384, 1024),
    ("MEDIUM", "SCARS_TEST_STACK_MEDIUM", 16384, 2048),
    ("LARGE", "SCARS_TEST_STACK_LARGE", 16384, 4096),
];

fn main() {
    let hosted = env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os != "none");

    let mut sizes = Vec::new();
    for (tier, var, hosted_default, bare_metal_default) in TIERS {
        println!("cargo:rerun-if-env-changed={var}");
        let size = match env::var(var) {
            Ok(value) => value
                .parse::<usize>()
                .unwrap_or_else(|_| panic!("{var} = {value:?} is not a number of bytes")),
            Err(_) if hosted => hosted_default,
            Err(_) => bare_metal_default,
        };
        sizes.push((tier, size));
    }
    for pair in sizes.windows(2) {
        let [(smaller, smaller_size), (larger, larger_size)] = pair else {
            unreachable!()
        };
        assert!(
            smaller_size <= larger_size,
            "stack tier {smaller} ({smaller_size}) exceeds {larger} ({larger_size})"
        );
    }

    let source: String = sizes
        .iter()
        .map(|(tier, size)| format!("pub(super) const {tier}: usize = {size};\n"))
        .collect();
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("stack_sizes.rs");
    fs::write(out, source).unwrap();
}

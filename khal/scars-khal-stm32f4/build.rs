use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;

fn main() {
    let out = &PathBuf::from(env::var_os("OUT_DIR").unwrap());

    // Pick the per-chip memory layout. The on-disk name is `memory-<chip>.x`
    // but cortex-m-rt's `link.x` includes `memory.x`, so we copy the
    // selected one under that fixed name into OUT_DIR. `SCARS_MEMORY=ram`
    // selects the chip's layout of an image a debugger loads into RAM,
    // `memory-<chip>-ram.x`.
    let ram = env::var("SCARS_MEMORY").is_ok_and(|memory| memory == "ram");
    let memory_bytes: &[u8] = match (cfg!(feature = "stm32f446"), ram) {
        (true, false) => include_bytes!("memory-f446.x"),
        (true, true) => panic!("the stm32f446 has no RAM image layout"),
        // Default and the existing stm32f429 path.
        (false, false) => include_bytes!("memory-f429.x"),
        (false, true) => include_bytes!("memory-f429-ram.x"),
    };

    // `SCARS_MEMORY=app` leaves `memory.x` to the application, on its
    // own link search path. A layout an earlier run installed would
    // shadow the application's, and is removed.
    if env::var("SCARS_MEMORY").is_ok_and(|memory| memory == "app") {
        let _ = fs::remove_file(out.join("memory.x"));
    } else {
        File::create(out.join("memory.x"))
            .unwrap()
            .write_all(memory_bytes)
            .unwrap();
    }
    // The linker script, which a binary links as `-Tscars-khal.x`.
    fs::write(out.join("scars-khal.x"), include_bytes!("default.lds")).unwrap();
    println!("cargo:rustc-link-search={}", out.display());

    println!("cargo:rerun-if-changed=memory-f429.x");
    println!("cargo:rerun-if-changed=memory-f446.x");
    println!("cargo:rerun-if-changed=memory-f429-ram.x");
    println!("cargo:rerun-if-env-changed=SCARS_MEMORY");
    println!("cargo:rerun-if-env-changed=SCARS_TIMER_FREQ_HZ");
    println!("cargo:rerun-if-changed=default.lds");
    println!("cargo:rerun-if-changed=build.rs");
}

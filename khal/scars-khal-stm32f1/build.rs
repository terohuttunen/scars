use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;

fn main() {
    let out = &PathBuf::from(env::var_os("OUT_DIR").unwrap());

    let memory_bytes: &[u8] = if cfg!(feature = "stm32f103") {
        include_bytes!("memory-f103rb.x")
    } else {
        // Fall back to the F103RB layout if no chip feature is selected;
        // the lib.rs cfg-gate will then produce a clearer error.
        include_bytes!("memory-f103rb.x")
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

    println!("cargo:rerun-if-changed=memory-f103rb.x");
    println!("cargo:rerun-if-changed=default.lds");
    println!("cargo:rerun-if-env-changed=SCARS_TIMER_FREQ_HZ");
    println!("cargo:rerun-if-env-changed=SCARS_MEMORY");
    println!("cargo:rerun-if-changed=build.rs");
}

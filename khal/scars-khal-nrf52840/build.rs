use std::env;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

fn main() {
    let out = &PathBuf::from(env::var_os("OUT_DIR").unwrap());

    // cortex-m-rt's `link.x` includes `memory.x`, so the selected layout
    // is copied under that fixed name into OUT_DIR. `SCARS_MEMORY=ram`
    // selects the layout of an image a debugger loads into RAM,
    // `memory-nrf52840-ram.x`.
    let ram = env::var("SCARS_MEMORY").is_ok_and(|memory| memory == "ram");
    let memory_bytes: &[u8] = if ram {
        include_bytes!("memory-nrf52840-ram.x")
    } else {
        include_bytes!("memory-nrf52840.x")
    };

    File::create(out.join("memory.x"))
        .unwrap()
        .write_all(memory_bytes)
        .unwrap();
    println!("cargo:rustc-link-search={}", out.display());

    println!("cargo:rerun-if-changed=memory-nrf52840.x");
    println!("cargo:rerun-if-changed=memory-nrf52840-ram.x");
    println!("cargo:rerun-if-env-changed=SCARS_MEMORY");
    println!("cargo:rerun-if-env-changed=SCARS_TIMER_FREQ_HZ");
    println!("cargo:rerun-if-changed=default.lds");
    println!("cargo:rerun-if-changed=build.rs");
}

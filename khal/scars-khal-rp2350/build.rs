use std::env;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

/// Memory sizes for the smallest RP2350 board supported by this khal,
/// as linker-script length expressions. A board carrying more overrides
/// them from the `[env]` table in its manifest.
const DEFAULT_FLASH_LENGTH: &str = "4M";
const DEFAULT_RAM_LENGTH: &str = "512K";

fn main() {
    let out = &PathBuf::from(env::var_os("OUT_DIR").unwrap());

    let flash =
        env::var("SCARS_RP2350_FLASH_LENGTH").unwrap_or_else(|_| DEFAULT_FLASH_LENGTH.to_string());
    let ram =
        env::var("SCARS_RP2350_RAM_LENGTH").unwrap_or_else(|_| DEFAULT_RAM_LENGTH.to_string());

    let memory = format!(
        "MEMORY\n\
         {{\n  \
         FLASH (rx) : ORIGIN = 0x10000000, LENGTH = {flash}\n  \
         RAM (rwx)  : ORIGIN = 0x20000000, LENGTH = {ram}\n\
         }}\n"
    );

    File::create(out.join("memory.x"))
        .unwrap()
        .write_all(memory.as_bytes())
        .unwrap();
    println!("cargo:rustc-link-search={}", out.display());

    println!("cargo:rerun-if-env-changed=SCARS_RP2350_FLASH_LENGTH");
    println!("cargo:rerun-if-env-changed=SCARS_RP2350_RAM_LENGTH");
    println!("cargo:rerun-if-env-changed=SCARS_TIMER_FREQ_HZ");
    println!("cargo:rerun-if-changed=default.lds");
    println!("cargo:rerun-if-changed=build.rs");
}

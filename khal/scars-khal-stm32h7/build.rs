use std::env;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

/// Memory layout the khal links against: the 2 MB flash at the Cortex-M
/// boot vector window and the 512 KB AXI SRAM as the sole RAM region.
/// DTCM, SRAM1-4 and the backup SRAM remain for application use. A board
/// whose flash begins with a resident bootloader overrides the flash
/// origin and length from the `[env]` table in its manifest.
const DEFAULT_FLASH_ORIGIN: &str = "0x08000000";
const DEFAULT_FLASH_LENGTH: &str = "2048K";
const RAM_ORIGIN: &str = "0x24000000";
const RAM_LENGTH: &str = "512K";

fn main() {
    let out = &PathBuf::from(env::var_os("OUT_DIR").unwrap());

    let flash_origin =
        env::var("SCARS_STM32H7_FLASH_ORIGIN").unwrap_or_else(|_| DEFAULT_FLASH_ORIGIN.to_string());
    let flash_length =
        env::var("SCARS_STM32H7_FLASH_LENGTH").unwrap_or_else(|_| DEFAULT_FLASH_LENGTH.to_string());

    let memory = format!(
        "MEMORY\n\
         {{\n  \
         FLASH (rx)  : ORIGIN = {flash_origin}, LENGTH = {flash_length}\n  \
         RAM   (rwx) : ORIGIN = {RAM_ORIGIN}, LENGTH = {RAM_LENGTH}\n\
         }}\n"
    );

    File::create(out.join("memory.x"))
        .unwrap()
        .write_all(memory.as_bytes())
        .unwrap();
    println!("cargo:rustc-link-search={}", out.display());

    println!("cargo:rerun-if-env-changed=SCARS_STM32H7_FLASH_ORIGIN");
    println!("cargo:rerun-if-env-changed=SCARS_STM32H7_FLASH_LENGTH");
    println!("cargo:rerun-if-changed=default.lds");
    println!("cargo:rerun-if-changed=build.rs");
}

use std::env;
use std::fs::{self, File};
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

/// The top of the AXI SRAM that holds data, bss and the ISR stack in the
/// layout of an image loaded into RAM; the code takes the AXI SRAM below
/// it.
const RAM_IMAGE_DATA_LENGTH: &str = "64K";

fn main() {
    let out = &PathBuf::from(env::var_os("OUT_DIR").unwrap());

    let flash_origin =
        env::var("SCARS_STM32H7_FLASH_ORIGIN").unwrap_or_else(|_| DEFAULT_FLASH_ORIGIN.to_string());
    let flash_length =
        env::var("SCARS_STM32H7_FLASH_LENGTH").unwrap_or_else(|_| DEFAULT_FLASH_LENGTH.to_string());

    // `SCARS_MEMORY=ram` selects the layout of an image a debugger loads
    // into the AXI SRAM: FLASH, the code, takes its bottom and RAM the top
    // `RAM_IMAGE_DATA_LENGTH`.
    let memory = if env::var("SCARS_MEMORY").is_ok_and(|memory| memory == "ram") {
        let data = RAM_IMAGE_DATA_LENGTH;
        format!(
            "MEMORY\n\
             {{\n  \
             FLASH (rwx) : ORIGIN = {RAM_ORIGIN}, LENGTH = {RAM_LENGTH} - {data}\n  \
             RAM   (rwx) : ORIGIN = {RAM_ORIGIN} + {RAM_LENGTH} - {data}, LENGTH = {data}\n\
             }}\n"
        )
    } else {
        format!(
            "MEMORY\n\
             {{\n  \
             FLASH (rx)  : ORIGIN = {flash_origin}, LENGTH = {flash_length}\n  \
             RAM   (rwx) : ORIGIN = {RAM_ORIGIN}, LENGTH = {RAM_LENGTH}\n\
             }}\n"
        )
    };

    // `SCARS_MEMORY=app` leaves `memory.x` to the application, on its
    // own link search path. A layout an earlier run installed would
    // shadow the application's, and is removed.
    if env::var("SCARS_MEMORY").is_ok_and(|memory| memory == "app") {
        let _ = fs::remove_file(out.join("memory.x"));
    } else {
        File::create(out.join("memory.x"))
            .unwrap()
            .write_all(memory.as_bytes())
            .unwrap();
    }
    // The linker script, which a binary links as `-Tscars-khal.x`.
    fs::write(out.join("scars-khal.x"), include_bytes!("default.lds")).unwrap();
    println!("cargo:rustc-link-search={}", out.display());

    println!("cargo:rerun-if-env-changed=SCARS_STM32H7_FLASH_ORIGIN");
    println!("cargo:rerun-if-env-changed=SCARS_STM32H7_FLASH_LENGTH");
    println!("cargo:rerun-if-env-changed=SCARS_MEMORY");
    println!("cargo:rerun-if-env-changed=SCARS_TIMER_FREQ_HZ");
    println!("cargo:rerun-if-changed=default.lds");
    println!("cargo:rerun-if-changed=build.rs");
}

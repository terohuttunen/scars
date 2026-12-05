use std::env;
use std::fs::{self, File};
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
    // Each core's main stack size, which `default.lds` includes. A
    // `--defsym` of either symbol in the rustflags overrides it.
    let isr_stack_size = isr_stack_size().unwrap_or(1024);
    fs::write(
        out.join("scars-isr-stack.x"),
        format!(
            "PROVIDE(_core0_isr_stack_size = {isr_stack_size});\n\
             PROVIDE(_core1_isr_stack_size = {isr_stack_size});\n"
        ),
    )
    .unwrap();
    println!("cargo:rustc-link-search={}", out.display());

    println!("cargo:rerun-if-env-changed=SCARS_RP2350_FLASH_LENGTH");
    println!("cargo:rerun-if-env-changed=SCARS_RP2350_RAM_LENGTH");
    println!("cargo:rerun-if-env-changed=SCARS_TIMER_FREQ_HZ");
    println!("cargo:rerun-if-changed=default.lds");
    println!("cargo:rerun-if-env-changed=SCARS_MEMORY");
    println!("cargo:rerun-if-changed=build.rs");
}

/// `SCARS_ISR_STACK_SIZE` in the build environment, rounded up to a
/// multiple of 16 bytes; `None` when the environment does not set it.
/// Panics on a value that is not a positive decimal number.
fn isr_stack_size() -> Option<u32> {
    println!("cargo:rerun-if-env-changed=SCARS_ISR_STACK_SIZE");
    let size = env::var("SCARS_ISR_STACK_SIZE").ok()?;
    match size.parse::<u32>() {
        Ok(bytes) if bytes > 0 => Some(bytes.next_multiple_of(16)),
        _ => panic!("SCARS_ISR_STACK_SIZE is not a positive number of bytes: {size:?}"),
    }
}

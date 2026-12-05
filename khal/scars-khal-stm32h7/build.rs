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
    // The main stack's low end, which `default.lds` includes:
    // `SCARS_ISR_STACK_SIZE` bytes below `_stack_start`. Unset,
    // cortex-m-rt's `_stack_end`, the end of `.uninit`.
    let isr_stack = match isr_stack_size() {
        Some(size) => format!(
            "_stack_end = _stack_start - {size};\n\
             ASSERT(_stack_end >= __euninit || _stack_start <= __sdata, \"\n\
             ERROR(scars-khal-stm32h7): the main stack of SCARS_ISR_STACK_SIZE = {size} bytes\n\
             overlaps .bss, .data or .uninit.\");\n"
        ),
        None => String::new(),
    };
    fs::write(out.join("scars-isr-stack.x"), isr_stack).unwrap();
    println!("cargo:rustc-link-search={}", out.display());

    println!("cargo:rerun-if-env-changed=SCARS_STM32H7_FLASH_ORIGIN");
    println!("cargo:rerun-if-env-changed=SCARS_STM32H7_FLASH_LENGTH");
    println!("cargo:rerun-if-env-changed=SCARS_MEMORY");
    println!("cargo:rerun-if-env-changed=SCARS_TIMER_FREQ_HZ");
    println!("cargo:rerun-if-changed=default.lds");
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

use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;

fn main() {
    let out = &PathBuf::from(env::var_os("OUT_DIR").unwrap());

    // STM32F051R8 is the only F0 variant the F0Discovery board carries;
    // additional memory maps go behind chip features the same way
    // memory-f446.x sits next to memory-f429.x in the F4 KHAL.
    let memory_bytes: &[u8] = include_bytes!("memory-f051r8.x");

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
    // The main stack's low end, which `default.lds` includes:
    // `SCARS_ISR_STACK_SIZE` bytes below `_stack_start`. Unset,
    // cortex-m-rt's `_stack_end`, the end of `.uninit`.
    let isr_stack = match isr_stack_size() {
        Some(size) => format!(
            "_stack_end = _stack_start - {size};\n\
             ASSERT(_stack_end >= __euninit, \"\n\
             ERROR(scars-khal-stm32f0): the main stack of SCARS_ISR_STACK_SIZE = {size} bytes\n\
             overlaps .bss, .data or .uninit.\");\n"
        ),
        None => String::new(),
    };
    fs::write(out.join("scars-isr-stack.x"), isr_stack).unwrap();
    println!("cargo:rustc-link-search={}", out.display());

    println!("cargo:rerun-if-changed=memory-f051r8.x");
    println!("cargo:rerun-if-changed=default.lds");
    println!("cargo:rerun-if-env-changed=SCARS_TIMER_FREQ_HZ");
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

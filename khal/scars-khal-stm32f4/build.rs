use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;

/// The main stack's size in bytes, above its guard, without
/// `SCARS_ISR_STACK_SIZE`.
const DEFAULT_ISR_STACK_SIZE: u32 = 4096;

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
    // The main stack's low end, `_stack_end`: the base of the main stack's
    // MPU guard, its lowest 256 bytes (`MAIN_STACK_GUARD_SIZE` of
    // `scars-arch-cortex-m`), aligned to their size. A `memory.x` that
    // sets `_stack_end` places it. Otherwise the `PROVIDE` of
    // `scars-isr-stack.x`, which `default.lds` includes ahead of
    // cortex-m-rt's `link.x` and its `PROVIDE`, places the guard below
    // `SCARS_ISR_STACK_SIZE` bytes under `_stack_start`, or unset
    // `DEFAULT_ISR_STACK_SIZE`. The linker checks each `ASSERT` against the
    // values its place in the script sees: `default.lds` includes
    // `scars-isr-stack-check.x` behind `link.x`, which includes
    // `memory.x`. A main stack that overlaps the statics fails the link
    // with the linker's report of a region overflow, `will not fit in
    // region`.
    let size = isr_stack_size();
    let low = format!(
        "(_stack_start - {} - 256) & ~255",
        size.unwrap_or(DEFAULT_ISR_STACK_SIZE)
    );
    let (stack, size_check) = match size {
        Some(size) => (
            format!("SCARS_ISR_STACK_SIZE = {size} bytes"),
            format!(
                "ASSERT(_stack_end == ({low}), \"\n\
                 ERROR(scars-khal-stm32f4): memory.x sets _stack_end, which SCARS_ISR_STACK_SIZE = {size} places.\");\n"
            ),
        ),
        None => (
            format!("{DEFAULT_ISR_STACK_SIZE} bytes, the size without SCARS_ISR_STACK_SIZE"),
            String::new(),
        ),
    };
    fs::write(
        out.join("scars-isr-stack.x"),
        format!("PROVIDE(_stack_end = {low});\n"),
    )
    .unwrap();
    let check = format!(
        "{size_check}\
         ASSERT(_stack_end % 256 == 0, \"\n\
         ERROR(scars-khal-stm32f4): _stack_end, the base of the main stack's guard, is not a multiple of 256.\");\n\
         ASSERT(_stack_end + 256 < _stack_start, \"\n\
         ERROR(scars-khal-stm32f4): the main stack's guard leaves the main stack no room.\");\n\
         ASSERT(_stack_end >= __euninit || _stack_start <= __sdata, \"\n\
         ERROR(scars-khal-stm32f4): the main stack of {stack} and its guard will not fit in region RAM above .bss, .data and .uninit.\");\n"
    );
    fs::write(out.join("scars-isr-stack-check.x"), check).unwrap();
    println!("cargo:rustc-link-search={}", out.display());

    println!("cargo:rerun-if-changed=memory-f429.x");
    println!("cargo:rerun-if-changed=memory-f446.x");
    println!("cargo:rerun-if-changed=memory-f429-ram.x");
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

#[unsafe(no_mangle)]
pub extern "C" fn abort() -> ! {
    #[cfg(all(test, not(any(feature = "khal-sim", feature = "khal-test"))))]
    semihosting::process::exit(1);
    #[cfg(any(not(test), feature = "khal-sim", feature = "khal-test"))]
    crate::kernel::hal::exit(1)
}

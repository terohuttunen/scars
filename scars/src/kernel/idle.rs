use crate::Stack;
use crate::kernel::hal::{CoreId, DEFAULT_IDLE_THREAD_STACK_SIZE};
use crate::priority::Priority;
#[cfg(all(test, feature = "multithreading", not(feature = "khal-test")))]
use crate::task::ThreadExecutor;
use crate::thread::{RawThread, Thread, ThreadFn};

const IDLE_THREAD_NAME: &'static str = "[idle]";
const IDLE_THREAD_PRIO: Priority = Priority::Thread(0);

#[cfg(all(test, feature = "multithreading", not(feature = "khal-test")))]
const TEST_THREAD_PRIO: Priority = Priority::Thread(1);

/// The size in bytes of each core's idle thread stack, which `init` and
/// the idle hook run on: `SCARS_IDLE_STACK_SIZE` in the build environment,
/// or the khal's `DEFAULT_IDLE_THREAD_STACK_SIZE`. A value that is not a
/// decimal number, or a size that does not hold `Stack`'s canary and the
/// khal's `MIN_STACK_SIZE`, fails to compile.
const IDLE_THREAD_STACK_SIZE: usize = match option_env!("SCARS_IDLE_STACK_SIZE") {
    Some(size) => match usize::from_str_radix(size, 10) {
        Ok(size) => size,
        Err(_) => panic!("SCARS_IDLE_STACK_SIZE is not a number of bytes"),
    },
    None => DEFAULT_IDLE_THREAD_STACK_SIZE,
};

mod internal {
    #[allow(dead_code)]
    unsafe extern "Rust" {
        /// Runs the hook of the core with the given index, defined by the
        /// khal's `scars_khal::idle_thread_hooks!`.
        #[link_name = "_scars_idle_thread_hook"]
        pub(super) unsafe fn idle_thread_hook(core: u8);
    }
}

unsafe extern "Rust" {
    #[cfg(not(test))]
    unsafe fn _scars_app_init();
}

/// Run the idle thread hook of `core`, the calling core: the
/// application's `#[scars::idle_thread_hook]` for that core, or the
/// khal's `on_idle`.
#[allow(unused)]
#[inline(always)]
fn idle_thread_hook(core: CoreId) {
    // SAFETY: `core` is the calling core, which the khal's list covers.
    unsafe { internal::idle_thread_hook(core.as_u8()) }
}

type IdleFn = impl ThreadFn;

#[define_opaque(IdleFn)]
pub(crate) fn init_idle_thread(core: CoreId) -> &'static RawThread {
    use crate::kernel::hal::NUM_CORES;

    crate::println!("Init idle thread for core {}", core.as_u8());

    static IDLE_STACKS: [Stack<IDLE_THREAD_STACK_SIZE>; NUM_CORES] =
        [const { Stack::new() }; NUM_CORES];
    static IDLE_THREADS: [Thread<IDLE_THREAD_PRIO, IdleFn>; NUM_CORES] =
        [const { Thread::new_unchecked(IDLE_THREAD_NAME) }; NUM_CORES];

    let idle_static: &'static Thread<IDLE_THREAD_PRIO, IdleFn> = &IDLE_THREADS[core.as_usize()];
    let idle_stack = IDLE_STACKS[core.as_usize()].init();
    idle_static
        .init(idle_stack)
        .attach_running(core, move || idle(core))
}

/// The idle thread of `core`.
fn idle(core: CoreId) -> ! {
    // Application init runs exactly once, on core CoreId::DEFAULT. Secondary cores
    // pick up threads bound to them after core CoreId::DEFAULT finishes init.
    if core == CoreId::DEFAULT {
        #[cfg(not(test))]
        unsafe {
            _scars_app_init();
        }

        // With multithreading the test body runs in its own thread (so it
        // can exercise blocking APIs); otherwise it runs directly in idle
        // context. The synchronous test harness cannot run a spawned
        // thread's body, so it always runs the test body in idle context
        // and drives the kernel through its entry points instead.
        #[cfg(all(test, feature = "multithreading", not(feature = "khal-test")))]
        {
            static THREAD_STACK: crate::Stack<{ scars_test::stack::SMALL }> = Stack::new();
            static TEST_THREAD: crate::Thread<TEST_THREAD_PRIO, fn() -> !> = Thread::new("test");

            TEST_THREAD.init(THREAD_STACK.init()).attach(test).start();
        }

        #[cfg(all(test, any(not(feature = "multithreading"), feature = "khal-test")))]
        {
            crate::test_main();
            scars_test::test_succeed();
        }
    }

    loop {
        idle_thread_hook(core);
    }
}

/// The test thread's body: claims the thread executor, which
/// `LocalExecutor` resolves in the tests, and runs the tests.
#[cfg(all(test, feature = "multithreading", not(feature = "khal-test")))]
fn test() -> ! {
    static THREAD_EXECUTOR: ThreadExecutor = ThreadExecutor::new();
    let _ = THREAD_EXECUTOR.init().build();
    crate::test_main();
    scars_test::test_succeed();
}

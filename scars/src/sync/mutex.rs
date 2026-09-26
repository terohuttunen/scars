use crate::kernel::Priority;
use crate::kernel::hal::CoreId;
#[cfg(feature = "priority-inheritance")]
use crate::sync::InheritanceLock;
use crate::sync::guarded::{Guard, Guarded};
use crate::sync::{CeilingLock, InterruptLock};

#[cfg(feature = "priority-inheritance")]
pub type Mutex<T, const CORE: CoreId = { CoreId::DEFAULT }> = Guarded<T, InheritanceLock<CORE>>;
pub type CeilingMutex<T, const CEILING: Priority, const CORE: CoreId = { CoreId::DEFAULT }> =
    Guarded<T, CeilingLock<CEILING, CORE>>;
pub type InterruptMutex<T, const CORE: CoreId = { CoreId::DEFAULT }> =
    Guarded<T, InterruptLock<CORE>>;

pub type MutexGuard<'a, T, L> = Guard<'a, T, L>;

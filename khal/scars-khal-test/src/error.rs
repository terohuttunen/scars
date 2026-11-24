use scars_fault::*;

#[repr(u8)]
#[derive(PartialEq, Eq, Copy, Clone, Fault)]
#[fault(domain = domain::TEST_HARNESS)]
pub enum TestErrorKind {
    #[fault("Unknown error")]
    Unknown = 255,
}

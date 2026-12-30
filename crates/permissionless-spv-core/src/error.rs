use core::result;

pub type Result<T> = result::Result<T, Error>;

/// The values are used as the exit codes of the type script, so they start from `0x40`.
#[repr(i8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    // 0x40 ~ 0x4f: Malformed data.
    DataIsMalformed = 0x40,
    RoleIsIncorrect,
    NetworkIsUnknown,
    CheckpointIsInvalid,

    // 0x50 ~ 0x5f: Invalid headers.
    HeadersAreMissing = 0x50,
    HeadersAreMalformed,
    HeaderPrevHashIsIncorrect,
    HeaderBitsIsIncorrect,
    HeaderPowIsInvalid,
    HeaderTimeIsTooOld,
    HeaderTimeIsWarped,

    // 0x60 ~ 0x6f: Invalid proofs.
    ProofIsMalformed = 0x60,
    HistoryRootNotMatched,
    ForkHeightIsOutOfRange,
    ForkNotFound,
    ChainworkIsNotGreater,
    GenerationNotMatched,

    // This should never happen.
    Overflow = 0x70,
}

use core::result;

use ckb_std::error::SysError;

pub type Result<T> = result::Result<T, Error>;

#[repr(i8)]
pub enum Error {
    // 0x01 ~ 0x0f: Errors from SDK, or other system errors.
    IndexOutOfBound = 0x01,
    ItemMissing,
    LengthNotEnough,
    Encoding,
    Unknown,

    // 0x10 ~ 0x1f: Errors about the script itself.
    ArgsIsMalformed = 0x10,
    ShouldBeLock,
    ShouldNotUseTypeHash,

    // 0x20 ~ 0x2f: Errors about inputs.
    InputIsNotStateCell = 0x20,
    InputRoleDuplicated,

    // 0x30 ~ 0x3f: Errors about outputs.
    OutputNotFound = 0x30,
    OutputUnexpected,
    OutputLockChanged,
    OutputCapacityChanged,
    OutputIsNotStateCell,

    // 0x40 ~ 0x4f: Errors about cell data.
    RoleIsMissing = 0x40,
}

impl From<SysError> for Error {
    fn from(err: SysError) -> Self {
        use SysError::*;
        match err {
            IndexOutOfBound => Self::IndexOutOfBound,
            ItemMissing => Self::ItemMissing,
            LengthNotEnough(_) => Self::LengthNotEnough,
            Encoding => Self::Encoding,
            Unknown(_) => Self::Unknown,
        }
    }
}

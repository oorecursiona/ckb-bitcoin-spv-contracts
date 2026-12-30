use core::result;

use ckb_std::error::SysError;
use permissionless_spv_core::Error as CoreError;

pub type Result<T> = result::Result<T, Error>;

#[repr(i8)]
pub enum InternalError {
    // 0x01 ~ 0x0f: Errors from SDK, or other system errors.
    IndexOutOfBound = 0x01,
    ItemMissing,
    LengthNotEnough,
    Encoding,
    Unknown,

    // 0x10 ~ 0x1f: Errors which are common to all operations.
    ShouldNotUseTypeHash = 0x10,
    ModeIsUnknown,
    OperationIsUnknown,
    CellDuplicated,
    WitnessIsMissing,
    RulesNotMatched,
    WitnessIsMalformed,
    ShouldBeType,

    // 0x20 ~ 0x2f: Errors about the head cell and the guard cell.
    UidIsIncorrect = 0x20,
    LockHashTypeIsIncorrect,
    LockIsIncorrect,
    LockChanged,
    CapacityChanged,
    HeadIsIncorrect,
    GuardIsIncorrect,
    SinceIsIncorrect,

    // 0x30 ~ 0x3f: Errors about snapshot cells.
    SnapshotHeadNotFound = 0x30,
    SnapshotIsIncorrect,
    SnapshotSinceIsIncorrect,
}

pub enum Error {
    // 0x01 ~ 0x3f.
    Internal(InternalError),
    // 0x40 ~ 0x7f.
    Core(CoreError),
}

impl From<SysError> for Error {
    fn from(err: SysError) -> Self {
        let err = match err {
            SysError::IndexOutOfBound => InternalError::IndexOutOfBound,
            SysError::ItemMissing => InternalError::ItemMissing,
            SysError::LengthNotEnough(_) => InternalError::LengthNotEnough,
            SysError::Encoding => InternalError::Encoding,
            SysError::Unknown(_) => InternalError::Unknown,
        };
        Self::Internal(err)
    }
}

impl From<InternalError> for Error {
    fn from(err: InternalError) -> Self {
        Self::Internal(err)
    }
}

impl From<CoreError> for Error {
    fn from(err: CoreError) -> Self {
        Self::Core(err)
    }
}

impl From<Error> for i8 {
    fn from(err: Error) -> Self {
        match err {
            Error::Internal(err) => err as i8,
            Error::Core(err) => err as i8,
        }
    }
}

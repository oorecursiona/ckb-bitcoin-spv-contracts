use ckb_std::{ckb_constants::Source, ckb_types::core::ScriptHashType, debug, high_level as hl};
use permissionless_spv_core::{SpvTypeArgs, MODE_SNAPSHOT, MODE_STATE};

use crate::{
    error::{InternalError, Result},
    snapshot, state,
};

pub fn main() -> Result<()> {
    debug!("{} Starting ...", module_path!());

    let script = hl::load_script()?;
    // The code has to be referenced by its data hash, so it can't be replaced.
    if script.hash_type() == ScriptHashType::Type.into() {
        return Err(InternalError::ShouldNotUseTypeHash.into());
    }
    check_used_as_type()?;
    let args = SpvTypeArgs::from_slice(&script.args().raw_data())?;
    match args.mode {
        MODE_STATE => state::main(&args)?,
        MODE_SNAPSHOT => snapshot::main(&script, args)?,
        _ => return Err(InternalError::ModeIsUnknown.into()),
    }

    debug!("{} DONE.", module_path!());

    Ok(())
}

/// Otherwise, cells which use this script as their lock by mistake could be unlocked by anyone, in
/// the same way as snapshots are destroyed.
///
/// All inputs have to be checked, since the first one could use this script as both. If there is no
/// input in the group, it can't be a lock.
fn check_used_as_type() -> Result<()> {
    let script_hash = hl::load_script_hash()?;
    if hl::QueryIter::new(hl::load_cell_type_hash, Source::GroupInput)
        .all(|type_hash| type_hash == Some(script_hash))
    {
        Ok(())
    } else {
        Err(InternalError::ShouldBeType.into())
    }
}

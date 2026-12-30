use alloc::vec::Vec;

use ckb_std::{
    ckb_constants::Source, ckb_types::core::ScriptHashType, debug, error::SysError,
    high_level as hl, syscalls,
};

use crate::error::{Error, Result};

/// A consumed state cell which has to be recreated in the outputs.
struct StateCell {
    role: u8,
    capacity: u64,
}

pub fn main() -> Result<()> {
    debug!("{} Starting ...", module_path!());

    let script_hash = hl::load_script_hash()?;
    let state_id = load_state_id()?;

    // Outputs are matched to inputs one by one, whatever is left was not recreated.
    let mut unmatched = load_consumed_cells(&state_id)?;

    // `Source::GroupOutput` can't be used here, since it's always empty for lock scripts.
    for (index, lock_hash) in
        hl::QueryIter::new(hl::load_cell_lock_hash, Source::Output).enumerate()
    {
        let is_current_lock = lock_hash == script_hash;
        if hl::load_cell_type_hash(index, Source::Output)? != Some(state_id) {
            if is_current_lock {
                // Such a cell could never be unlocked.
                return Err(Error::OutputIsNotStateCell);
            }
            continue;
        }
        let role = load_role(index, Source::Output)?;
        debug!("found state cell: outputs[{index}], role: {role}");

        let position = unmatched
            .iter()
            .position(|cell| cell.role == role)
            .ok_or(Error::OutputUnexpected)?;
        let consumed = unmatched.swap_remove(position);

        // The type script is the same since its hash is the state id.
        if !is_current_lock {
            return Err(Error::OutputLockChanged);
        }
        if hl::load_cell_capacity(index, Source::Output)? != consumed.capacity {
            return Err(Error::OutputCapacityChanged);
        }
    }

    if !unmatched.is_empty() {
        return Err(Error::OutputNotFound);
    }

    debug!("{} DONE.", module_path!());

    Ok(())
}

/// Loads the only field of the script args: the type script hash of the state cells.
///
/// Also checks that the code is referenced by its data hash, so it can't be replaced.
fn load_state_id() -> Result<[u8; 32]> {
    let script = hl::load_script()?;
    if script.hash_type() == ScriptHashType::Type.into() {
        return Err(Error::ShouldNotUseTypeHash);
    }
    let args = script.args().raw_data();
    args.as_ref().try_into().map_err(|_| Error::ArgsIsMalformed)
}

/// Loads all input cells which use the current lock.
fn load_consumed_cells(state_id: &[u8; 32]) -> Result<Vec<StateCell>> {
    let mut cells = Vec::<StateCell>::new();
    for (index, type_hash) in
        hl::QueryIter::new(hl::load_cell_type_hash, Source::GroupInput).enumerate()
    {
        if type_hash.as_ref() != Some(state_id) {
            return Err(Error::InputIsNotStateCell);
        }
        let role = load_role(index, Source::GroupInput)?;
        if cells.iter().any(|cell| cell.role == role) {
            return Err(Error::InputRoleDuplicated);
        }
        let capacity = hl::load_cell_capacity(index, Source::GroupInput)?;
        debug!("found state cell: group inputs[{index}], role: {role}, capacity: {capacity}");
        cells.push(StateCell { role, capacity });
    }
    // A lock script always has at least one input in its group.
    if cells.is_empty() {
        return Err(Error::ShouldBeLock);
    }
    Ok(cells)
}

/// Loads the role, which is the first byte of the data of a state cell.
///
/// The head cell and the guard cell share the same type script, so the role is the only way to
/// tell them apart. Its value is checked by the type script; here it only has to be unchanged.
fn load_role(index: usize, source: Source) -> Result<u8> {
    let mut role = [0u8; 1];
    match syscalls::load_cell_data(&mut role, 0, index, source) {
        Ok(0) => Err(Error::RoleIsMissing),
        // The data is longer than the buffer, and the buffer has been filled.
        Ok(_) | Err(SysError::LengthNotEnough(_)) => Ok(role[0]),
        Err(err) => Err(err.into()),
    }
}

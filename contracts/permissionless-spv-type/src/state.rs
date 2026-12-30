//! The head cell and the guard cell.

use ckb_hash::new_blake2b;
use ckb_std::{
    ckb_constants::Source,
    ckb_types::{
        core::ScriptHashType,
        packed::Script,
        prelude::{Builder, Entity, Pack},
    },
    debug, high_level as hl,
};
use permissionless_spv_core::{
    append, create, switch, Error as CoreError, Guard, Hash, Head, Rules, SpvTypeArgs, Transition,
    ROLE_GUARD, ROLE_HEAD,
};

use crate::{
    error::{InternalError, Result},
    utilities::{count_cells, load_rules, load_witness},
};

/// Bitcoin accepts blocks whose time is at most 2 hours later than the current time.
const MAX_FUTURE_BLOCK_TIME: u32 = 2 * 60 * 60;
/// The flags of an absolute timestamp, see RFC 17.
const SINCE_ABSOLUTE_TIMESTAMP: u64 = 0x4000_0000_0000_0000;

/// The index is in the script group.
struct Cell<T> {
    index: usize,
    data: T,
}

#[derive(Default)]
struct Cells {
    head: Option<Cell<Head>>,
    guard: Option<Cell<Guard>>,
}

impl Cells {
    fn load(source: Source) -> Result<Self> {
        let mut cells = Self::default();
        for index in 0..count_cells(source) {
            let data = hl::load_cell_data(index, source)?;
            let is_duplicated = match data.first().copied() {
                Some(ROLE_HEAD) => {
                    let data = Head::from_slice(&data)?;
                    cells.head.replace(Cell { index, data }).is_some()
                }
                Some(ROLE_GUARD) => {
                    let data = Guard::from_slice(&data)?;
                    cells.guard.replace(Cell { index, data }).is_some()
                }
                _ => return Err(CoreError::RoleIsIncorrect.into()),
            };
            if is_duplicated {
                return Err(InternalError::CellDuplicated.into());
            }
        }
        Ok(cells)
    }
}

pub(crate) fn main(args: &SpvTypeArgs) -> Result<()> {
    let inputs = Cells::load(Source::GroupInput)?;
    let outputs = Cells::load(Source::GroupOutput)?;

    match (inputs.head, inputs.guard, outputs.head, outputs.guard) {
        (None, None, Some(head), Some(guard)) => {
            debug!("create an instance");
            let rules = load_rules(Source::GroupOutput, &args.rules_hash)?;
            check_uid(&args.uid)?;
            check_locks(&rules)?;
            let (expected_head, expected_guard) = create(&rules)?;
            check_head(&head, &expected_head)?;
            check_guard(&guard, &expected_guard)
        }
        (Some(old_head), None, Some(new_head), None) => {
            debug!("append headers");
            let (rules, proof) = load_witness(Source::GroupInput, &args.rules_hash)?;
            check_unchanged(&old_head, &new_head)?;
            let transition = append(&rules, &old_head.data, &proof)?;
            check_transition(&old_head, &new_head, &transition)
        }
        (Some(old_head), Some(old_guard), Some(new_head), Some(new_guard)) => {
            debug!("switch to another chain");
            let (rules, proof) = load_witness(Source::GroupInput, &args.rules_hash)?;
            check_unchanged(&old_head, &new_head)?;
            check_unchanged(&old_guard, &new_guard)?;
            let (transition, expected_guard) =
                switch(&rules, &old_head.data, &old_guard.data, &proof)?;
            check_transition(&old_head, &new_head, &transition)?;
            check_guard(&new_guard, &expected_guard)
        }
        _ => Err(InternalError::OperationIsUnknown.into()),
    }
}

/// The uid is calculated in the same way as the type id, see RFC 22.
fn check_uid(uid: &Hash) -> Result<()> {
    let script_hash = hl::load_script_hash()?;
    let first_output_index = hl::QueryIter::new(hl::load_cell_type_hash, Source::Output)
        .position(|type_hash| type_hash == Some(script_hash))
        .ok_or(InternalError::OperationIsUnknown)?;
    let first_input = hl::load_input(0, Source::Input)?;

    let mut hasher = new_blake2b();
    hasher.update(first_input.as_slice());
    hasher.update(&(first_output_index as u64).to_le_bytes());
    let mut expected = [0; 32];
    hasher.finalize(&mut expected);
    if *uid == expected {
        Ok(())
    } else {
        Err(InternalError::UidIsIncorrect.into())
    }
}

/// Both cells have to use the permissionless lock, whose args is the current script hash.
fn check_locks(rules: &Rules) -> Result<()> {
    // The code of the lock can't be replaced, and it can't run in the first version of CKB-VM.
    let hash_type = [ScriptHashType::Data1, ScriptHashType::Data2]
        .into_iter()
        .find(|hash_type| *hash_type as u8 == rules.lock_hash_type)
        .ok_or(InternalError::LockHashTypeIsIncorrect)?;
    let script_hash = hl::load_script_hash()?;
    let expected = Script::new_builder()
        .code_hash(rules.lock_code_hash.pack())
        .hash_type(hash_type.into())
        .args(script_hash[..].pack())
        .build();
    for lock in hl::QueryIter::new(hl::load_cell_lock, Source::GroupOutput) {
        if lock.as_slice() != expected.as_slice() {
            return Err(InternalError::LockIsIncorrect.into());
        }
    }
    Ok(())
}

/// Only the data of a cell can be changed. The type is the same since they are in the same group.
fn check_unchanged<T>(old: &Cell<T>, new: &Cell<T>) -> Result<()> {
    if hl::load_cell_lock_hash(old.index, Source::GroupInput)?
        != hl::load_cell_lock_hash(new.index, Source::GroupOutput)?
    {
        return Err(InternalError::LockChanged.into());
    }
    if hl::load_cell_capacity(old.index, Source::GroupInput)?
        != hl::load_cell_capacity(new.index, Source::GroupOutput)?
    {
        return Err(InternalError::CapacityChanged.into());
    }
    Ok(())
}

fn check_transition(old: &Cell<Head>, new: &Cell<Head>, transition: &Transition) -> Result<()> {
    check_head(new, &transition.head)?;
    // The current time is unknown, so let CKB check that it has reached this time.
    let timestamp = transition.max_time.saturating_sub(MAX_FUTURE_BLOCK_TIME);
    let expected = SINCE_ABSOLUTE_TIMESTAMP | u64::from(timestamp);
    if hl::load_input_since(old.index, Source::GroupInput)? != expected {
        return Err(InternalError::SinceIsIncorrect.into());
    }
    Ok(())
}

fn check_head(cell: &Cell<Head>, expected: &Head) -> Result<()> {
    if cell.data == *expected {
        Ok(())
    } else {
        Err(InternalError::HeadIsIncorrect.into())
    }
}

fn check_guard(cell: &Cell<Guard>, expected: &Guard) -> Result<()> {
    if cell.data == *expected {
        Ok(())
    } else {
        Err(InternalError::GuardIsIncorrect.into())
    }
}

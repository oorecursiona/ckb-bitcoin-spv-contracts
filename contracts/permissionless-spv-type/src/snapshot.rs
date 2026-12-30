//! Snapshot cells.

use ckb_hash::blake2b_256;
use ckb_std::{
    ckb_constants::Source,
    ckb_types::{
        packed::Script,
        prelude::{Builder, Entity, Pack},
    },
    debug, high_level as hl,
};
use permissionless_spv_core::{Hash, Head, Snapshot, SpvTypeArgs, MODE_STATE, ROLE_HEAD};

use crate::{
    error::{InternalError, Result},
    utilities::{count_cells, load_role, load_rules},
};

/// The flags of a relative block number, see RFC 17.
const SINCE_RELATIVE_BLOCKS: u64 = 0x8000_0000_0000_0000;
const SINCE_VALUE_MASK: u64 = 0x00ff_ffff_ffff_ffff;

pub(crate) fn main(script: &Script, args: SpvTypeArgs) -> Result<()> {
    match (
        count_cells(Source::GroupInput),
        count_cells(Source::GroupOutput),
    ) {
        (0, 1) => {
            debug!("create a snapshot");
            check_created(script, args)
        }
        (_, 0) => {
            debug!("destroy snapshots");
            check_destroyed(&args)
        }
        _ => Err(InternalError::OperationIsUnknown.into()),
    }
}

/// The snapshot has to be the same as the head.
fn check_created(script: &Script, args: SpvTypeArgs) -> Result<()> {
    // The head cell uses the same script, only the mode is different.
    let state_args = SpvTypeArgs {
        mode: MODE_STATE,
        ..args
    };
    let state_id = blake2b_256(
        script
            .clone()
            .as_builder()
            .args(state_args.to_bytes()[..].pack())
            .build()
            .as_slice(),
    );
    // If the head is updated in this transaction, the old one in the cell deps is outdated.
    let head = match find_head(&state_id, Source::Output)? {
        Some(head) => head,
        None => {
            find_head(&state_id, Source::CellDep)?.ok_or(InternalError::SnapshotHeadNotFound)?
        }
    };
    let snapshot = Snapshot::from_slice(&hl::load_cell_data(0, Source::GroupOutput)?)?;
    if snapshot != head.snapshot() {
        return Err(InternalError::SnapshotIsIncorrect.into());
    }
    Ok(())
}

fn find_head(state_id: &Hash, source: Source) -> Result<Option<Head>> {
    for (index, type_hash) in hl::QueryIter::new(hl::load_cell_type_hash, source).enumerate() {
        if type_hash.as_ref() == Some(state_id) && load_role(index, source)? == Some(ROLE_HEAD) {
            let data = hl::load_cell_data(index, source)?;
            return Ok(Some(Head::from_slice(&data)?));
        }
    }
    Ok(None)
}

/// The owner is checked by the lock, so only the retention is checked here.
fn check_destroyed(args: &SpvTypeArgs) -> Result<()> {
    let rules = load_rules(Source::GroupInput, &args.rules_hash)?;
    for since in hl::QueryIter::new(hl::load_input_since, Source::GroupInput) {
        if since & !SINCE_VALUE_MASK != SINCE_RELATIVE_BLOCKS
            || since & SINCE_VALUE_MASK < u64::from(rules.snapshot_retention)
        {
            return Err(InternalError::SnapshotSinceIsIncorrect.into());
        }
    }
    Ok(())
}

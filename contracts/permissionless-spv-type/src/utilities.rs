use ckb_std::{
    ckb_constants::Source, ckb_types::bytes::Bytes, error::SysError, high_level as hl, syscalls,
};
use permissionless_spv_core::{Hash, Rules};

use crate::error::{InternalError, Result};

pub(crate) fn count_cells(source: Source) -> usize {
    hl::QueryIter::new(hl::load_cell_capacity, source).count()
}

/// Loads the first byte of the data, returns `None` if the data is empty.
pub(crate) fn load_role(index: usize, source: Source) -> Result<Option<u8>> {
    let mut role = [0u8; 1];
    match syscalls::load_cell_data(&mut role, 0, index, source) {
        Ok(0) => Ok(None),
        // The data is longer than the buffer, and the buffer has been filled.
        Ok(_) | Err(SysError::LengthNotEnough(_)) => Ok(Some(role[0])),
        Err(err) => Err(err.into()),
    }
}

/// Loads the rules, there is no proof after it.
pub(crate) fn load_rules(source: Source, rules_hash: &Hash) -> Result<Rules> {
    let (rules, proof) = load_witness(source, rules_hash)?;
    if proof.is_empty() {
        Ok(rules)
    } else {
        Err(InternalError::WitnessIsMalformed.into())
    }
}

/// Loads the rules and the proof after it from the witness.
///
/// They are in `input_type` of the first input cell of the current script, or in `output_type` of
/// the first output cell if there is no input cell.
pub(crate) fn load_witness(source: Source, rules_hash: &Hash) -> Result<(Rules, Bytes)> {
    let witness_args = hl::load_witness_args(0, source)?;
    let field = if source == Source::GroupInput {
        witness_args.input_type()
    } else {
        witness_args.output_type()
    };
    let witness = field
        .to_opt()
        .ok_or(InternalError::WitnessIsMissing)?
        .raw_data();
    if witness.len() < Rules::SIZE {
        return Err(InternalError::WitnessIsMissing.into());
    }
    let rules = Rules::from_slice(&witness[..Rules::SIZE])?;
    if rules.hash() != *rules_hash {
        return Err(InternalError::RulesNotMatched.into());
    }
    Ok((rules, witness.slice(Rules::SIZE..)))
}

use ckb_testtool::ckb_types::{core::ScriptHashType, prelude::*};
use permissionless_spv_core::{Error, SpvTypeArgs, MODE_STATE};

use super::{relayer::*, *};

/// The head cell is the first output, and the guard cell is the second one.
fn create(mut relayer: Relayer) -> (Tx, Relayer) {
    relayer.uid = uid(0);
    let tx = Tx {
        inputs: vec![Cell::owner().into()],
        outputs: vec![relayer.head_cell(), relayer.guard_cell()],
        witnesses: vec![(0, None, Some(relayer.rules.to_bytes().to_vec()))],
        ..Default::default()
    };
    (tx, relayer)
}

fn uid(first_output_index: usize) -> [u8; 32] {
    let first_input = CellInput::new(Tx::out_point(0), 0);
    utilities::calculate_type_id(first_input, first_output_index)
}

fn regtest() -> (Tx, Relayer) {
    create(Relayer::regtest())
}

#[test]
fn normal() {
    let (tx, relayer) = regtest();
    tx.run(Passed);
    // The guard cell could be the first one.
    tx.edit(|tx| tx.outputs.swap(0, 1)).run(Passed);
    // Create a snapshot at the same time.
    tx.edit(|tx| tx.outputs.push(relayer.snapshot_cell()))
        .run(Passed);
}

#[test]
fn uid_depends_on_the_first_input_and_the_first_output_index() {
    let (tx, mut relayer) = regtest();
    let tx = tx.edit(|tx| {
        tx.outputs.insert(0, Cell::change(200 * CKB));
        tx.witnesses[0].0 = 1;
    });
    tx.run(TypeFailed(code::UID_IS_INCORRECT));
    relayer.uid = uid(1);
    let tx = tx.edit(|tx| {
        tx.outputs[1] = relayer.head_cell();
        tx.outputs[2] = relayer.guard_cell();
    });
    tx.run(Passed);
    tx.edit(|tx| tx.inputs[0].since = 1)
        .run(TypeFailed(code::UID_IS_INCORRECT));
}

#[test]
fn both_cells_are_required_once() {
    let (tx, relayer) = regtest();
    for index in 0..2 {
        tx.edit(|tx| drop(tx.outputs.remove(index)))
            .run(TypeFailed(code::OPERATION_IS_UNKNOWN));
    }
    for cell in [relayer.head_cell(), relayer.guard_cell()] {
        tx.edit(|tx| tx.outputs.push(cell))
            .run(TypeFailed(code::CELL_DUPLICATED));
    }
}

#[test]
fn initial_state_is_fixed() {
    let (tx, relayer) = regtest();
    for (index, expected) in [(0, code::HEAD_IS_INCORRECT), (1, code::GUARD_IS_INCORRECT)] {
        // Except for the role.
        for at in 1..tx.outputs[index].data.len() {
            tx.edit(|tx| tx.outputs[index].data[at] ^= 1)
                .run(TypeFailed(expected));
        }
        tx.edit(|tx| tx.outputs[index].data[0] = 0)
            .run(TypeFailed(code::core(Error::RoleIsIncorrect)));
        tx.edit(|tx| tx.outputs[index].data.clear())
            .run(TypeFailed(code::core(Error::RoleIsIncorrect)));
        tx.edit(|tx| tx.outputs[index].data.push(0))
            .run(TypeFailed(code::core(Error::DataIsMalformed)));
        tx.edit(|tx| {
            let _ = tx.outputs[index].data.pop();
        })
        .run(TypeFailed(code::core(Error::DataIsMalformed)));
    }
    // It can't be created with more blocks.
    let headers = relayer.mine(2010, 1, 0);
    tx.edit(|tx| tx.outputs[0] = relayer.appended(&headers).head_cell())
        .run(TypeFailed(code::HEAD_IS_INCORRECT));
}

#[test]
fn lock_is_fixed() {
    let (tx, relayer) = regtest();
    let state_id = relayer.type_script(MODE_STATE).calc_script_hash();
    let state_id = state_id.as_slice();
    for lock in [
        owner_lock(),
        script(&lock_code(), ScriptHashType::Data2, state_id),
        script(&lock_code(), ScriptHashType::Data1, &[0; 32]),
        script(&ALWAYS_SUCCESS, ScriptHashType::Data1, state_id),
    ] {
        for index in 0..2 {
            tx.edit(|tx| tx.outputs[index].lock = lock.clone())
                .run(TypeFailed(code::LOCK_IS_INCORRECT));
        }
    }
}

#[test]
fn lock_hash_type() {
    for (hash_type, expected) in [
        (
            ScriptHashType::Data,
            TypeFailed(code::LOCK_HASH_TYPE_IS_INCORRECT),
        ),
        (
            ScriptHashType::Type,
            TypeFailed(code::LOCK_HASH_TYPE_IS_INCORRECT),
        ),
        (ScriptHashType::Data1, Passed),
        (ScriptHashType::Data2, Passed),
    ] {
        let mut relayer = Relayer::regtest();
        relayer.rules.lock_hash_type = hash_type as u8;
        let (tx, relayer) = create(relayer);
        tx.edit(|tx| {
            let state_id = relayer.type_script(MODE_STATE).calc_script_hash();
            for output in &mut tx.outputs {
                output.lock = script(&lock_code(), hash_type, state_id.as_slice());
            }
        })
        .run(expected);
    }
}

#[test]
fn rules_are_checked() {
    let (tx, _) = regtest();
    for at in 0..tx.clone().witness().len() {
        tx.edit(|tx| tx.witness()[at] ^= 1)
            .run(TypeFailed(code::RULES_NOT_MATCHED));
    }
    tx.edit(|tx| tx.witnesses[0].2 = None)
        .run(TypeFailed(code::WITNESS_IS_MISSING));
    tx.edit(|tx| {
        let _ = tx.witness().pop();
    })
    .run(TypeFailed(code::WITNESS_IS_MISSING));
    tx.edit(|tx| tx.witness().push(0))
        .run(TypeFailed(code::WITNESS_IS_MALFORMED));
    // `input_type` is not used.
    tx.edit(|tx| {
        let witness = tx.witnesses[0].2.take();
        tx.witnesses[0].1 = witness;
    })
    .run(TypeFailed(code::WITNESS_IS_MISSING));
}

#[test]
fn network_and_checkpoint() {
    let mut relayer = Relayer::regtest();
    relayer.rules.network = 4;
    create(relayer)
        .0
        .run(TypeFailed(code::core(Error::NetworkIsUnknown)));

    // Zero, negative, and easier than the limit.
    for (network, bits) in [
        (2, 0),
        (2, 0x2080_0001),
        (2, 0x2100_ffff),
        (0, REGTEST_BITS),
        (0, 0x1d01_0000),
        (1, 0x1e03_77af),
        (3, 0x1d01_0000),
    ] {
        let mut relayer = Relayer::regtest();
        relayer.rules.network = network;
        relayer.rules.checkpoint.bits = bits;
        relayer.rules.checkpoint.period_bits = bits;
        relayer.blocks = vec![relayer.rules.checkpoint.clone()];
        create(relayer)
            .0
            .run(TypeFailed(code::core(Error::CheckpointIsInvalid)));
    }

    // Only testnet4 has the minimum difficulty. It's required if the time is more than 20 minutes
    // after the previous block, except for the first block of a period.
    let (min, other) = (0x1d00_ffff, 0x1905_f649);
    let invalid = TypeFailed(code::core(Error::CheckpointIsInvalid));
    for (network, height, gap, bits, period_bits, expected) in [
        (3, 2015, 1200, other, other, Passed),
        (3, 2015, 1200, min, other, invalid),
        (3, 2015, 1201, min, other, Passed),
        (3, 2015, 1201, other, other, invalid),
        (3, 2015, -1, other, other, Passed),
        (3, 2015, -1, min, other, invalid),
        (3, 2015, 1200, min, min, Passed),
        (3, 2015, 1201, min, min, Passed),
        (3, 2015, 1200, other, min, invalid),
        (3, 2015, 1200, other + 1, other, invalid),
        (3, 2015, 1201, other + 1, other, invalid),
        (3, 2016, 1201, min, other, invalid),
        (3, 2016, 1201, other, other, Passed),
        // The block after the genesis block.
        (3, 1, 1200, other, other, Passed),
        (3, 1, 1201, min, other, Passed),
        (3, 1, 1201, other, other, invalid),
        (0, 2015, 1201, min, other, invalid),
        (0, 2015, 1201, other, other, Passed),
        (1, 2015, 1201, min, other, invalid),
        (1, 2015, 1201, other, other, Passed),
    ] {
        let mut relayer = Relayer::regtest();
        relayer.rules.network = network;
        let checkpoint = &mut relayer.rules.checkpoint;
        checkpoint.height = height;
        checkpoint.bits = bits;
        checkpoint.period_bits = period_bits;
        checkpoint.last_times[9] = checkpoint.last_times[10].wrapping_add_signed(-gap);
        relayer.blocks = vec![relayer.rules.checkpoint.clone()];
        create(relayer).0.run(expected);
    }
}

#[test]
fn type_args() {
    let (tx, relayer) = regtest();
    let args = |mode| SpvTypeArgs {
        mode,
        uid: relayer.uid,
        rules_hash: relayer.rules.hash(),
    };
    let set_args = |args: &[u8]| {
        tx.edit(|tx| {
            for output in &mut tx.outputs {
                output.type_ = Some(script(&type_code(), ScriptHashType::Data1, args));
            }
        })
    };
    set_args(&args(2).to_bytes()).run(TypeFailed(code::MODE_IS_UNKNOWN));
    let malformed = TypeFailed(code::core(Error::DataIsMalformed));
    set_args(&args(0).to_bytes()[..64]).run(malformed);
    set_args(&[&args(0).to_bytes()[..], &[0]].concat()).run(malformed);
}

#[test]
fn code_is_referenced_by_type_hash() {
    let (tx, _) = regtest();
    let mut context = Context::default();
    let out_point = context.deploy_cell(type_code());
    let type_ = context
        .build_script_with_hash_type(&out_point, ScriptHashType::Type, vec![0; 65].into())
        .unwrap();
    tx.edit(|tx| {
        for output in &mut tx.outputs {
            output.type_ = Some(type_.clone());
        }
    })
    .run_in(&mut context, TypeFailed(code::SHOULD_NOT_USE_TYPE_HASH));
}

use permissionless_spv_core::{Error, MODE_SNAPSHOT, MODE_STATE};

use super::{relayer::*, *};

const RELATIVE_BLOCKS: u64 = 1 << 63;

/// Creates a snapshot from the current head.
fn create(relayer: &Relayer) -> Tx {
    Tx {
        inputs: vec![Cell::owner().into()],
        outputs: vec![relayer.snapshot_cell()],
        deps: vec![relayer.head_cell()],
        ..Default::default()
    }
}

fn destroy(relayer: &Relayer) -> Tx {
    Tx {
        inputs: vec![Input {
            cell: relayer.snapshot_cell(),
            since: RELATIVE_BLOCKS | 100,
        }],
        outputs: vec![Cell::change(200 * CKB)],
        witnesses: vec![(0, Some(relayer.rules.to_bytes().to_vec()), None)],
        ..Default::default()
    }
}

#[test]
fn create_from_cell_dep() {
    for blocks in [0, 1, 10] {
        let relayer = Relayer::with_blocks(blocks);
        let tx = create(&relayer);
        tx.run(Passed);
        // The guard cell is ignored.
        tx.edit(|tx| tx.deps.insert(0, relayer.guard_cell()))
            .run(Passed);
    }
}

#[test]
fn occupied_capacity_is_the_same_as_the_design() {
    let output = Relayer::regtest().snapshot_cell();
    let data_capacity = Capacity::bytes(output.data.len()).unwrap();
    assert_eq!(
        output.output().occupied_capacity(data_capacity).unwrap(),
        Capacity::shannons(271 * CKB)
    );
}

#[test]
fn head_is_required() {
    let relayer = Relayer::with_blocks(3);
    let tx = create(&relayer);
    let failed = TypeFailed(code::SNAPSHOT_HEAD_NOT_FOUND);
    tx.edit(|tx| tx.deps.clear()).run(failed);
    tx.edit(|tx| tx.deps[0] = relayer.guard_cell()).run(failed);
    tx.edit(|tx| tx.deps[0] = relayer.snapshot_cell())
        .run(failed);
    // Fake heads.
    tx.edit(|tx| tx.deps[0].type_ = None).run(failed);
    tx.edit(|tx| tx.deps[0].type_ = Some(owner_lock()))
        .run(failed);
    let mut other = relayer.clone();
    other.uid = [8; 32];
    tx.edit(|tx| tx.deps[0] = other.head_cell()).run(failed);
    let mut other = relayer.clone();
    other.rules.snapshot_retention += 1;
    tx.edit(|tx| tx.deps[0] = other.head_cell()).run(failed);
    // A head can't be created alone.
    tx.edit(|tx| {
        tx.deps.clear();
        tx.outputs.push(relayer.head_cell());
    })
    .run(TypeFailed(code::OPERATION_IS_UNKNOWN));
}

#[test]
fn snapshot_is_the_same_as_head() {
    let relayer = Relayer::with_blocks(3);
    let tx = create(&relayer);
    for at in 0..tx.outputs[0].data.len() {
        tx.edit(|tx| tx.outputs[0].data[at] ^= 1)
            .run(TypeFailed(code::SNAPSHOT_IS_INCORRECT));
    }
    tx.edit(|tx| tx.outputs[0].data.push(0))
        .run(TypeFailed(code::core(Error::DataIsMalformed)));
}

#[test]
fn outdated_head_is_ignored() {
    let relayer = Relayer::with_blocks(5);
    let (append, _) = relayer.append(&relayer.mine(2015, 1, 0));
    let (switch, _) = relayer.switch(2013, &relayer.mine(2013, 3, 1));
    for tx in [append, switch] {
        tx.edit(|tx| {
            tx.deps.push(relayer.head_cell());
            tx.outputs.push(relayer.snapshot_cell());
        })
        .run(TypeFailed(code::SNAPSHOT_IS_INCORRECT));
    }
}

#[test]
fn one_snapshot_per_transaction() {
    let relayer = Relayer::with_blocks(3);
    let failed = TypeFailed(code::OPERATION_IS_UNKNOWN);
    create(&relayer)
        .edit(|tx| tx.outputs.push(relayer.snapshot_cell()))
        .run(failed);
    // A snapshot can't be updated.
    destroy(&relayer)
        .edit(|tx| {
            tx.deps.push(relayer.head_cell());
            tx.outputs.push(relayer.snapshot_cell());
        })
        .run(failed);
}

#[test]
fn destroy_after_retention() {
    let relayer = Relayer::with_blocks(3);
    let tx = destroy(&relayer);
    let failed = TypeFailed(code::SNAPSHOT_SINCE_IS_INCORRECT);
    for (since, expected) in [
        (RELATIVE_BLOCKS | 100, Passed),
        (RELATIVE_BLOCKS | 101, Passed),
        (RELATIVE_BLOCKS | 99, failed),
        (RELATIVE_BLOCKS, failed),
        (0, failed),
        // An absolute block number, a relative epoch, a relative timestamp, and an unknown flag.
        (100, failed),
        (RELATIVE_BLOCKS | (0b01 << 61) | 100, failed),
        (RELATIVE_BLOCKS | (0b10 << 61) | 100, failed),
        (RELATIVE_BLOCKS | (1 << 56) | 100, failed),
    ] {
        tx.edit(|tx| tx.inputs[0].since = since).run(expected);
        // All snapshots are checked.
        tx.edit(|tx| {
            tx.inputs.push(tx.inputs[0].clone());
            tx.inputs[1].since = since;
        })
        .run(expected);
    }
}

#[test]
fn retention_is_from_the_rules() {
    let relayer = Relayer::with_blocks(3);
    let tx = destroy(&relayer);
    // The field `snapshot_retention`.
    tx.edit(|tx| tx.witness()[1] = 0)
        .run(TypeFailed(code::RULES_NOT_MATCHED));
    tx.edit(|tx| tx.witness().push(0))
        .run(TypeFailed(code::WITNESS_IS_MALFORMED));
    tx.edit(|tx| tx.witnesses[0].1 = None)
        .run(TypeFailed(code::WITNESS_IS_MISSING));
}

#[test]
fn destroy_while_updating() {
    // An expired snapshot could be destroyed in the transaction which appends headers.
    let relayer = Relayer::with_blocks(3);
    let expired = destroy(&relayer);
    let (tx, _) = relayer.append(&relayer.mine(2013, 1, 0));
    tx.edit(|tx| {
        tx.witnesses.push((2, expired.witnesses[0].1.clone(), None));
        tx.inputs.extend(expired.inputs);
    })
    .run(Passed);
}

#[test]
fn used_as_lock() {
    let relayer = Relayer::with_blocks(3);
    let tx = destroy(&relayer);
    let failed = LockFailed(code::SHOULD_BE_TYPE);
    for mode in [MODE_STATE, MODE_SNAPSHOT] {
        let mut locked = tx.inputs[0].clone();
        locked.cell = Cell {
            lock: relayer.type_script(mode),
            ..Cell::owner()
        };
        tx.edit(|tx| tx.inputs = vec![locked.clone()]).run(failed);
        locked.cell.type_ = Some(owner_lock());
        tx.edit(|tx| tx.inputs = vec![locked]).run(failed);
    }

    // The first cell uses the script as both, then the other cell is still locked.
    let mut both = tx.inputs[0].clone();
    both.cell.lock = relayer.type_script(MODE_SNAPSHOT);
    // The args of this lock are longer than those of the owner's lock.
    both.cell.capacity = 316 * CKB;
    let mut locked = both.clone();
    locked.cell.type_ = None;
    tx.edit(|tx| tx.inputs = vec![both.clone()]).run(Passed);
    tx.edit(|tx| tx.inputs = vec![both, locked]).run(failed);
}

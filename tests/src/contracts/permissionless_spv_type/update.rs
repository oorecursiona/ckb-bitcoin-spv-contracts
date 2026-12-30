use permissionless_spv_core::Error;

use super::{relayer::*, *};

const LOCK_OUTPUT_NOT_FOUND: i8 = 0x30;
const LOCK_OUTPUT_UNEXPECTED: i8 = 0x31;
const LOCK_OUTPUT_LOCK_CHANGED: i8 = 0x32;
const LOCK_OUTPUT_CAPACITY_CHANGED: i8 = 0x33;

fn core_failed(err: Error) -> Expected {
    TypeFailed(code::core(err))
}

//
// Append
//

#[test]
fn append() {
    let mut relayer = Relayer::regtest();
    // The first block of a difficulty period is included.
    for count in [1, 2, 1, 5, 20] {
        let headers = relayer.mine(relayer.tip().height, count, 0);
        let (tx, new) = relayer.append(&headers);
        tx.run(Passed);
        // In any order.
        tx.edit(|tx| {
            tx.inputs.swap(0, 1);
            tx.outputs.swap(0, 1);
            tx.witnesses[0].0 = 1;
        })
        .run(Passed);
        relayer = new;
    }
    assert_eq!(relayer.tip().height, 2010 + 29);
    assert_eq!(
        relayer.tip().period_start_time,
        relayer.blocks[6].last_times[10]
    );
}

#[test]
fn append_with_snapshot() {
    let relayer = Relayer::with_blocks(3);
    let (tx, new) = relayer.append(&relayer.mine(2013, 2, 0));
    tx.edit(|tx| tx.outputs.push(new.snapshot_cell()))
        .run(Passed);
}

#[test]
fn append_invalid_headers() {
    let relayer = Relayer::with_blocks(12);
    let tip = relayer.tip().clone();
    let time = tip.last_times[10] + 600;
    let median = tip.last_times[5];
    let prev = tip.block_hash;

    // The time could be less than the previous one.
    let valid = [
        mine(&tip, 0, median + 1),
        mine(&tip, 0, tip.last_times[10]),
        mine(&tip, 0, u32::MAX),
    ];
    for header in valid {
        relayer.append(&[header]).0.run(Passed);
    }

    for (header, err) in [
        (mine(&tip, 0, median), Error::HeaderTimeIsTooOld),
        (
            mine_with([1; 32], 0, time, REGTEST_BITS, true),
            Error::HeaderPrevHashIsIncorrect,
        ),
        (
            mine_with(prev, 0, time, REGTEST_BITS - 1, true),
            Error::HeaderBitsIsIncorrect,
        ),
        (
            mine_with(prev, 0, time, REGTEST_BITS, false),
            Error::HeaderPowIsInvalid,
        ),
    ] {
        relayer.append(&[header]).0.run(core_failed(err));
        // Not the first one.
        let first = mine(&tip, 1, time);
        let second_prev = next_context(&tip, &first);
        if err == Error::HeaderPrevHashIsIncorrect {
            relayer.append(&[first, header]).0.run(core_failed(err));
        } else if err == Error::HeaderPowIsInvalid {
            let second = mine_with(second_prev.block_hash, 0, time + 1, REGTEST_BITS, false);
            relayer.append(&[first, second]).0.run(core_failed(err));
        }
    }
}

#[test]
fn append_near_the_genesis_block() {
    // The genesis block of regtest.
    let genesis_time = 1_296_688_602;
    // The times are not in order.
    let times: Vec<u32> = (0..13)
        .map(|index| genesis_time + 1000 * (index * 7 % 13))
        .collect();
    for height in 0..times.len() {
        let mut last_times = times[(height + 1).saturating_sub(11)..=height].to_vec();
        let relayer = Relayer::regtest_from(height as u32, &last_times);
        // The same as `GetMedianTimePast()` in Bitcoin Core.
        last_times.sort();
        let median = last_times[last_times.len() / 2];
        let append = |time| relayer.append(&[mine(relayer.tip(), 0, time)]);
        append(median).0.run(core_failed(Error::HeaderTimeIsTooOld));
        let (tx, new) = append(median + 1);
        tx.run(Passed);
        // One more block.
        let header = mine(new.tip(), 0, genesis_time + 100_000);
        new.append(&[header]).0.run(Passed);
    }
}

#[test]
fn append_nothing_or_malformed_headers() {
    let relayer = Relayer::with_blocks(3);
    let (tx, _) = relayer.append(&relayer.mine(2013, 1, 0));
    tx.edit(|tx| {
        let len = tx.witness().len() - 80;
        tx.witness().truncate(len);
        tx.outputs[0] = relayer.head_cell();
    })
    .run(core_failed(Error::HeadersAreMissing));
    tx.edit(|tx| tx.witness().push(0))
        .run(core_failed(Error::HeadersAreMalformed));
    tx.edit(|tx| {
        let _ = tx.witness().pop();
    })
    .run(core_failed(Error::HeadersAreMalformed));
    tx.edit(|tx| {
        tx.witness()
            .truncate(permissionless_spv_core::Rules::SIZE + 31)
    })
    .run(core_failed(Error::ProofIsMalformed));
    tx.edit(|tx| tx.witnesses.clear()).run(TypeFailed(1 + 3)); // The witness is not a `WitnessArgs`.
}

#[test]
fn append_with_incorrect_history() {
    // Two peaks.
    let relayer = Relayer::with_blocks(4);
    let (tx, _) = relayer.append(&relayer.mine(2014, 1, 0));
    for at in [0, 31, 32, 63] {
        tx.edit(|tx| tx.witness()[permissionless_spv_core::Rules::SIZE + at] ^= 1)
            .run(core_failed(Error::HistoryRootNotMatched));
    }
}

#[test]
fn append_with_incorrect_rules() {
    // Otherwise, anyone could choose an easier network.
    let relayer = Relayer::with_blocks(3);
    let (tx, _) = relayer.append(&relayer.mine(2013, 1, 0));
    tx.edit(|tx| tx.witness()[0] ^= 1)
        .run(TypeFailed(code::RULES_NOT_MATCHED));
}

#[test]
fn new_head_is_fixed() {
    let relayer = Relayer::with_blocks(7);
    let (append, _) = relayer.append(&relayer.mine(2017, 2, 0));
    let (switch, _) = relayer.switch(2015, &relayer.mine(2015, 3, 1));
    for tx in [append, switch] {
        for at in 1..tx.outputs[0].data.len() {
            tx.edit(|tx| tx.outputs[0].data[at] ^= 1)
                .run(TypeFailed(code::HEAD_IS_INCORRECT));
        }
    }
}

#[test]
fn since_is_fixed() {
    let relayer = Relayer::with_blocks(12);
    let tip = relayer.tip().clone();
    // The greatest time is not the last one.
    let first = mine(&tip, 0, tip.last_times[10] + 5000);
    let second = mine(&next_context(&tip, &first), 0, tip.last_times[10] + 10);
    let headers = [first, second];
    let (append, _) = relayer.append(&headers);
    let since = u64::from(tip.last_times[10] + 5000 - 7200) | 0x4000_0000_0000_0000;
    assert_eq!(append.inputs[0].since, since);
    let (switch, _) = relayer.switch(2021, &relayer.mine(2021, 2, 1));

    for tx in [append, switch] {
        tx.run(Passed);
        let since = tx.inputs[0].since;
        for since in [
            0,
            since - 1,
            since + 1,
            // The last one rather than the greatest one.
            since - 4990,
            // Block number, epoch, relative timestamp, and an unknown flag.
            since ^ (0b010 << 61),
            since ^ (0b011 << 61),
            since | (1 << 63),
            since | (1 << 56),
        ] {
            tx.edit(|tx| tx.inputs[0].since = since)
                .run(TypeFailed(code::SINCE_IS_INCORRECT));
        }
    }
}

//
// Switch
//

#[test]
fn switch_at_any_height() {
    let relayer = Relayer::with_blocks(12);
    // The checkpoint is included.
    for fork_height in 2010..2022 {
        let count = (2022 - fork_height) as usize + 1;
        let headers = relayer.mine(fork_height, count, 1);
        let (tx, new) = relayer.switch(fork_height, &headers);
        tx.run(Passed);
        tx.edit(|tx| tx.outputs.push(new.snapshot_cell()))
            .run(Passed);

        // The history is the same as if there were no fork.
        let chain = Relayer::regtest();
        let common: Vec<_> = Relayer::regtest().mine(2010, new.index_of(fork_height), 0);
        let chain = chain.appended(&common).appended(&headers);
        assert_eq!(chain.head().context, new.head().context);
        assert_eq!(chain.head().history_root, new.head().history_root);

        // Still able to append and switch.
        let height = new.tip().height;
        new.append(&new.mine(height, 1, 0)).0.run(Passed);
        new.switch(height - 1, &new.mine(height - 1, 2, 2))
            .0
            .run(Passed);
    }
}

#[test]
fn deep_fork() {
    // About a week.
    let relayer = Relayer::with_blocks(1000);
    let (tx, new) = relayer.switch(2010, &relayer.mine(2010, 1001, 1));
    let cycles = tx
        .edit(|tx| tx.outputs.push(new.snapshot_cell()))
        .run(Passed);
    let size = tx.clone().witness().len();
    println!("replace 1000 blocks: {cycles} cycles, {size} bytes of witness");
}

#[test]
fn switch_in_any_order() {
    let relayer = Relayer::with_blocks(5);
    let (tx, _) = relayer.switch(2013, &relayer.mine(2013, 3, 1));
    tx.edit(|tx| tx.outputs.swap(0, 1)).run(Passed);
    tx.edit(|tx| tx.inputs.swap(0, 1)).run(Passed);
}

#[test]
fn chainwork_has_to_be_greater() {
    let relayer = Relayer::with_blocks(5);
    for (count, expected) in [
        (1, core_failed(Error::ChainworkIsNotGreater)),
        (2, core_failed(Error::ChainworkIsNotGreater)),
        (3, Passed),
    ] {
        let headers = relayer.mine(2013, count, 1);
        relayer.switch(2013, &headers).0.run(expected);
    }
}

#[test]
fn extension_is_not_a_fork() {
    let relayer = Relayer::with_blocks(5);
    // The same chain with more blocks, forks at an earlier block.
    let all: Vec<_> = Relayer::regtest().mine(2010, 8, 0);
    relayer
        .switch(2013, &all[3..])
        .0
        .run(core_failed(Error::ForkNotFound));
    // Forks at the tip.
    relayer
        .switch(2015, &all[5..])
        .0
        .run(core_failed(Error::ForkHeightIsOutOfRange));
    // The real fork block is later than the submitted one.
    let headers = relayer.mine(2014, 2, 1);
    let headers = [&all[3..4], &headers].concat();
    relayer
        .switch(2013, &headers)
        .0
        .run(core_failed(Error::ForkNotFound));
}

#[test]
fn fork_block_is_in_the_current_chain() {
    let relayer = Relayer::with_blocks(12);
    let (tx, _) = relayer.switch(2017, &relayer.mine(2017, 6, 1));
    let start = permissionless_spv_core::Rules::SIZE;
    // Every field of the fork block is authenticated.
    for at in 4..permissionless_spv_core::Context::SIZE {
        tx.edit(|tx| tx.witness()[start + at] ^= 1)
            .run(core_failed(Error::HistoryRootNotMatched));
    }
    // Three peaks, and five leaves.
    let start = start + permissionless_spv_core::Context::SIZE;
    for index in 0..8 {
        tx.edit(|tx| tx.witness()[start + index * 32] ^= 1)
            .run(core_failed(Error::HistoryRootNotMatched));
    }
    tx.edit(|tx| tx.witness().truncate(start - 1))
        .run(core_failed(Error::ProofIsMalformed));
    tx.edit(|tx| tx.witness().truncate(start + 8 * 32 - 1))
        .run(core_failed(Error::ProofIsMalformed));
    tx.edit(|tx| tx.witness().truncate(start + 8 * 32))
        .run(core_failed(Error::HeadersAreMissing));

    // Out of the range.
    let start = permissionless_spv_core::Rules::SIZE;
    for height in [0u32, 2009, 2022, 2023, u32::MAX] {
        tx.edit(|tx| tx.witness()[start..start + 4].copy_from_slice(&height.to_le_bytes()))
            .run(core_failed(Error::ForkHeightIsOutOfRange));
    }
}

#[test]
fn switch_to_invalid_headers() {
    let relayer = Relayer::with_blocks(5);
    let mut headers = relayer.mine(2013, 3, 1);
    let prev = header_of(&headers[1]).block_hash();
    let time = header_of(&headers[2]).time;
    headers[2] = mine_with(*prev.as_ref(), 1, time, REGTEST_BITS, false);
    relayer
        .switch(2013, &headers)
        .0
        .run(core_failed(Error::HeaderPowIsInvalid));
}

#[test]
fn new_guard_is_fixed() {
    let relayer = Relayer::with_blocks(5);
    let (tx, _) = relayer.switch(2013, &relayer.mine(2013, 3, 1));
    for at in 1..tx.outputs[1].data.len() {
        tx.edit(|tx| tx.outputs[1].data[at] ^= 1)
            .run(TypeFailed(code::GUARD_IS_INCORRECT));
    }
    // The guard is not updated.
    tx.edit(|tx| tx.outputs[1] = relayer.guard_cell())
        .run(TypeFailed(code::GUARD_IS_INCORRECT));
}

#[test]
fn generations_are_the_same() {
    // This is impossible on chain.
    let relayer = Relayer::with_blocks(5);
    let (tx, _) = relayer.switch(2013, &relayer.mine(2013, 3, 1));
    for index in 0..2 {
        tx.edit(|tx| tx.inputs[index].cell.data[1] = 1)
            .run(core_failed(Error::GenerationNotMatched));
    }
}

#[test]
fn only_recent_forks_are_kept() {
    let mut relayer = Relayer::with_blocks(3);
    let mut fork_heights = vec![0; 8];
    for salt in 1..=10 {
        let fork_height = relayer.tip().height - 1 - u32::from(salt % 2);
        let count = 2 + usize::from(salt % 2);
        let (tx, new) = relayer.switch(fork_height, &relayer.mine(fork_height, count, salt));
        tx.run(Passed);
        fork_heights.push(fork_height);
        relayer = new;
        assert_eq!(relayer.guard.generation, u64::from(salt));
        assert_eq!(
            relayer.guard.recent_fork_heights[..],
            fork_heights[fork_heights.len() - 8..]
        );
    }
}

//
// Cells
//

#[test]
fn guard_can_not_be_updated_alone() {
    // This is accepted by the lock.
    let relayer = Relayer::with_blocks(5);
    let (tx, _) = relayer.switch(2013, &relayer.mine(2013, 3, 1));
    let tx = tx.edit(|tx| {
        tx.inputs.remove(0);
        tx.outputs.remove(0);
    });
    tx.run(TypeFailed(code::OPERATION_IS_UNKNOWN));
    tx.edit(|tx| tx.outputs[0] = relayer.guard_cell())
        .run(TypeFailed(code::OPERATION_IS_UNKNOWN));
}

#[test]
fn guard_is_required_only_for_switching() {
    let relayer = Relayer::with_blocks(5);
    // Switch without the guard.
    let headers = relayer.mine(2013, 3, 1);
    let (tx, _) = relayer.switch(2013, &headers);
    tx.edit(|tx| {
        tx.inputs.remove(1);
        tx.outputs.remove(1);
    })
    .run(core_failed(Error::HistoryRootNotMatched));
    // Append with the guard.
    let (tx, _) = relayer.append(&relayer.mine(2015, 1, 0));
    tx.edit(|tx| {
        tx.inputs.push(relayer.guard_cell().into());
        tx.outputs.push(relayer.guard_cell());
    })
    .run(core_failed(Error::ForkHeightIsOutOfRange));
}

#[test]
fn cells_can_not_be_destroyed_or_added() {
    let locked = Relayer::with_blocks(5);
    for relayer in [locked.clone(), locked.without_lock()] {
        let failed = |lock_code, type_code| {
            if relayer.without_lock {
                TypeFailed(type_code)
            } else {
                LockFailed(lock_code)
            }
        };
        let destroyed = failed(LOCK_OUTPUT_NOT_FOUND, code::OPERATION_IS_UNKNOWN);
        let added = failed(LOCK_OUTPUT_UNEXPECTED, code::OPERATION_IS_UNKNOWN);
        let duplicated = failed(LOCK_OUTPUT_UNEXPECTED, code::CELL_DUPLICATED);
        let (append, new) = relayer.append(&relayer.mine(2015, 1, 0));
        let (switch, _) = relayer.switch(2013, &relayer.mine(2013, 3, 1));

        append.edit(|tx| drop(tx.outputs.remove(0))).run(destroyed);
        switch.edit(|tx| drop(tx.outputs.remove(0))).run(destroyed);
        switch.edit(|tx| drop(tx.outputs.remove(1))).run(destroyed);
        switch.edit(|tx| drop(tx.outputs.drain(..2))).run(destroyed);
        append
            .edit(|tx| tx.outputs.push(new.guard_cell()))
            .run(added);
        append
            .edit(|tx| tx.outputs.push(new.head_cell()))
            .run(duplicated);
    }
}

#[test]
fn lock_and_capacity_are_kept() {
    let locked = Relayer::with_blocks(5);
    for relayer in [locked.clone(), locked.without_lock()] {
        let failed = |lock_code, type_code| {
            if relayer.without_lock {
                TypeFailed(type_code)
            } else {
                LockFailed(lock_code)
            }
        };
        let (append, _) = relayer.append(&relayer.mine(2015, 1, 0));
        let (switch, _) = relayer.switch(2013, &relayer.mine(2013, 3, 1));
        for (tx, index) in [(&append, 0), (&switch, 0), (&switch, 1)] {
            tx.run(Passed);
            let other_lock = script(&ALWAYS_SUCCESS, ScriptHashType::Data1, &[1]);
            tx.edit(|tx| tx.outputs[index].lock = other_lock)
                .run(failed(LOCK_OUTPUT_LOCK_CHANGED, code::LOCK_CHANGED));
            for delta in [-1, 1] {
                tx.edit(|tx| {
                    let capacity = &mut tx.outputs[index].capacity;
                    *capacity = capacity.checked_add_signed(delta).unwrap();
                })
                .run(failed(LOCK_OUTPUT_CAPACITY_CHANGED, code::CAPACITY_CHANGED));
            }
        }
    }
}

#[test]
fn two_instances_in_a_transaction() {
    let one = Relayer::with_blocks(3);
    let mut other = Relayer::with_blocks(5);
    other.uid = [8; 32];
    let (tx, _) = one.append(&one.mine(2013, 1, 0));
    let (other_tx, _) = other.switch(2013, &other.mine(2013, 3, 1));
    let tx = tx.edit(|tx| {
        tx.witnesses
            .push((2, other_tx.witnesses[0].1.clone(), None));
        tx.inputs.extend(other_tx.inputs);
        tx.outputs.extend(other_tx.outputs);
    });
    tx.run(Passed);
    tx.edit(|tx| tx.outputs[2].data[1] ^= 1)
        .run(TypeFailed(code::HEAD_IS_INCORRECT));
}

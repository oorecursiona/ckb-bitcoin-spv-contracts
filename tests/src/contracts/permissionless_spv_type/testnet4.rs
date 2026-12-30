//! Tests with the headers of the Bitcoin testnet4.

use bitcoin::hashes::Hash as _;
use permissionless_spv_core::{create, Chain, Context as BlockContext, Error, Mmr, Network};

use super::{relayer::*, *};

const MIN_BITS: u32 = 0x1d00_ffff;

/// The first block of a difficulty period is 80640. The other blocks use the minimum difficulty.
///
/// They are from the tests of `ckb-bitcoin-spv-verifier`.
const HEADERS: [(u32, &str); 4] = [
    (80638, "000000202af5dd3e59ae95e237bde67f55b837b9c2902b41e9915bd67b025b0000000000d8894a8e12697e4c945510280cd9d23753c3513ac39d0490d328a0e306314fe283931568ffff001d190928af"),
    (80639, "00000020d17cad832f9b536dc1ae7d3dcb23126d121ba7f9b20484442d4be032000000005400e842dc8ee819a5953ada92aa937b0c86bf82d60861fcd9792a06fd708a1234981568ffff001d9743250e"),
    (80640, "00a0d028899f5ecb3f265b3a137443c45252215ae938f6b579ddb5c04262596f0000000009c774e44a06f466c3e94a1dfcc069d3742098088c868e59515f58117ee10f4ecda0156850220519cf28df2c"),
    (80641, "000000207f8e14cd783f36405ac45b5ac82e1a3110ed2fba800700cb0100000000000000e92e6feb481a262447de6e2dba23d1ba60917e5f8765598440c90f89fd31b24b7ea51568ffff001d05116df9"),
];
/// The time and the bits of the block 78624, the first block of the previous period.
const PERIOD_START: (u32, u32) = (1_745_204_073, 0x1905_f649);
/// The bits of the block 80640.
const NEXT_PERIOD_BITS: u32 = 0x1905_2250;

fn header(height: u32) -> HeaderBytes {
    let (_, hex) = HEADERS.iter().find(|(h, _)| *h == height).unwrap();
    let mut raw = [0; 80];
    for (index, byte) in raw.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).unwrap();
    }
    raw
}

fn time(height: u32) -> u32 {
    header_of(&header(height)).time
}

/// The context of the block 80638. The times of the blocks before it, the total work, and the bits
/// of the period before are not the real ones.
fn checkpoint() -> BlockContext {
    let tip = header_of(&header(80638));
    let mut last_times = [0; 11];
    for (index, time) in last_times.iter_mut().enumerate() {
        // The minimum difficulty requires more than 20 minutes.
        *time = tip.time - 1201 * (10 - index as u32);
    }
    BlockContext {
        height: 80638,
        block_hash: tip.block_hash().to_byte_array(),
        chainwork: [0; 32],
        bits: MIN_BITS,
        period_bits: PERIOD_START.1,
        prev_period_bits: 0,
        period_start_time: PERIOD_START.0,
        last_times,
    }
}

/// The context of a real block.
fn block(height: u32) -> BlockContext {
    (80639..=height).fold(checkpoint(), |prev, height| {
        next_context(&prev, &header(height))
    })
}

/// Appends a single header to an instance whose tip is the block.
fn append_to(network: Network, tip: BlockContext, header: HeaderBytes, expected: Expected) {
    Relayer::new(network, tip).append(&[header]).0.run(expected);
}

fn failed(err: Error) -> Expected {
    TypeFailed(code::core(err))
}

#[test]
fn append_across_a_difficulty_adjustment() {
    let headers = [header(80639), header(80640), header(80641)];
    let relayer = Relayer::new(Network::Testnet4, checkpoint());
    let (tx, all) = relayer.append(&headers);
    println!("append 3 headers of testnet4: {} cycles", tx.run(Passed));

    // The result is the same if they are submitted one by one.
    let mut one_by_one = relayer;
    for (header, bits) in headers.iter().zip([MIN_BITS, NEXT_PERIOD_BITS, MIN_BITS]) {
        let (tx, new) = one_by_one.append(&[*header]);
        tx.run(Passed);
        assert_eq!(new.tip().bits, bits);
        one_by_one = new;
    }
    assert_eq!(all.tip(), one_by_one.tip());
    assert_eq!(all.tip().period_bits, NEXT_PERIOD_BITS);
    assert_eq!(all.tip().prev_period_bits, PERIOD_START.1);

    // The other networks don't have these rules.
    for network in [Network::Mainnet, Network::Signet] {
        for height in [80638, 80640] {
            let mut tip = block(height);
            tip.bits = tip.period_bits;
            let expected = failed(Error::HeaderBitsIsIncorrect);
            append_to(network, tip, header(height + 1), expected);
        }
    }
}

#[test]
fn minimum_difficulty_requires_twenty_minutes() {
    let incorrect = failed(Error::HeaderBitsIsIncorrect);
    // The header is the only one of the transaction, so the time of the previous block has to be
    // known from the state.
    for (gap, expected) in [(1199, incorrect), (1200, incorrect), (1201, Passed)] {
        let mut tip = block(80640);
        tip.last_times[10] = time(80641) - gap;
        append_to(Network::Testnet4, tip, header(80641), expected);
    }

    // The time goes backward.
    let mut tip = block(80640);
    tip.last_times[10] = time(80641) + 1;
    append_to(Network::Testnet4, tip, header(80641), incorrect);
}

#[test]
fn actual_difficulty_after_the_minimum_one() {
    // The block 80640 is used as a block in the middle of a period.
    let mut tip = block(80639);
    tip.height -= 1;
    tip.period_bits = NEXT_PERIOD_BITS;
    assert_eq!(tip.bits, MIN_BITS);
    for (gap, expected) in [
        (1200, Passed),
        // The minimum difficulty is not optional.
        (1201, failed(Error::HeaderBitsIsIncorrect)),
    ] {
        tip.last_times[10] = time(80640) - gap;
        append_to(Network::Testnet4, tip.clone(), header(80640), expected);
    }
}

#[test]
fn first_block_of_a_period_uses_the_actual_difficulty() {
    // The block 80641 is used as the first block of a period.
    let mut tip = block(80640);
    tip.height = 80639;
    tip.last_times[9] = tip.time() - 1200;
    assert_eq!(time(80641) - tip.time(), 1201);
    append_to(
        Network::Testnet4,
        tip,
        header(80641),
        failed(Error::HeaderBitsIsIncorrect),
    );
}

#[test]
fn first_block_of_a_period_is_not_too_early() {
    for (warp, expected) in [(600, Passed), (601, failed(Error::HeaderTimeIsWarped))] {
        let mut tip = block(80639);
        // The timespan is unchanged, so the difficulty is unchanged too.
        let offset = time(80640) + warp - tip.time();
        tip.last_times[10] += offset;
        tip.period_start_time += offset;
        append_to(Network::Testnet4, tip.clone(), header(80640), expected);

        // It's only checked for testnet4.
        tip.bits = tip.period_bits;
        append_to(Network::Mainnet, tip, header(80640), Passed);
    }

    // It's only checked for the first block of a period.
    let mut tip = block(80639);
    tip.height -= 1;
    tip.period_bits = NEXT_PERIOD_BITS;
    tip.last_times[10] = time(80640) + 601;
    append_to(Network::Testnet4, tip, header(80640), Passed);
}

/// Another block with the same time and the same difficulty. Its proof of work is invalid, but the
/// blocks which are replaced are only known by their leaves, so it doesn't matter.
fn sibling(prev: &BlockContext, height: u32) -> HeaderBytes {
    let real = header_of(&header(height));
    raw_header(prev.block_hash, 1, real.time, real.bits.to_consensus(), 0)
}

#[test]
fn switch_across_a_difficulty_adjustment() {
    let origin = Relayer::new(Network::Testnet4, checkpoint());
    let headers = [header(80639), header(80640), header(80641)];
    let appended = origin.appended(&headers);
    let replace = |count: u32| {
        (80639..80639 + count).fold(origin.clone(), |old, height| {
            old.appended(&[sibling(old.tip(), height)])
        })
    };

    // The blocks which are replaced end before the adjustment, at it, or after it.
    for old_count in 1..=3 {
        let old = replace(old_count);
        for new_count in 1..=3 {
            let (tx, new) = old.switch(80638, &headers[..new_count as usize]);
            if new_count <= old_count {
                // The blocks at the same height have the same work.
                assert!(new_count < old_count || new.tip().chainwork == old.tip().chainwork);
                tx.run(failed(Error::ChainworkIsNotGreater));
                continue;
            }
            tx.run(Passed);

            // Append the rest, the result is the same as if there was no switch.
            let rest = &headers[new_count as usize..];
            let new = if rest.is_empty() {
                new
            } else {
                let (tx, new) = new.append(rest);
                tx.run(Passed);
                new
            };
            assert_eq!(new.tip().period_bits, NEXT_PERIOD_BITS);
            assert_eq!(new.tip().prev_period_bits, PERIOD_START.1);
            assert_eq!(new.tip(), appended.tip());
            assert_eq!(new.head().history_root, appended.head().history_root);
            assert_eq!(new.guard.generation, 1);
        }
    }

    // The fork block is the last one of a period.
    let old = origin.appended(&headers[..1]);
    let old = old.appended(&[sibling(old.tip(), 80640)]);
    old.switch(80639, &headers[1..2])
        .0
        .run(failed(Error::ChainworkIsNotGreater));
    old.switch(80639, &headers[1..]).0.run(Passed);
}

#[test]
fn bits_of_the_tip_are_checked() {
    let new_chain = |tip: &BlockContext| {
        let mut history = Mmr::new(0, vec![]).unwrap();
        history.push(Mmr::leaf(tip)).unwrap();
        Chain::new(Network::Testnet4, tip.clone(), history).map(drop)
    };
    let new_instance =
        |tip: &BlockContext| create(&Relayer::new(Network::Testnet4, tip.clone()).rules).map(drop);
    for height in 80638..=80641 {
        let tip = block(height);
        assert_eq!(new_chain(&tip), Ok(()));
        assert_eq!(new_instance(&tip), Ok(()));
        for bits in [0, 0x1d01_0000, MIN_BITS, NEXT_PERIOD_BITS, tip.bits + 1] {
            if bits == tip.bits {
                continue;
            }
            let mut tip = tip.clone();
            tip.bits = bits;
            assert_eq!(new_chain(&tip), Err(Error::CheckpointIsInvalid));
            assert_eq!(new_instance(&tip), Err(Error::CheckpointIsInvalid));
        }
    }
}

#[test]
fn chain_is_the_same_as_a_restored_one() {
    let mut history = Mmr::new(0, vec![]).unwrap();
    history.push(Mmr::leaf(&checkpoint())).unwrap();
    let mut chain = Chain::new(Network::Testnet4, checkpoint(), history).unwrap();
    for height in 80639..=80641 {
        chain.push(&header(height)).unwrap();
        assert_eq!(chain.tip(), &block(height));
        // Including the cached difficulty of the period.
        let restored = Chain::new(
            Network::Testnet4,
            chain.tip().clone(),
            chain.history().clone(),
        );
        assert_eq!(Ok(&chain), restored.as_ref());
    }
}

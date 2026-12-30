//! Tests with the headers of the Bitcoin testnet4.

use bitcoin::hashes::Hash as _;
use permissionless_spv_core::{create, Chain, Context as BlockContext, Error, Mmr, Network};

use super::{relayer::*, *};

const MIN_BITS: u32 = 0x1d00_ffff;

/// The headers of the blocks from 78600 to 80655, which are concatenated. They are from the API of
/// `mempool.space`. The first blocks of difficulty periods are 78624 and 80640.
const HEADERS: &[u8] = include_bytes!("testnet4_headers.bin");
const FIRST_HEIGHT: u32 = 78600;
const LAST_HEIGHT: u32 = 80655;
/// The time and the bits of the block 76608, the first block of the period before 78624.
const PREV_PERIOD_START: (u32, u32) = (1_744_262_793, 0x1907_a81f);
/// The bits of the block 74592, the first block of the period before 76608.
const FIRST_PERIOD_BITS: u32 = 0x1906_224d;
/// The time and the bits of the block 78624, the first block of the previous period.
const PERIOD_START: (u32, u32) = (1_745_204_073, 0x1905_f649);
/// The bits of the block 80640.
const NEXT_PERIOD_BITS: u32 = 0x1905_2250;

fn header(height: u32) -> HeaderBytes {
    let index = (height - FIRST_HEIGHT) as usize;
    HEADERS
        .chunks_exact(80)
        .nth(index)
        .unwrap()
        .try_into()
        .unwrap()
}

fn time(height: u32) -> u32 {
    header_of(&header(height)).time
}

/// The context of a real block, but the total work is not the real one.
fn checkpoint_at(height: u32, period_start: (u32, u32), prev_period_bits: u32) -> BlockContext {
    let tip = header_of(&header(height));
    let mut last_times = [0; 11];
    for (last_time, height) in last_times.iter_mut().zip(height - 10..) {
        *last_time = time(height);
    }
    BlockContext {
        height,
        block_hash: tip.block_hash().to_byte_array(),
        chainwork: [0; 32],
        bits: tip.bits.to_consensus(),
        period_bits: period_start.1,
        prev_period_bits,
        period_start_time: period_start.0,
        last_times,
    }
}

/// The block 80638 uses the minimum difficulty.
fn checkpoint() -> BlockContext {
    checkpoint_at(80638, PERIOD_START, PREV_PERIOD_START.1)
}

/// The next blocks are more than a whole difficulty period, with two difficulty adjustments.
fn early_checkpoint() -> BlockContext {
    checkpoint_at(78610, PREV_PERIOD_START, FIRST_PERIOD_BITS)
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

#[test]
fn append_a_whole_difficulty_period() {
    let mut relayer = Relayer::new(Network::Testnet4, early_checkpoint());
    let headers: Vec<_> = (78611..=LAST_HEIGHT).map(header).collect();
    for headers in headers.chunks(700) {
        let (tx, new) = relayer.append(headers);
        let cycles = tx.run(Passed);
        println!(
            "append {} headers of testnet4: {cycles} cycles",
            headers.len()
        );
        relayer = new;
    }
    let tip = relayer.tip();
    assert_eq!(tip.height, LAST_HEIGHT);
    assert_eq!(tip.period_bits, NEXT_PERIOD_BITS);
    assert_eq!(tip.prev_period_bits, PERIOD_START.1);
    assert_eq!(tip.period_start_time, time(80640));

    let period_start = &relayer.blocks[relayer.index_of(78624)];
    assert_eq!((period_start.time(), period_start.bits), PERIOD_START);
    // It's as early as possible.
    assert_eq!(time(78623) - time(78624), 600);
}

#[test]
fn difficulty_of_each_block_is_fixed() {
    let mut history = Mmr::new(0, vec![]).unwrap();
    history.push(Mmr::leaf(&early_checkpoint())).unwrap();
    let mut chain = Chain::new(Network::Testnet4, early_checkpoint(), history).unwrap();
    let mut min_difficulty_count = 0;
    for height in 78611..=LAST_HEIGHT {
        let raw = header(height);
        let bits = header_of(&raw).bits.to_consensus();
        for other in [MIN_BITS, chain.tip().period_bits, chain.tip().bits] {
            if other != bits {
                let mut changed = raw;
                changed[72..76].copy_from_slice(&other.to_le_bytes());
                let result = chain.push(&changed);
                assert_eq!(result, Err(Error::HeaderBitsIsIncorrect), "{height}");
            }
        }
        chain.push(&raw).unwrap();
        min_difficulty_count += u32::from(bits == MIN_BITS);
    }
    // Both kinds of blocks are common.
    assert_eq!(min_difficulty_count, 1746);
}

#[test]
fn replace_1000_blocks_across_a_difficulty_adjustment() {
    let fork = LAST_HEIGHT - 1001;
    let headers: Vec<_> = (78611..=fork).map(header).collect();
    let relayer = Relayer::new(Network::Testnet4, early_checkpoint()).appended(&headers);
    let old = (fork + 1..LAST_HEIGHT).fold(relayer, |old, height| {
        old.appended(&[sibling(old.tip(), height)])
    });
    let headers: Vec<_> = (fork + 1..=LAST_HEIGHT).map(header).collect();
    // The work is the same.
    old.switch(fork, &headers[..1000])
        .0
        .run(failed(Error::ChainworkIsNotGreater));
    let (tx, new) = old.switch(fork, &headers);
    println!("replace 1000 blocks of testnet4: {} cycles", tx.run(Passed));
    assert_eq!(new.tip().period_bits, NEXT_PERIOD_BITS);
}

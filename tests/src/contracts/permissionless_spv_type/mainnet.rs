//! Tests with the headers of the Bitcoin mainnet.

use bitcoin::{hashes::Hash as _, pow::Work};
use permissionless_spv_core::{Chain, Context as BlockContext, Error, Mmr, Network};

use super::{relayer::*, *};

const MAIN_CHAIN: &str = "main-chain/headers/continuous/case-0822528_0830592";

fn load(dir: &str, height: u32) -> HeaderBytes {
    let path = utilities::find_bin_file(dir, &format!("{height:07}.bin"));
    std::fs::read(path).unwrap().try_into().unwrap()
}

fn main_chain(heights: std::ops::RangeInclusive<u32>) -> Vec<HeaderBytes> {
    heights.map(|height| load(MAIN_CHAIN, height)).collect()
}

/// The total work up to the end of a difficulty period, it's calculated by a full node.
fn chainwork(height: u32) -> [u8; 32] {
    let path = utilities::find_bin_file("main-chain/chainwork", &format!("{height:07}.bin"));
    let mut bytes: [u8; 32] = std::fs::read(path).unwrap().try_into().unwrap();
    bytes.reverse();
    bytes
}

/// The checkpoint has to be in the difficulty period which starts from the block 822528.
fn relayer_from(height: u32) -> Relayer {
    let last = load("main-chain/headers/diff-change", 822_527);
    let headers = main_chain(822_528..=height);
    let period_start = header_of(&headers[0]);
    let work = headers
        .iter()
        .fold(Work::from_le_bytes(chainwork(822_527)), |work, raw| {
            work + header_of(raw).work()
        });
    let mut last_times = [0; 11];
    for (time, raw) in last_times.iter_mut().zip(&headers[headers.len() - 11..]) {
        *time = header_of(raw).time;
    }
    let tip = header_of(headers.last().unwrap());
    let checkpoint = BlockContext {
        height,
        block_hash: tip.block_hash().to_byte_array(),
        chainwork: work.to_le_bytes(),
        bits: tip.bits.to_consensus(),
        period_bits: tip.bits.to_consensus(),
        prev_period_bits: header_of(&last).bits.to_consensus(),
        period_start_time: period_start.time,
        last_times,
    };
    Relayer::new(Network::Mainnet, checkpoint)
}

#[test]
fn append_across_difficulty_adjustments() {
    let mut relayer = relayer_from(824_500);
    // The first adjustment is in the middle of the headers, and the second one is at the end.
    for (start, end) in [(824_501, 824_600), (824_601, 826_559), (826_560, 826_560)] {
        for start in (start..=end).step_by(400) {
            let headers = main_chain(start..=end.min(start + 399));
            let (tx, new) = relayer.append(&headers);
            let cycles = tx.run(Passed);
            println!("append {} headers: {cycles} cycles", headers.len());
            relayer = new;
        }
    }
    assert_ne!(relayer.blocks[42].bits, relayer.blocks[44].bits);
    for height in [824_543, 824_544] {
        let block = &relayer.blocks[relayer.index_of(height)];
        assert_eq!(block.chainwork, chainwork(height), "height: {height}");
    }
}

#[test]
fn difficulty_can_not_be_changed() {
    // The first block of the period uses the previous difficulty.
    let relayer = relayer_from(824_542);
    let headers = main_chain(824_543..=824_544);
    let mut changed = headers.clone();
    changed[1][72..76].copy_from_slice(&headers[0][72..76]);
    relayer
        .append(&changed)
        .0
        .run(TypeFailed(code::core(Error::HeaderBitsIsIncorrect)));
    relayer.append(&headers).0.run(Passed);
}

#[test]
fn chain_is_unchanged_after_an_error() {
    // The next block is the first one of a difficulty period.
    let relayer = relayer_from(824_543);
    let mut history = Mmr::new(0, vec![]).unwrap();
    history.push(Mmr::leaf(relayer.tip())).unwrap();
    let mut chain = Chain::new(Network::Mainnet, relayer.tip().clone(), history).unwrap();
    let original = chain.clone();

    let header = main_chain(824_544..=824_544)[0];
    for (at, err) in [
        (4, Error::HeaderPrevHashIsIncorrect),
        (72, Error::HeaderBitsIsIncorrect),
        (79, Error::HeaderPowIsInvalid),
    ] {
        let mut invalid = header;
        invalid[at] ^= 1;
        assert_eq!(chain.push(&invalid), Err(err));
        assert_eq!(chain, original);
    }

    chain.push(&header).unwrap();
    assert_eq!(*chain.tip(), *relayer.appended(&[header]).tip());
    assert_ne!(chain.tip().bits, original.tip().bits);
}

#[test]
fn headers_can_not_be_forged() {
    let relayer = relayer_from(823_000);
    let mut headers = main_chain(823_001..=823_001);
    headers[0][79] ^= 1;
    relayer
        .append(&headers)
        .0
        .run(TypeFailed(code::core(Error::HeaderPowIsInvalid)));
}

#[test]
fn switch_from_a_real_stale_block() {
    // The other stale header in the test data is in the main chain, so it's not used.
    let stale_height = 823_226;
    let fork_height = stale_height - 1;
    let stale = load("main-chain/headers/stale", stale_height);

    // Follow the stale block, then switch back.
    let (tx, relayer) = relayer_from(823_200)
        .appended(&main_chain(823_201..=fork_height))
        .append(&[stale]);
    tx.run(Passed);
    relayer
        .switch(fork_height, &main_chain(stale_height..=stale_height))
        .0
        .run(TypeFailed(code::core(Error::ChainworkIsNotGreater)));
    let headers = main_chain(stale_height..=stale_height + 1);
    let (tx, relayer) = relayer.switch(fork_height, &headers);
    tx.run(Passed);
    assert_eq!(relayer.guard.recent_fork_heights[7], fork_height);
    relayer
        .append(&main_chain(stale_height + 2..=stale_height + 5))
        .0
        .run(Passed);
}

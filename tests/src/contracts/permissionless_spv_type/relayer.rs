//! Tracks an instance off chain, and builds the transactions to update it.
//!
//! The expected states are calculated with `rust-bitcoin` rather than with the functions which are
//! used by the type script.

use bitcoin::{consensus::deserialize, hashes::Hash as _, pow::Work};
use ckb_testtool::ckb_types::{core::ScriptHashType, packed::Script, prelude::*};
use permissionless_spv_core::{
    Context, Guard, Head, Mmr, Network, Rules, SpvTypeArgs, HEADER_SIZE, MODE_SNAPSHOT, MODE_STATE,
};

use super::*;

pub type HeaderBytes = [u8; HEADER_SIZE];

pub const REGTEST_BITS: u32 = 0x207f_ffff;

#[derive(Clone)]
pub struct Relayer {
    pub rules: Rules,
    pub uid: [u8; 32],
    /// The current chain, starts from the checkpoint.
    pub blocks: Vec<Context>,
    pub guard: Guard,
    /// Uses a lock which always passes, so all checks are done by the type script.
    pub without_lock: bool,
}

pub fn since_of(headers: &[HeaderBytes]) -> u64 {
    let time = headers.iter().map(|raw| header_of(raw).time).max().unwrap();
    (0b010 << 61) | u64::from(time - 7200)
}

pub fn header_of(raw: &HeaderBytes) -> bitcoin::block::Header {
    deserialize(raw).unwrap()
}

/// Calculates the context of the next block, doesn't check anything.
pub fn next_context(prev: &Context, raw: &HeaderBytes) -> Context {
    let header = header_of(raw);
    let height = prev.height + 1;
    let bits = header.bits.to_consensus();
    let is_first = height % 2016 == 0;
    let mut last_times = [0; 11];
    last_times[..10].copy_from_slice(&prev.last_times[1..]);
    last_times[10] = header.time;
    Context {
        height,
        block_hash: header.block_hash().to_byte_array(),
        chainwork: (Work::from_le_bytes(prev.chainwork) + header.work()).to_le_bytes(),
        bits,
        period_bits: if is_first { bits } else { prev.period_bits },
        prev_period_bits: if is_first {
            prev.period_bits
        } else {
            prev.prev_period_bits
        },
        period_start_time: if is_first {
            header.time
        } else {
            prev.period_start_time
        },
        last_times,
    }
}

pub fn raw_header(prev_hash: [u8; 32], salt: u8, time: u32, bits: u32, nonce: u32) -> HeaderBytes {
    let mut raw = [0; HEADER_SIZE];
    raw[..4].copy_from_slice(&4u32.to_le_bytes());
    raw[4..36].copy_from_slice(&prev_hash);
    raw[36..68].copy_from_slice(&[salt; 32]);
    raw[68..72].copy_from_slice(&time.to_le_bytes());
    raw[72..76].copy_from_slice(&bits.to_le_bytes());
    raw[76..].copy_from_slice(&nonce.to_le_bytes());
    raw
}

/// Finds a header whose proof of work is valid or not.
pub fn mine_with(prev_hash: [u8; 32], salt: u8, time: u32, bits: u32, valid: bool) -> HeaderBytes {
    (0..)
        .map(|nonce| raw_header(prev_hash, salt, time, bits, nonce))
        .find(|raw| {
            let hash = header_of(raw).block_hash().to_byte_array();
            // It's enough for the target of regtest: 0x7fffff00..00.
            (hash[31] < 0x7f) == valid
        })
        .unwrap()
}

pub fn mine(prev: &Context, salt: u8, time: u32) -> HeaderBytes {
    mine_with(prev.block_hash, salt, time, REGTEST_BITS, true)
}

impl Relayer {
    pub fn new(network: Network, checkpoint: Context) -> Self {
        Self {
            rules: Rules {
                network: network as u8,
                snapshot_retention: 100,
                lock_code_hash: blake2b_256(lock_code()),
                lock_hash_type: ScriptHashType::Data1 as u8,
                checkpoint: checkpoint.clone(),
            },
            uid: [7; 32],
            blocks: vec![checkpoint],
            guard: Guard {
                generation: 0,
                recent_fork_heights: [0; 8],
            },
            without_lock: false,
        }
    }

    /// The first block of a difficulty period is the 6th block after the checkpoint.
    pub fn regtest() -> Self {
        let mut last_times = [0; 11];
        for (index, time) in last_times.iter_mut().enumerate() {
            *time = 1_700_000_000 + 600 * index as u32;
        }
        let mut chainwork = [0; 32];
        chainwork[..2].copy_from_slice(&[0xf0, 0xff]);
        let checkpoint = Context {
            height: 2010,
            block_hash: [9; 32],
            chainwork,
            bits: REGTEST_BITS,
            period_bits: REGTEST_BITS,
            prev_period_bits: 0x1234,
            period_start_time: 1_600_000_000,
            last_times,
        };
        Self::new(Network::Regtest, checkpoint)
    }

    /// Starts from a block without enough blocks before it.
    pub fn regtest_from(height: u32, times: &[u32]) -> Self {
        let mut checkpoint = Self::regtest().rules.checkpoint;
        checkpoint.height = height;
        checkpoint.last_times = [0; 11];
        checkpoint.last_times[11 - times.len()..].copy_from_slice(times);
        Self::new(Network::Regtest, checkpoint)
    }

    /// Appends some blocks without a transaction.
    pub fn with_blocks(count: usize) -> Self {
        let relayer = Self::regtest();
        let headers = relayer.mine(relayer.tip().height, count, 0);
        relayer.appended(&headers)
    }

    pub fn without_lock(mut self) -> Self {
        self.without_lock = true;
        self
    }

    pub fn tip(&self) -> &Context {
        self.blocks.last().unwrap()
    }

    pub fn index_of(&self, height: u32) -> usize {
        (height - self.rules.checkpoint.height) as usize
    }

    /// Mines blocks after the block at the height.
    pub fn mine(&self, height: u32, count: usize, salt: u8) -> Vec<HeaderBytes> {
        let mut prev = self.blocks[self.index_of(height)].clone();
        (0..count)
            .map(|_| {
                let header = mine(&prev, salt, prev.last_times[10] + 600);
                prev = next_context(&prev, &header);
                header
            })
            .collect()
    }

    fn mmr(blocks: &[Context]) -> Mmr {
        let mut mmr = Mmr::new(0, vec![]).unwrap();
        for block in blocks {
            mmr.push(Mmr::leaf(block)).unwrap();
        }
        mmr
    }

    pub fn head(&self) -> Head {
        Head {
            generation: self.guard.generation,
            context: self.tip().clone(),
            history_root: Self::mmr(&self.blocks).root(),
        }
    }

    pub fn appended(&self, headers: &[HeaderBytes]) -> Self {
        let mut new = self.clone();
        for header in headers {
            let next = next_context(new.tip(), header);
            new.blocks.push(next);
        }
        new
    }

    pub fn switched(&self, fork_height: u32, headers: &[HeaderBytes]) -> Self {
        let mut new = self.clone();
        new.blocks.truncate(self.index_of(fork_height) + 1);
        new.guard.generation += 1;
        new.guard.recent_fork_heights.rotate_left(1);
        new.guard.recent_fork_heights[7] = fork_height;
        new.appended(headers)
    }

    pub fn type_script(&self, mode: u8) -> Script {
        let args = SpvTypeArgs {
            mode,
            uid: self.uid,
            rules_hash: self.rules.hash(),
        };
        script(&type_code(), ScriptHashType::Data1, &args.to_bytes())
    }

    pub fn lock_script(&self) -> Script {
        if self.without_lock {
            return owner_lock();
        }
        let state_id = self.type_script(MODE_STATE).calc_script_hash();
        script(&lock_code(), ScriptHashType::Data1, state_id.as_slice())
    }

    pub fn head_cell(&self) -> Cell {
        Cell {
            lock: self.lock_script(),
            type_: Some(self.type_script(MODE_STATE)),
            capacity: HEAD_CAP,
            data: self.head().to_bytes().to_vec(),
        }
    }

    pub fn guard_cell(&self) -> Cell {
        Cell {
            capacity: GUARD_CAP,
            data: self.guard.to_bytes().to_vec(),
            ..self.head_cell()
        }
    }

    pub fn snapshot_cell(&self) -> Cell {
        Cell {
            lock: owner_lock(),
            type_: Some(self.type_script(MODE_SNAPSHOT)),
            capacity: SNAPSHOT_CAP,
            data: self.head().snapshot().to_bytes().to_vec(),
        }
    }

    pub fn append_proof(&self, headers: &[HeaderBytes]) -> Vec<u8> {
        let peaks = Self::mmr(&self.blocks).peaks().concat();
        [&self.rules.to_bytes()[..], &peaks, &headers.concat()].concat()
    }

    pub fn switch_proof(&self, fork_height: u32, headers: &[HeaderBytes]) -> Vec<u8> {
        let index = self.index_of(fork_height);
        let old_leaves: Vec<_> = self.blocks[index + 1..].iter().map(Mmr::leaf).collect();
        [
            &self.rules.to_bytes()[..],
            &self.blocks[index].to_bytes(),
            &Self::mmr(&self.blocks[..index]).peaks().concat(),
            &old_leaves.concat(),
            &headers.concat(),
        ]
        .concat()
    }

    /// The head cell is the first input and the first output.
    pub fn append(&self, headers: &[HeaderBytes]) -> (Tx, Self) {
        let new = self.appended(headers);
        let head = Input {
            cell: self.head_cell(),
            since: since_of(headers),
        };
        let tx = Tx {
            inputs: vec![head, Cell::owner().into()],
            outputs: vec![new.head_cell(), Cell::change(CHANGE_CAP)],
            witnesses: vec![(0, Some(self.append_proof(headers)), None)],
            ..Default::default()
        };
        (tx, new)
    }

    /// The head cell is the first one, and the guard cell is the second one.
    pub fn switch(&self, fork_height: u32, headers: &[HeaderBytes]) -> (Tx, Self) {
        let new = self.switched(fork_height, headers);
        let head = Input {
            cell: self.head_cell(),
            since: since_of(headers),
        };
        let tx = Tx {
            inputs: vec![head, self.guard_cell().into(), Cell::owner().into()],
            outputs: vec![new.head_cell(), new.guard_cell(), Cell::change(CHANGE_CAP)],
            witnesses: vec![(0, Some(self.switch_proof(fork_height, headers)), None)],
            ..Default::default()
        };
        (tx, new)
    }
}

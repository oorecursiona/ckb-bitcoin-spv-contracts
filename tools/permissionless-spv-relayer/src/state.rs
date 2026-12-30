//! The state of an instance.

use std::cmp::Ordering;

use anyhow::{anyhow, bail, ensure, Context as _, Result};
use ckb_types::{
    packed::{Byte32, CellOutput, Script, WitnessArgs},
    prelude::*,
};
use permissionless_spv_core::{
    create, Chain, Context, Guard, Head, Mmr, Network, Rules, HEADER_SIZE, ROLE_GUARD, ROLE_HEAD,
};
use serde::Serialize;

use crate::{
    bitcoin::{Bitcoin, RawHeader},
    ckb::{Ckb, LiveCell},
    instance::Instance,
};

pub fn core<T>(result: permissionless_spv_core::Result<T>) -> Result<T> {
    result.map_err(|err| anyhow!("rejected by the rules: {err:?}"))
}

/// The contexts of all blocks in the current chain, starts from the checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocks {
    network: Network,
    blocks: Vec<Context>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitReason {
    /// The best chain of the Bitcoin node is a part of the current chain.
    Behind,
    /// The best chain of the Bitcoin node is another one, which has less work.
    LessWork,
    /// The best chain of the Bitcoin node is another one, which has the same work.
    EqualWork,
}

/// What to do to follow the best chain of a Bitcoin node.
#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    UpToDate,
    /// The tip is not the one of the Bitcoin node, but there is nothing to submit yet.
    Wait(WaitReason),
    Append {
        headers: Vec<RawHeader>,
    },
    Switch {
        fork_height: u32,
        headers: Vec<RawHeader>,
    },
}

impl Blocks {
    pub fn new(rules: &Rules) -> Result<Self> {
        Ok(Self {
            network: core(Network::try_from(rules.network))?,
            blocks: vec![rules.checkpoint.clone()],
        })
    }

    pub fn tip(&self) -> &Context {
        &self.blocks[self.blocks.len() - 1]
    }

    pub fn count(&self) -> usize {
        self.blocks.len()
    }

    fn index_of(&self, height: u32) -> Result<usize> {
        height
            .checked_sub(self.blocks[0].height)
            .map(|index| index as usize)
            .filter(|index| *index < self.blocks.len())
            .with_context(|| format!("the block {height} is not in the current chain"))
    }

    fn history(blocks: &[Context]) -> Result<Mmr> {
        let mut history = core(Mmr::new(0, Vec::new()))?;
        for block in blocks {
            core(history.push(Mmr::leaf(block)))?;
        }
        Ok(history)
    }

    pub fn history_root(&self) -> Result<[u8; 32]> {
        Ok(Self::history(&self.blocks)?.root())
    }

    /// Replaces all blocks after the fork block.
    pub fn replace(&mut self, fork_height: u32, headers: &[RawHeader]) -> Result<()> {
        let fork = self.index_of(fork_height)?;
        let kept = &self.blocks[..=fork];
        let history = Self::history(kept)?;
        let mut chain = core(Chain::new(self.network, self.blocks[fork].clone(), history))?;
        let mut blocks = kept.to_vec();
        for header in headers {
            core(chain.push(header))?;
            blocks.push(chain.tip().clone());
        }
        self.blocks = blocks;
        Ok(())
    }

    pub fn append_proof(&self, headers: &[RawHeader]) -> Result<Vec<u8>> {
        let history = Self::history(&self.blocks)?;
        Ok([history.peaks().concat(), headers.concat()].concat())
    }

    pub fn switch_proof(&self, fork_height: u32, headers: &[RawHeader]) -> Result<Vec<u8>> {
        let fork = self.index_of(fork_height)?;
        let before = Self::history(&self.blocks[..fork])?;
        let leaves: Vec<_> = self.blocks[fork + 1..].iter().map(Mmr::leaf).collect();
        Ok([
            self.blocks[fork].to_bytes().to_vec(),
            before.peaks().concat(),
            leaves.concat(),
            headers.concat(),
        ]
        .concat())
    }

    /// Applies the proof of a transaction which is already on the chain.
    fn apply(&mut self, is_switch: bool, proof: &[u8]) -> Result<()> {
        let (fork_height, hashes_offset, hashes_count) = if is_switch {
            let fork = proof
                .get(..Context::SIZE)
                .context("the proof is malformed")?;
            let height = core(Context::from_slice(fork))?.height;
            let fork = self.index_of(height)?;
            let count = fork.count_ones() as usize + self.blocks.len() - 1 - fork;
            (height, Context::SIZE, count)
        } else {
            (
                self.tip().height,
                0,
                self.blocks.len().count_ones() as usize,
            )
        };
        let headers = proof
            .get(hashes_offset + hashes_count * 32..)
            .filter(|headers| headers.len() % HEADER_SIZE == 0)
            .context("the proof is malformed")?;
        let headers: Vec<RawHeader> = headers
            .chunks_exact(HEADER_SIZE)
            .map(RawHeader::try_from)
            .collect::<Result<_, _>>()?;
        self.replace(fork_height, &headers)
    }

    /// Finds the last common block, whose height is not greater than `max_height`.
    ///
    /// If the chain is changed at the same time, the result could be wrong, then the headers after it
    /// are rejected.
    fn find_fork(&self, bitcoin: &dyn Bitcoin, max_height: u32) -> Result<u32> {
        let is_common = |height| -> Result<bool> {
            Ok(bitcoin.block_hash(height)? == self.blocks[self.index_of(height)?].block_hash)
        };
        // There is no fork in most cases.
        if is_common(max_height)? {
            return Ok(max_height);
        }
        let mut common = self.blocks[0].height;
        ensure!(
            is_common(common)?,
            "the checkpoint is not in the best chain of the Bitcoin node"
        );
        let mut different = max_height;
        while different - common > 1 {
            let middle = common + (different - common) / 2;
            if is_common(middle)? {
                common = middle;
            } else {
                different = middle;
            }
        }
        Ok(common)
    }

    /// Compares with the best chain of the Bitcoin node. Also returns the height of its tip, since the
    /// plan is only for that height, and there could be new blocks at any time.
    pub fn plan(&self, bitcoin: &dyn Bitcoin, max_headers: u32) -> Result<(u32, Plan)> {
        let best = bitcoin.tip_height()?;
        Ok((best, self.plan_for(bitcoin, best, max_headers)?))
    }

    fn plan_for(&self, bitcoin: &dyn Bitcoin, best: u32, max_headers: u32) -> Result<Plan> {
        let tip = self.tip().height;
        let checkpoint = self.blocks[0].height;
        ensure!(
            best >= checkpoint,
            "the Bitcoin node has not reached the checkpoint {checkpoint}"
        );
        let fork_height = self.find_fork(bitcoin, tip.min(best))?;
        if fork_height == best {
            return Ok(if best == tip {
                Plan::UpToDate
            } else {
                Plan::Wait(WaitReason::Behind)
            });
        }
        let headers = bitcoin.headers(fork_height + 1, max_headers.min(best - fork_height))?;
        if fork_height == tip {
            return Ok(Plan::Append { headers });
        }
        // Nodes keep the first one if two chains have the same work, so they could be on different
        // chains until the next block.
        let is_whole_chain = headers.len() as u32 == best - fork_height;
        if is_whole_chain {
            let mut other = self.clone();
            other.replace(fork_height, &headers)?;
            match other.compare_work(self) {
                Ordering::Less => return Ok(Plan::Wait(WaitReason::LessWork)),
                Ordering::Equal => return Ok(Plan::Wait(WaitReason::EqualWork)),
                Ordering::Greater => {}
            }
        }
        Ok(Plan::Switch {
            fork_height,
            headers,
        })
    }

    fn compare_work(&self, other: &Self) -> Ordering {
        // Little-endian integers.
        let (work, other) = (&self.tip().chainwork, &other.tip().chainwork);
        work.iter().rev().cmp(other.iter().rev())
    }
}

pub struct State {
    pub head_cell: LiveCell,
    pub guard_cell: LiveCell,
    pub head: Head,
    pub guard: Guard,
    pub blocks: Blocks,
}

/// An update of the head cell which is on the chain.
struct Update {
    head: Head,
    witness: Vec<u8>,
}

impl State {
    /// Restores the state from the transactions which updated the head cell, so it doesn't matter
    /// who sent them.
    pub fn load(ckb: &Ckb, instance: &Instance) -> Result<Self> {
        let type_ = instance.state_type()?;
        let (head_cell, guard_cell) = find_cells(ckb, instance)?;
        let head = core(Head::from_slice(&head_cell.data))?;
        let guard = core(Guard::from_slice(&guard_cell.data))?;

        // From the latest one to the oldest one.
        let mut updates = Vec::new();
        let mut hash = head_cell.out_point.tx_hash();
        let created = loop {
            let (update, prev_hash) = load_update(ckb, &type_, &hash)?;
            match prev_hash {
                Some(prev_hash) => hash = prev_hash,
                None => break update.head,
            }
            updates.push(update);
        };

        let rules = instance.rules()?;
        ensure!(
            created == core(create(&rules))?.0,
            "the instance was not created with the rules"
        );
        let mut blocks = Blocks::new(&rules)?;
        let mut prev = created;
        for update in updates.into_iter().rev() {
            let proof = update
                .witness
                .strip_prefix(&rules.to_bytes())
                .context("the witness doesn't start with the rules")?;
            blocks.apply(update.head.generation != prev.generation, proof)?;
            ensure!(
                *blocks.tip() == update.head.context
                    && blocks.history_root()? == update.head.history_root,
                "failed to restore the state at the height {}",
                update.head.context.height
            );
            prev = update.head;
        }
        Ok(Self {
            head_cell,
            guard_cell,
            head,
            guard,
            blocks,
        })
    }
}

/// Finds the live head cell and the live guard cell.
pub fn find_cells(ckb: &Ckb, instance: &Instance) -> Result<(LiveCell, LiveCell)> {
    let cells = ckb.cells_by_type(&instance.state_type()?)?;
    let find = |role| {
        let mut found = cells
            .iter()
            .filter(|cell| cell.data.first() == Some(&role))
            .cloned();
        match (found.next(), found.next()) {
            (Some(cell), None) => Ok(cell),
            _ => bail!("there should be exactly one cell whose role is {role}"),
        }
    };
    Ok((find(ROLE_HEAD)?, find(ROLE_GUARD)?))
}

fn is_state(output: &CellOutput, type_: &Script) -> bool {
    output.type_().to_opt().as_ref() == Some(type_)
}

/// Returns the update, and the hash of the previous transaction which updated the head cell.
///
/// If the instance is created in the transaction, there is no previous one, and no witness.
fn load_update(ckb: &Ckb, type_: &Script, hash: &Byte32) -> Result<(Update, Option<Byte32>)> {
    let tx = ckb.transaction(hash)?;
    let head = tx
        .outputs_with_data_iter()
        .find(|(output, data)| is_state(output, type_) && data.first() == Some(&ROLE_HEAD))
        .context("no head cell in the outputs")?;
    let head = core(Head::from_slice(&head.1))?;

    // The witness is at the first input which uses the type script.
    let mut witness = None;
    for (index, out_point) in tx.input_pts_iter().enumerate() {
        let prev = ckb.transaction(&out_point.tx_hash())?;
        let (output, data) = prev
            .output_with_data(out_point.index().unpack())
            .context("the previous output is not found")?;
        if !is_state(&output, type_) {
            continue;
        }
        if witness.is_none() {
            let raw = tx.witnesses().get(index).context("no witness")?;
            let input_type = WitnessArgs::from_slice(&raw.raw_data())?.input_type();
            witness = input_type.to_opt().map(|bytes| bytes.raw_data().to_vec());
        }
        if data.first() == Some(&ROLE_HEAD) {
            let witness = witness.context("no witness")?;
            return Ok((Update { head, witness }, Some(out_point.tx_hash())));
        }
    }
    let witness = Vec::new();
    Ok((Update { head, witness }, None))
}

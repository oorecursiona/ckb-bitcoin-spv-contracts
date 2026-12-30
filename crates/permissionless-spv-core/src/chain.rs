use primitive_types::U256;

use crate::{
    pow::{work_from_target, Header},
    Context, Error, Hash, Mmr, Network, Result, HEADER_SIZE, RETARGET_INTERVAL,
};

/// The tip of a chain, and the history of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chain {
    network: Network,
    tip: Context,
    history: Mmr,
    chainwork: U256,
    // The target and the work of the bits of the tip, they are the same in most cases.
    target: U256,
    work: U256,
}

impl Chain {
    /// The tip has to be the last leaf of the history.
    pub fn new(network: Network, tip: Context, history: Mmr) -> Result<Self> {
        let target = network
            .target(tip.bits)?
            .ok_or(Error::CheckpointIsInvalid)?;
        Ok(Self {
            network,
            chainwork: U256::from_little_endian(&tip.chainwork),
            tip,
            history,
            target,
            work: work_from_target(target),
        })
    }

    pub fn tip(&self) -> &Context {
        &self.tip
    }

    pub fn history(&self) -> &Mmr {
        &self.history
    }

    pub(crate) fn chainwork(&self) -> U256 {
        self.chainwork
    }

    /// Appends a block, returns the leaf of it.
    ///
    /// Nothing is changed if an error is returned.
    pub fn push(&mut self, raw_header: &[u8; HEADER_SIZE]) -> Result<Hash> {
        let header = Header::new(raw_header);
        let height = self.tip.height.checked_add(1).ok_or(Error::Overflow)?;

        if header.prev_hash() != self.tip.block_hash {
            return Err(Error::HeaderPrevHashIsIncorrect);
        }

        let bits = self.network.next_bits(&self.tip, self.target, height)?;
        if header.bits() != bits {
            return Err(Error::HeaderBitsIsIncorrect);
        }
        let (target, work) = if bits == self.tip.bits {
            (self.target, self.work)
        } else {
            let target = self.network.target(bits)?.ok_or(Error::Overflow)?;
            (target, work_from_target(target))
        };

        let block_hash = header.hash();
        if U256::from_little_endian(&block_hash) > target {
            return Err(Error::HeaderPowIsInvalid);
        }

        let time = header.time();
        if time <= self.tip.median_time_past() {
            return Err(Error::HeaderTimeIsTooOld);
        }

        let chainwork = self.chainwork.checked_add(work).ok_or(Error::Overflow)?;

        let mut tip = self.tip.clone();
        if height % RETARGET_INTERVAL == 0 {
            tip.prev_period_bits = tip.bits;
            tip.period_start_time = time;
        }
        tip.height = height;
        tip.block_hash = block_hash;
        chainwork.to_little_endian(&mut tip.chainwork);
        tip.bits = bits;
        tip.last_times.rotate_left(1);
        if let Some(last) = tip.last_times.last_mut() {
            *last = time;
        }
        let leaf = Mmr::leaf(&tip);

        // This is the last step which could fail, and it changes nothing if it fails.
        self.history.push(leaf)?;
        self.tip = tip;
        self.chainwork = chainwork;
        self.target = target;
        self.work = work;
        Ok(leaf)
    }
}

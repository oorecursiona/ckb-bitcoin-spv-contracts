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
    // The target and the work of `tip.period_bits`, most blocks use them.
    period_target: U256,
    period_work: U256,
}

impl Chain {
    /// The tip has to be the last leaf of the history.
    ///
    /// Returns an error if the bits of the tip are inconsistent, the other fields are not checked.
    pub fn new(network: Network, tip: Context, history: Mmr) -> Result<Self> {
        let period_target = network.period_target(&tip)?;
        Ok(Self {
            network,
            chainwork: U256::from_little_endian(&tip.chainwork),
            tip,
            history,
            period_target,
            period_work: work_from_target(period_target),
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

        let time = header.time();
        let bits = self
            .network
            .next_bits(&self.tip, self.period_target, height, time)?;
        if header.bits() != bits {
            return Err(Error::HeaderBitsIsIncorrect);
        }
        let (target, work) = if bits == self.tip.period_bits {
            (self.period_target, self.period_work)
        } else {
            let target = self.network.target(bits)?.ok_or(Error::Overflow)?;
            (target, work_from_target(target))
        };

        let block_hash = header.hash();
        if U256::from_little_endian(&block_hash) > target {
            return Err(Error::HeaderPowIsInvalid);
        }

        if time <= self.tip.median_time_past() {
            return Err(Error::HeaderTimeIsTooOld);
        }
        if self.network.is_time_warped(&self.tip, height, time) {
            return Err(Error::HeaderTimeIsWarped);
        }

        let chainwork = self.chainwork.checked_add(work).ok_or(Error::Overflow)?;

        let mut tip = self.tip.clone();
        let is_new_period = height % RETARGET_INTERVAL == 0;
        if is_new_period {
            tip.prev_period_bits = tip.period_bits;
            tip.period_bits = bits;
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
        if is_new_period {
            self.period_target = target;
            self.period_work = work;
        }
        Ok(leaf)
    }
}

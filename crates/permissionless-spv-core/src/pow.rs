//! Proof of work and difficulty, follows `pow.cpp` and `arith_uint256.cpp` of Bitcoin Core.

use bitcoin_hashes::{sha256d, Hash as _};
use primitive_types::U256;

use crate::{Context, Error, Hash, Result};

pub const HEADER_SIZE: usize = 80;
/// The difficulty is adjusted every 2016 blocks.
pub const RETARGET_INTERVAL: u32 = 2016;

const RETARGET_TIMESPAN: i64 = 14 * 24 * 60 * 60;

/// Testnet4: a block has to use the minimum difficulty if its time is greater than the time of the
/// previous block by more than this, except for the first block of a difficulty period.
const MIN_DIFFICULTY_GAP: u32 = 20 * 60;
/// Testnet4: the first block of a difficulty period can't be earlier than the previous block by more
/// than this.
const MAX_TIMEWARP: u32 = 600;

/// Testnet3 is not supported: its difficulty depends on the last block of a period, which could use
/// the minimum difficulty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    Mainnet = 0,
    /// The signatures of blocks are not checked.
    Signet = 1,
    /// Blocks can be mined at no cost, so it's for testing only.
    Regtest = 2,
    /// With the rules of BIP 94.
    Testnet4 = 3,
}

impl TryFrom<u8> for Network {
    type Error = Error;

    fn try_from(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Mainnet),
            1 => Ok(Self::Signet),
            2 => Ok(Self::Regtest),
            3 => Ok(Self::Testnet4),
            _ => Err(Error::NetworkIsUnknown),
        }
    }
}

impl Network {
    fn limit_bits(self) -> u32 {
        match self {
            Self::Mainnet | Self::Testnet4 => 0x1d00_ffff,
            Self::Signet => 0x1e03_77ae,
            Self::Regtest => 0x207f_ffff,
        }
    }

    fn limit(self) -> Result<U256> {
        target_from_bits(self.limit_bits()).ok_or(Error::Overflow)
    }

    /// Returns `None` if the bits is invalid, or the target is above the limit.
    pub(crate) fn target(self, bits: u32) -> Result<Option<U256>> {
        let limit = self.limit()?;
        Ok(target_from_bits(bits).filter(|target| *target <= limit))
    }

    /// Returns the target of `period_bits`, and checks that the bits of the block follow from it.
    pub(crate) fn period_target(self, context: &Context) -> Result<U256> {
        let [.., prev_time, time] = context.last_times;
        let bits = if context.height % RETARGET_INTERVAL == 0 {
            context.period_bits
        } else {
            self.bits_in_period(context.period_bits, prev_time, time)
        };
        self.target(context.period_bits)?
            .filter(|_| context.bits == bits)
            .ok_or(Error::CheckpointIsInvalid)
    }

    /// Returns the bits of a block which isn't the first one of its difficulty period.
    fn bits_in_period(self, period_bits: u32, prev_time: u32, time: u32) -> u32 {
        let is_late = u64::from(time) > u64::from(prev_time) + u64::from(MIN_DIFFICULTY_GAP);
        if self == Self::Testnet4 && is_late {
            self.limit_bits()
        } else {
            period_bits
        }
    }

    /// Calculates the bits of the next block from its height and its time.
    ///
    /// `period_target` is the target of `tip.period_bits`.
    pub(crate) fn next_bits(
        self,
        tip: &Context,
        period_target: U256,
        height: u32,
        time: u32,
    ) -> Result<u32> {
        if height % RETARGET_INTERVAL != 0 {
            return Ok(self.bits_in_period(tip.period_bits, tip.time(), time));
        }
        if self == Self::Regtest {
            return Ok(tip.period_bits);
        }
        let timespan = (i64::from(tip.time()) - i64::from(tip.period_start_time))
            .clamp(RETARGET_TIMESPAN / 4, RETARGET_TIMESPAN * 4);
        // Except for testnet4, all blocks in a period have the same target. For testnet4, it has to be
        // the target of the first block.
        let target = period_target
            .checked_mul(U256::from(timespan))
            .ok_or(Error::Overflow)?
            / U256::from(RETARGET_TIMESPAN);
        if target > self.limit()? {
            Ok(self.limit_bits())
        } else {
            Ok(bits_from_target(target))
        }
    }

    /// Checks whether the first block of a difficulty period is too early.
    pub(crate) fn is_time_warped(self, tip: &Context, height: u32, time: u32) -> bool {
        self == Self::Testnet4
            && height % RETARGET_INTERVAL == 0
            && u64::from(time) + u64::from(MAX_TIMEWARP) < u64::from(tip.time())
    }
}

/// Returns `None` if the bits is zero, negative or overflowed.
fn target_from_bits(bits: u32) -> Option<U256> {
    let size = bits >> 24;
    let mantissa = bits & 0x007f_ffff;
    if bits & 0x0080_0000 != 0
        || size > 34
        || (mantissa > 0xff && size > 33)
        || (mantissa > 0xffff && size > 32)
    {
        return None;
    }
    let target = if size <= 3 {
        U256::from(mantissa >> (8 * (3 - size)))
    } else {
        U256::from(mantissa) << (8 * (size - 3))
    };
    Some(target).filter(|target| !target.is_zero())
}

fn bits_from_target(target: U256) -> u32 {
    let mut size = (target.bits() as u32).div_ceil(8);
    let mut mantissa = if size <= 3 {
        target.low_u32() << (8 * (3 - size))
    } else {
        (target >> (8 * (size - 3))).low_u32()
    };
    // The highest bit of the mantissa is the sign.
    if mantissa & 0x0080_0000 != 0 {
        mantissa >>= 8;
        size += 1;
    }
    (size << 24) | mantissa
}

/// Expected count of hashes to find a block: `2^256 / (target + 1)`.
pub(crate) fn work_from_target(target: U256) -> U256 {
    // `2^256` doesn't fit in `U256`, the targets are always less than `2^255`.
    !target / (target + 1) + 1
}

/// A Bitcoin block header.
pub(crate) struct Header<'a>(&'a [u8; HEADER_SIZE]);

impl<'a> Header<'a> {
    pub(crate) fn new(raw: &'a [u8; HEADER_SIZE]) -> Self {
        Self(raw)
    }

    pub(crate) fn hash(&self) -> Hash {
        sha256d::Hash::hash(self.0).to_byte_array()
    }

    pub(crate) fn prev_hash(&self) -> &[u8] {
        &self.0[4..36]
    }

    pub(crate) fn time(&self) -> u32 {
        self.u32(68)
    }

    pub(crate) fn bits(&self) -> u32 {
        self.u32(72)
    }

    fn u32(&self, at: usize) -> u32 {
        u32::from_le_bytes([self.0[at], self.0[at + 1], self.0[at + 2], self.0[at + 3]])
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use bitcoin::{CompactTarget, Target};

    use super::*;

    fn le(value: U256) -> [u8; 32] {
        let mut bytes = [0; 32];
        value.to_little_endian(&mut bytes);
        bytes
    }

    #[test]
    fn same_as_rust_bitcoin() {
        for size in 1..=32u32 {
            for mantissa in [1, 0x7f, 0x80, 0xff, 0x8000, 0xffff, 0x12_3456, 0x7f_ffff] {
                let bits = (size << 24) | mantissa;
                let expected = Target::from_compact(CompactTarget::from_consensus(bits));
                let Some(target) = target_from_bits(bits) else {
                    assert_eq!(expected, Target::ZERO, "bits: {bits:#x}");
                    continue;
                };
                assert_eq!(le(target), expected.to_le_bytes(), "bits: {bits:#x}");
                assert_eq!(
                    bits_from_target(target),
                    expected.to_compact_lossy().to_consensus(),
                    "bits: {bits:#x}"
                );
                if target == U256::one() {
                    // It's a special case in rust-bitcoin, but not in Bitcoin Core.
                    assert_eq!(work_from_target(target), U256::one() << 255);
                    continue;
                }
                assert_eq!(
                    le(work_from_target(target)),
                    expected.to_work().to_le_bytes(),
                    "bits: {bits:#x}"
                );
            }
        }
    }

    #[test]
    fn invalid_bits() {
        // From `arith_uint256_tests.cpp`: zero, negative and overflowed.
        for bits in [
            0,
            0x0012_3456,
            0x0100_3456,
            0x0200_0056,
            0x0300_0000,
            0x0092_3456,
            0x0492_3456,
            0x01fe_dcba,
            0xff12_3456,
            0x2300_0001,
            0x2200_0100,
            0x2101_0000,
        ] {
            assert_eq!(target_from_bits(bits), None, "bits: {bits:#x}");
        }
    }

    #[test]
    fn above_the_limit() {
        for network in [
            Network::Mainnet,
            Network::Signet,
            Network::Regtest,
            Network::Testnet4,
        ] {
            let bits = network.limit_bits();
            assert!(network.target(bits).unwrap().is_some());
            assert!(network.target(bits + 1).unwrap().is_none());
        }
    }

    // The cases in `pow_tests.cpp` of Bitcoin Core.
    #[test]
    fn next_bits() {
        for (height, start, end, bits, expected) in [
            (32255, 1261130161, 1262152739, 0x1d00ffff, 0x1d00d86a),
            // The limit.
            (2015, 1231006505, 1233061996, 0x1d00ffff, 0x1d00ffff),
            // The lower limit of the timespan.
            (68543, 1279008237, 1279297671, 0x1c05a3f4, 0x1c0168fd),
            // The upper limit of the timespan.
            (46367, 1263163443, 1269211443, 0x1c387f6f, 0x1d00e1fd),
            // The time goes backward, same as the lower limit.
            (68543, 1279008237, 1279008236, 0x1c05a3f4, 0x1c0168fd),
        ] {
            let mut tip = Context {
                height,
                block_hash: [0; 32],
                chainwork: [0; 32],
                bits,
                period_bits: bits,
                prev_period_bits: 0,
                period_start_time: start,
                last_times: [end; 11],
            };
            let target = target_from_bits(bits).unwrap();
            let next = |network: Network, tip: &Context| {
                network.next_bits(tip, target, tip.height + 1, end).unwrap()
            };
            assert_eq!(next(Network::Mainnet, &tip), expected);
            assert_eq!(next(Network::Testnet4, &tip), expected);
            assert_eq!(next(Network::Regtest, &tip), bits);
            tip.height -= 1;
            assert_eq!(next(Network::Mainnet, &tip), bits);
        }
    }

    /// Same as `GetNextWorkRequired()` in Bitcoin Core for testnet4. Blocks are `(time, bits)`, and
    /// the first one is the first block of a period.
    fn testnet4_next_bits(blocks: &[(u32, u32)], time: u32) -> u32 {
        const LIMIT: u32 = 0x1d00_ffff;
        let (last_time, last_bits) = blocks[blocks.len() - 1];
        if blocks.len() % 2016 != 0 {
            if time > last_time + 1200 {
                return LIMIT;
            }
            let mut index = blocks.len() - 1;
            while index % 2016 != 0 && blocks[index].1 == LIMIT {
                index -= 1;
            }
            return blocks[index].1;
        }
        let (first_time, first_bits) = blocks[blocks.len() - 2016];
        assert!(first_bits <= LIMIT && last_bits <= LIMIT);
        let timespan = (last_time - first_time).clamp(302_400, 4_838_400);
        let target = target_from_bits(first_bits).unwrap() * timespan / 1_209_600;
        bits_from_target(target.min(target_from_bits(LIMIT).unwrap()))
    }

    #[test]
    fn next_bits_of_testnet4() {
        let mut blocks = vec![(1_700_000_000, 0x1905_f649)];
        let mut min_difficulty_at_the_end = 0;
        let mut seed = 1u64;
        for height in 1..2016 * 8u32 {
            // From 0 to 1499 seconds, and exactly 1200 or 1201 seconds in some cases.
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let gap = match (seed >> 33) as u32 % 1600 {
                gap @ 0..=1499 => gap,
                gap => 1200 + gap % 2,
            };
            let (last_time, last_bits) = blocks[blocks.len() - 1];
            // Some periods end with the minimum difficulty.
            let gap = if height % 4032 == 2015 { 1201 } else { gap };
            let time = last_time + gap;
            let start = (blocks.len() - 1) / 2016 * 2016;
            let (period_start_time, period_bits) = blocks[start];
            let mut last_times = [0; 11];
            for (to, (time, _)) in last_times.iter_mut().rev().zip(blocks.iter().rev()) {
                *to = *time;
            }
            let tip = Context {
                height: height - 1,
                block_hash: [0; 32],
                chainwork: [0; 32],
                bits: last_bits,
                period_bits,
                prev_period_bits: 0,
                period_start_time,
                last_times,
            };
            let target = Network::Testnet4.period_target(&tip).unwrap();
            assert_eq!(Some(target), target_from_bits(period_bits));
            let bits = Network::Testnet4
                .next_bits(&tip, target, height, time)
                .unwrap();
            assert_eq!(bits, testnet4_next_bits(&blocks, time), "height: {height}");
            if height % 2016 == 0 && last_bits != period_bits {
                min_difficulty_at_the_end += 1;
            }
            blocks.push((time, bits));
        }
        assert!(min_difficulty_at_the_end > 0);
    }
}

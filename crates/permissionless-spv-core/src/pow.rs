//! Proof of work and difficulty, follows `pow.cpp` and `arith_uint256.cpp` of Bitcoin Core.

use bitcoin_hashes::{sha256d, Hash as _};
use primitive_types::U256;

use crate::{Context, Error, Hash, Result};

pub const HEADER_SIZE: usize = 80;
/// The difficulty is adjusted every 2016 blocks.
pub const RETARGET_INTERVAL: u32 = 2016;

const RETARGET_TIMESPAN: i64 = 14 * 24 * 60 * 60;

/// Testnet3 and testnet4 are not supported, since they have special rules for the difficulty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
    Mainnet = 0,
    /// The signatures of blocks are not checked.
    Signet = 1,
    /// Blocks can be mined at no cost, so it's for testing only.
    Regtest = 2,
}

impl TryFrom<u8> for Network {
    type Error = Error;

    fn try_from(value: u8) -> Result<Self> {
        match value {
            0 => Ok(Self::Mainnet),
            1 => Ok(Self::Signet),
            2 => Ok(Self::Regtest),
            _ => Err(Error::NetworkIsUnknown),
        }
    }
}

impl Network {
    fn limit_bits(self) -> u32 {
        match self {
            Self::Mainnet => 0x1d00_ffff,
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

    /// Calculates the bits of the next block, whose height is `height`.
    pub(crate) fn next_bits(self, tip: &Context, tip_target: U256, height: u32) -> Result<u32> {
        if self == Self::Regtest || height % RETARGET_INTERVAL != 0 {
            return Ok(tip.bits);
        }
        let timespan = (i64::from(tip.time()) - i64::from(tip.period_start_time))
            .clamp(RETARGET_TIMESPAN / 4, RETARGET_TIMESPAN * 4);
        let target = tip_target
            .checked_mul(U256::from(timespan))
            .ok_or(Error::Overflow)?
            / U256::from(RETARGET_TIMESPAN);
        if target > self.limit()? {
            Ok(self.limit_bits())
        } else {
            Ok(bits_from_target(target))
        }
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
        for network in [Network::Mainnet, Network::Signet, Network::Regtest] {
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
                prev_period_bits: 0,
                period_start_time: start,
                last_times: [end; 11],
            };
            let target = target_from_bits(bits).unwrap();
            let next = |network: Network, tip: &Context| {
                network.next_bits(tip, target, tip.height + 1).unwrap()
            };
            assert_eq!(next(Network::Mainnet, &tip), expected);
            assert_eq!(next(Network::Regtest, &tip), bits);
            tip.height -= 1;
            assert_eq!(next(Network::Mainnet, &tip), bits);
        }
    }
}

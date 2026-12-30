//! All structures are encoded as the concatenation of their fields, integers are little-endian.
//! This is the same as the encoding of a molecule `struct`.

use ckb_hash::blake2b_256;

use crate::{Error, Hash, Result};

/// The mode of the type script which is used by the head cell and the guard cell.
pub const MODE_STATE: u8 = 0;
/// The mode of the type script which is used by snapshot cells.
pub const MODE_SNAPSHOT: u8 = 1;

pub const ROLE_HEAD: u8 = 1;
pub const ROLE_GUARD: u8 = 2;

/// How many timestamps are required to calculate the median time past.
pub const TIMES_COUNT: usize = 11;
/// How many forks are remembered by the guard cell.
pub const FORK_HEIGHTS_COUNT: usize = 8;

/// The args of the type script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpvTypeArgs {
    pub mode: u8,
    pub uid: Hash,
    pub rules_hash: Hash,
}

/// The parameters of an instance, only their hash is stored on chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    /// See [`crate::Network`].
    pub network: u8,
    /// How many CKB blocks a snapshot cell has to be kept before its owner can destroy it.
    pub snapshot_retention: u32,
    /// The code hash and the hash type of the permissionless lock.
    pub lock_code_hash: Hash,
    pub lock_hash_type: u8,
    /// The trusted first block.
    pub checkpoint: Context,
}

/// The data of the head cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub generation: u64,
    pub context: Context,
    pub history_root: Hash,
}

/// A block, and all that is required to verify the header of the next block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    pub height: u32,
    /// In the internal byte order, which is the reverse of the order used by block explorers.
    pub block_hash: Hash,
    /// Total work of the chain, up to and including this block.
    pub chainwork: Hash,
    pub bits: u32,
    /// The bits of the first block in this difficulty period.
    ///
    /// It's different from the bits of this block only if this block uses the minimum difficulty,
    /// which is allowed by testnet4.
    pub period_bits: u32,
    pub prev_period_bits: u32,
    pub period_start_time: u32,
    /// Ordered by height, the last one is the time of this block.
    ///
    /// If there are fewer blocks since the genesis block, the first ones are not used.
    pub last_times: [u32; TIMES_COUNT],
}

/// The data of the guard cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guard {
    pub generation: u64,
    /// The last one is the fork which increased the generation to the current one.
    pub recent_fork_heights: [u32; FORK_HEIGHTS_COUNT],
}

/// The data of a snapshot cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub generation: u64,
    pub height: u32,
    pub block_hash: Hash,
    pub chainwork: Hash,
    pub bits: u32,
    pub history_root: Hash,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn new(slice: &'a [u8], size: usize) -> Result<Self> {
        if slice.len() == size {
            Ok(Self(slice))
        } else {
            Err(Error::DataIsMalformed)
        }
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        if self.0.len() < N {
            return Err(Error::DataIsMalformed);
        }
        let (field, rest) = self.0.split_at(N);
        self.0 = rest;
        field.try_into().map_err(|_| Error::DataIsMalformed)
    }

    fn u8(&mut self) -> Result<u8> {
        self.array::<1>().map(|v| v[0])
    }

    fn u32(&mut self) -> Result<u32> {
        self.array().map(u32::from_le_bytes)
    }

    fn u64(&mut self) -> Result<u64> {
        self.array().map(u64::from_le_bytes)
    }

    fn u32s<const N: usize>(&mut self) -> Result<[u32; N]> {
        let mut values = [0; N];
        for value in &mut values {
            *value = self.u32()?;
        }
        Ok(values)
    }

    fn role(&mut self, expected: u8) -> Result<()> {
        if self.u8()? == expected {
            Ok(())
        } else {
            Err(Error::RoleIsIncorrect)
        }
    }
}

struct Writer<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Writer<N> {
    fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }

    fn put(mut self, field: &[u8]) -> Self {
        let end = self.len + field.len();
        self.bytes[self.len..end].copy_from_slice(field);
        self.len = end;
        self
    }

    fn u32s(self, values: &[u32]) -> Self {
        values
            .iter()
            .fold(self, |writer, value| writer.put(&value.to_le_bytes()))
    }

    fn finish(self) -> [u8; N] {
        debug_assert_eq!(self.len, N);
        self.bytes
    }
}

impl SpvTypeArgs {
    pub const SIZE: usize = 1 + 32 + 32;

    pub fn from_slice(slice: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(slice, Self::SIZE)?;
        Ok(Self {
            mode: reader.u8()?,
            uid: reader.array()?,
            rules_hash: reader.array()?,
        })
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        Writer::new()
            .put(&[self.mode])
            .put(&self.uid)
            .put(&self.rules_hash)
            .finish()
    }
}

impl Rules {
    pub const SIZE: usize = 1 + 4 + 32 + 1 + Context::SIZE;

    pub fn from_slice(slice: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(slice, Self::SIZE)?;
        Ok(Self {
            network: reader.u8()?,
            snapshot_retention: reader.u32()?,
            lock_code_hash: reader.array()?,
            lock_hash_type: reader.u8()?,
            checkpoint: Context::read(&mut reader)?,
        })
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        Writer::new()
            .put(&[self.network])
            .put(&self.snapshot_retention.to_le_bytes())
            .put(&self.lock_code_hash)
            .put(&[self.lock_hash_type])
            .put(&self.checkpoint.to_bytes())
            .finish()
    }

    pub fn hash(&self) -> Hash {
        blake2b_256(self.to_bytes())
    }
}

impl Head {
    pub const SIZE: usize = 1 + 8 + Context::SIZE + 32;

    pub fn from_slice(slice: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(slice, Self::SIZE)?;
        reader.role(ROLE_HEAD)?;
        Ok(Self {
            generation: reader.u64()?,
            context: Context::read(&mut reader)?,
            history_root: reader.array()?,
        })
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        Writer::new()
            .put(&[ROLE_HEAD])
            .put(&self.generation.to_le_bytes())
            .put(&self.context.to_bytes())
            .put(&self.history_root)
            .finish()
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            generation: self.generation,
            height: self.context.height,
            block_hash: self.context.block_hash,
            chainwork: self.context.chainwork,
            bits: self.context.bits,
            history_root: self.history_root,
        }
    }
}

impl Context {
    pub const SIZE: usize = 4 + 32 + 32 + 4 + 4 + 4 + 4 + 4 * TIMES_COUNT;

    pub fn from_slice(slice: &[u8]) -> Result<Self> {
        Self::read(&mut Reader::new(slice, Self::SIZE)?)
    }

    fn read(reader: &mut Reader) -> Result<Self> {
        Ok(Self {
            height: reader.u32()?,
            block_hash: reader.array()?,
            chainwork: reader.array()?,
            bits: reader.u32()?,
            period_bits: reader.u32()?,
            prev_period_bits: reader.u32()?,
            period_start_time: reader.u32()?,
            last_times: reader.u32s()?,
        })
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        Writer::new()
            .put(&self.height.to_le_bytes())
            .put(&self.block_hash)
            .put(&self.chainwork)
            .put(&self.bits.to_le_bytes())
            .put(&self.period_bits.to_le_bytes())
            .put(&self.prev_period_bits.to_le_bytes())
            .put(&self.period_start_time.to_le_bytes())
            .u32s(&self.last_times)
            .finish()
    }

    /// The time of this block.
    pub fn time(&self) -> u32 {
        self.last_times[TIMES_COUNT - 1]
    }

    /// The time of the next block has to be greater than this one.
    pub fn median_time_past(&self) -> u32 {
        let count = (self.height as usize).saturating_add(1).min(TIMES_COUNT);
        let mut times = self.last_times;
        let times = &mut times[TIMES_COUNT - count..];
        times.sort_unstable();
        times[count / 2]
    }
}

impl Guard {
    pub const SIZE: usize = 1 + 8 + 4 * FORK_HEIGHTS_COUNT;

    pub fn from_slice(slice: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(slice, Self::SIZE)?;
        reader.role(ROLE_GUARD)?;
        Ok(Self {
            generation: reader.u64()?,
            recent_fork_heights: reader.u32s()?,
        })
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        Writer::new()
            .put(&[ROLE_GUARD])
            .put(&self.generation.to_le_bytes())
            .u32s(&self.recent_fork_heights)
            .finish()
    }
}

impl Snapshot {
    pub const SIZE: usize = 8 + 4 + 32 + 32 + 4 + 32;

    pub fn from_slice(slice: &[u8]) -> Result<Self> {
        let mut reader = Reader::new(slice, Self::SIZE)?;
        Ok(Self {
            generation: reader.u64()?,
            height: reader.u32()?,
            block_hash: reader.array()?,
            chainwork: reader.array()?,
            bits: reader.u32()?,
            history_root: reader.array()?,
        })
    }

    pub fn to_bytes(&self) -> [u8; Self::SIZE] {
        Writer::new()
            .put(&self.generation.to_le_bytes())
            .put(&self.height.to_le_bytes())
            .put(&self.block_hash)
            .put(&self.chainwork)
            .put(&self.bits.to_le_bytes())
            .put(&self.history_root)
            .finish()
    }
}

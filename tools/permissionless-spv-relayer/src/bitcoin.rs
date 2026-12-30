//! Loads headers from a Bitcoin node, or from a public API.

use anyhow::{anyhow, ensure, Context as _, Result};
use bitcoin_hashes::{sha256d, Hash as _};
use permissionless_spv_core::{
    Context, Hash, Network, HEADER_SIZE, RETARGET_INTERVAL, TIMES_COUNT,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::rpc::Transport;

pub type RawHeader = [u8; HEADER_SIZE];

fn u32_at(header: &RawHeader, at: usize) -> u32 {
    u32::from_le_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
}

pub fn time_of(header: &RawHeader) -> u32 {
    u32_at(header, 68)
}

fn bits_of(header: &RawHeader) -> u32 {
    u32_at(header, 72)
}

pub fn hash_of(header: &RawHeader) -> Hash {
    sha256d::Hash::hash(header).to_byte_array()
}

fn genesis_hash(network: Network) -> &'static str {
    match network {
        Network::Mainnet => "000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f",
        // All signets have the same genesis block.
        Network::Signet => "00000008819873e925422c1ff0f99f7cc9bbb232af63a077a480a3633bee1ef6",
        Network::Regtest => "0f9188f13cb7b2c71f2a335e3a4fc328bf5beb436012afca590b1a11466e2206",
        Network::Testnet4 => "00000000da84f2bafbbc53dee25a72ae507ff4914b867c565be350b0da8bf043",
    }
}

/// Hashes and `chainwork` are displayed in the reverse order.
pub fn display(hash: &Hash) -> String {
    let mut hash = *hash;
    hash.reverse();
    hex::encode(hash)
}

fn parse(text: &str) -> Result<Hash> {
    let mut hash = [0; 32];
    hex::decode_to_slice(text, &mut hash).with_context(|| format!("not a hash: {text}"))?;
    hash.reverse();
    Ok(hash)
}

fn text(value: &Value) -> Result<&str> {
    value.as_str().context("a string is expected")
}

/// The best chain of a Bitcoin network.
pub trait Bitcoin {
    fn tip_height(&self) -> Result<u32>;

    fn block_hash(&self, height: u32) -> Result<Hash>;

    /// Loads the headers of consecutive blocks.
    fn headers(&self, start: u32, count: u32) -> Result<Vec<RawHeader>>;

    /// The total work of the chain up to the block, or `None` if it's unknown.
    fn chainwork(&self, hash: &Hash) -> Result<Option<Hash>>;

    fn check_network(&self, network: Network) -> Result<()> {
        let actual = display(&self.block_hash(0)?);
        ensure!(
            actual == genesis_hash(network),
            "the source of headers is not {network:?}, its genesis block is {actual}"
        );
        Ok(())
    }

    /// Calculates the context of a block, which could be used as a checkpoint.
    ///
    /// If the total work is unknown, it starts from this block. This is enough to compare chains,
    /// since all of them have the checkpoint.
    fn context(&self, height: u32) -> Result<Context> {
        let count = (TIMES_COUNT as u32).min(height + 1);
        let headers = self.headers(height + 1 - count, count)?;
        let last = headers.last().ok_or_else(|| anyhow!("no header"))?;
        let mut last_times = [0; TIMES_COUNT];
        for (time, header) in last_times.iter_mut().rev().zip(headers.iter().rev()) {
            *time = time_of(header);
        }

        let period_start = height - height % RETARGET_INTERVAL;
        let first = self.headers(period_start, 1)?[0];
        let prev_first = match period_start.checked_sub(RETARGET_INTERVAL) {
            Some(height) => Some((height, self.headers(height, 1)?[0])),
            // There is no previous period.
            None => None,
        };

        // The headers were loaded by several requests, so the chain could be changed between them.
        // Check that all of them are still in the best chain.
        let block_hash = hash_of(last);
        let used = [(height, *last), (period_start, first)];
        for (height, header) in used.into_iter().chain(prev_first) {
            ensure!(
                self.block_hash(height)? == hash_of(&header),
                "the block {height} is inconsistent, the chain could have been changed, try again"
            );
        }
        Ok(Context {
            height,
            block_hash,
            chainwork: self.chainwork(&block_hash)?.unwrap_or_default(),
            bits: bits_of(last),
            period_bits: bits_of(&first),
            prev_period_bits: prev_first.map_or(0, |(_, header)| bits_of(&header)),
            period_start_time: time_of(&first),
            last_times,
        })
    }
}

/// Checks that each block is the parent of the next one. The hashes are always calculated from the
/// headers, whatever the source returns.
fn check_links(start: u32, headers: Vec<RawHeader>) -> Result<Vec<RawHeader>> {
    for (index, pair) in headers.windows(2).enumerate() {
        ensure!(
            pair[1][4..36] == hash_of(&pair[0]),
            "the block {} is not the parent of the next one, the chain could have been changed, \
             try again",
            start as usize + index
        );
    }
    Ok(headers)
}

/// The JSON-RPC of Bitcoin Core.
pub struct Node(pub Box<dyn Transport>);

impl Bitcoin for Node {
    fn tip_height(&self) -> Result<u32> {
        let height = self.0.call("getblockcount", json!([]))?;
        let height = height.as_u64().context("the height should be a number")?;
        Ok(height.try_into()?)
    }

    fn block_hash(&self, height: u32) -> Result<Hash> {
        parse(text(&self.0.call("getblockhash", json!([height]))?)?)
    }

    fn headers(&self, start: u32, count: u32) -> Result<Vec<RawHeader>> {
        let mut headers = Vec::new();
        for height in start..start + count {
            let hash = self.block_hash(height)?;
            let raw = self
                .0
                .call("getblockheader", json!([display(&hash), false]))?;
            let mut header = [0; HEADER_SIZE];
            hex::decode_to_slice(text(&raw)?, &mut header)?;
            headers.push(header);
        }
        check_links(start, headers)
    }

    fn chainwork(&self, hash: &Hash) -> Result<Option<Hash>> {
        let details = self
            .0
            .call("getblockheader", json!([display(hash), true]))?;
        parse(text(&details["chainwork"])?).map(Some)
    }
}

/// Sends a GET request to a path, returns the body.
pub type Get = Box<dyn Fn(&str) -> Result<String>>;

/// The HTTP API of Esplora, which is also provided by `mempool.space`.
///
/// It's trusted when a checkpoint is created. After that, invalid headers are rejected.
pub struct Esplora(pub Get);

#[derive(Deserialize)]
struct EsploraBlock {
    height: u32,
    version: i32,
    timestamp: u32,
    bits: u32,
    nonce: u32,
    merkle_root: String,
    /// The genesis block doesn't have it.
    previousblockhash: Option<String>,
}

impl EsploraBlock {
    fn header(&self) -> Result<RawHeader> {
        let prev_hash = match &self.previousblockhash {
            Some(hash) => parse(hash)?,
            None => [0; 32],
        };
        let mut header = [0; HEADER_SIZE];
        header[..4].copy_from_slice(&self.version.to_le_bytes());
        header[4..36].copy_from_slice(&prev_hash);
        header[36..68].copy_from_slice(&parse(&self.merkle_root)?);
        header[68..72].copy_from_slice(&self.timestamp.to_le_bytes());
        header[72..76].copy_from_slice(&self.bits.to_le_bytes());
        header[76..].copy_from_slice(&self.nonce.to_le_bytes());
        Ok(header)
    }
}

impl Bitcoin for Esplora {
    fn tip_height(&self) -> Result<u32> {
        Ok((self.0)("blocks/tip/height")?.trim().parse()?)
    }

    fn block_hash(&self, height: u32) -> Result<Hash> {
        parse((self.0)(&format!("block-height/{height}"))?.trim())
    }

    fn headers(&self, start: u32, count: u32) -> Result<Vec<RawHeader>> {
        // Each page has some blocks, from the requested height to the lower ones.
        let mut blocks = Vec::<EsploraBlock>::new();
        while blocks.len() < count as usize {
            let height = start + count - 1 - blocks.len() as u32;
            let page = (self.0)(&format!("blocks/{height}"))?;
            let page: Vec<EsploraBlock> = serde_json::from_str(&page)?;
            ensure!(!page.is_empty(), "the block {height} is not found");
            let missing = count as usize - blocks.len();
            for (block, expected) in page.into_iter().take(missing).zip((0..=height).rev()) {
                ensure!(block.height == expected, "the block {expected} is missing");
                blocks.push(block);
            }
        }

        let headers = blocks.iter().rev().map(EsploraBlock::header);
        check_links(start, headers.collect::<Result<_>>()?)
    }

    fn chainwork(&self, _: &Hash) -> Result<Option<Hash>> {
        Ok(None)
    }
}

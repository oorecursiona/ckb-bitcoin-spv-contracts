//! Queries cells from a CKB node, and sends transactions to it.

use std::{
    thread::sleep,
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context as _, Result};
use ckb_jsonrpc_types as json;
use ckb_types::{
    bytes::Bytes,
    core::TransactionView,
    packed::{Byte32, CellOutput, OutPoint, Script, Transaction},
    prelude::*,
    H256,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::rpc::Transport;

const PAGE_SIZE: usize = 100;

pub struct Ckb {
    pub transport: Box<dyn Transport>,
    /// How long to wait before checking the status of a transaction again.
    pub poll_interval: Duration,
    /// How long to wait until a transaction is committed.
    pub commit_timeout: Duration,
    /// How long to wait until the indexer reaches the block of a committed transaction.
    pub indexer_timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct LiveCell {
    pub out_point: OutPoint,
    pub output: CellOutput,
    pub data: Bytes,
    pub block_number: u64,
}

#[derive(Deserialize)]
struct Cells {
    objects: Vec<Cell>,
    last_cursor: json::JsonBytes,
}

#[derive(Deserialize)]
struct Cell {
    out_point: json::OutPoint,
    output: json::CellOutput,
    output_data: Option<json::JsonBytes>,
    block_number: json::BlockNumber,
}

fn number(value: &Value) -> Result<u64> {
    Ok(json::Uint64::deserialize(value)?.value())
}

impl Ckb {
    fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.transport.call(method, params)
    }

    /// The name of the chain, `ckb` is the mainnet.
    pub fn chain(&self) -> Result<String> {
        let info = self.call("get_blockchain_info", json!([]))?;
        Ok(info["chain"].as_str().context("no chain name")?.to_owned())
    }

    pub fn tip_number(&self) -> Result<u64> {
        number(&self.call("get_tip_block_number", json!([]))?)
    }

    /// The dep group of the default lock is the first output of the second transaction in the
    /// genesis block.
    pub fn sighash_dep_group(&self) -> Result<OutPoint> {
        let block = self.call("get_block_by_number", json!(["0x0"]))?;
        let hash = H256::deserialize(&block["transactions"][1]["hash"])?;
        Ok(OutPoint::new(hash.pack(), 0))
    }

    /// Finds all live cells which use the lock and have neither a type nor data.
    pub fn plain_cells(&self, lock: &Script) -> Result<Vec<LiveCell>> {
        self.cells(json!({
            "script": json::Script::from(lock.clone()),
            "script_type": "lock",
            "script_search_mode": "exact",
            "filter": {
                "script_len_range": ["0x0", "0x1"],
                "output_data_len_range": ["0x0", "0x1"],
            },
        }))
    }

    /// Finds all live cells which use the type.
    pub fn cells_by_type(&self, type_: &Script) -> Result<Vec<LiveCell>> {
        self.cells(json!({
            "script": json::Script::from(type_.clone()),
            "script_type": "type",
            "script_search_mode": "exact",
        }))
    }

    fn cells(&self, search_key: Value) -> Result<Vec<LiveCell>> {
        let mut cells = Vec::new();
        let mut cursor = Value::Null;
        loop {
            let limit = format!("{PAGE_SIZE:#x}");
            let page = self.call("get_cells", json!([search_key, "asc", limit, cursor]))?;
            let page: Cells = serde_json::from_value(page)?;
            let is_last = page.objects.len() < PAGE_SIZE;
            cells.extend(page.objects.into_iter().map(|cell| LiveCell {
                out_point: cell.out_point.into(),
                output: cell.output.into(),
                data: cell.output_data.unwrap_or_default().into_bytes(),
                block_number: cell.block_number.value(),
            }));
            if is_last {
                return Ok(cells);
            }
            cursor = serde_json::to_value(page.last_cursor)?;
        }
    }

    pub fn transaction(&self, hash: &Byte32) -> Result<TransactionView> {
        let hash: H256 = hash.unpack();
        let result = self.call("get_transaction", json!([hash]))?;
        ensure!(
            !result["transaction"].is_null(),
            "the transaction {hash:#x} is not found"
        );
        let tx: json::TransactionView = serde_json::from_value(result["transaction"].clone())?;
        Ok(Transaction::from(tx.inner).into_view())
    }

    /// Runs all scripts, returns the cycles.
    pub fn estimate_cycles(&self, tx: &TransactionView) -> Result<u64> {
        let tx = json::Transaction::from(tx.data());
        number(&self.call("estimate_cycles", json!([tx]))?["cycles"])
    }

    pub fn send(&self, tx: &TransactionView) -> Result<()> {
        let tx = json::Transaction::from(tx.data());
        self.call("send_transaction", json!([tx, "passthrough"]))?;
        Ok(())
    }

    /// Waits until the transaction is committed, and the live cells are updated.
    pub fn wait(&self, hash: &Byte32) -> Result<()> {
        let hash: H256 = hash.unpack();
        let committed = self.poll(
            &format!("the transaction {hash:#x} is not confirmed to be committed"),
            self.commit_timeout,
            |timeout| {
                let params = json!([hash]);
                let mut result = self
                    .transport
                    .call_within("get_transaction", params, timeout)?;
                Ok(result["tx_status"].take())
            },
            |status| match status["status"].as_str() {
                Some("committed") => Ok(Some(number(&status["block_number"])?)),
                Some("pending" | "proposed") => Ok(None),
                _ => bail!("the transaction {hash:#x} is {status}"),
            },
        )?;
        self.poll(
            &format!(
                "the transaction {hash:#x} is committed, but the indexer is not confirmed to have \
                 reached the block {committed}"
            ),
            self.indexer_timeout,
            |timeout| {
                self.transport
                    .call_within("get_indexer_tip", json!([]), timeout)
            },
            |tip| {
                let is_reached = !tip.is_null() && number(&tip["block_number"])? >= committed;
                Ok(is_reached.then_some(()))
            },
        )
    }

    /// Sends requests until there is a result. The requests are limited by the remaining time, and
    /// nothing is accepted after the deadline.
    fn poll<T>(
        &self,
        failure: &str,
        timeout: Duration,
        request: impl Fn(Duration) -> Result<Value>,
        check: impl Fn(&Value) -> Result<Option<T>>,
    ) -> Result<T> {
        let start = Instant::now();
        let mut last = Value::Null;
        loop {
            let remaining = timeout.saturating_sub(start.elapsed());
            ensure!(
                !remaining.is_zero(),
                "{failure} in {timeout:?}, the last status is {last}"
            );
            last = request(remaining)
                .with_context(|| format!("{failure}, the last status is {last}"))?;
            if start.elapsed() < timeout {
                if let Some(result) = check(&last)? {
                    return Ok(result);
                }
            }
            let remaining = timeout.saturating_sub(start.elapsed());
            sleep(self.poll_interval.min(remaining));
        }
    }
}

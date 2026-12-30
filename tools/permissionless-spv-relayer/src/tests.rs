//! Runs the commands with simulated nodes. All scripts run in CKB-VM, including the default lock.

use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context as _, Result};
use bitcoin::{
    block::Header, blockdata::constants::genesis_block, consensus::serialize, hashes::Hash as _,
    BlockHash, CompactTarget, Target, Work,
};
use ckb_jsonrpc_types as json;
use ckb_testtool::context::Context as Verifier;
use ckb_types::{
    bytes::Bytes,
    core::{Capacity, ScriptHashType, TransactionBuilder, TransactionView},
    h256,
    packed::{Byte32, CellOutput, OutPoint, OutPointVec, Script, Transaction},
    prelude::*,
    H256,
};
use permissionless_spv_core::{Hash, Network, Snapshot};
use secp256k1::SecretKey;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    bitcoin::{Bitcoin, Esplora, Node, RawHeader},
    ckb::Ckb,
    commands::{Params, Relayer},
    instance::Instance,
    rpc::{get, Http, Transport},
    state::{Plan, State},
    wallet::{Draft, Input, Wallet},
};

const REGTEST_BITS: u32 = 0x207f_ffff;
const CKB: u64 = 100_000_000;
const START_TIME: u32 = 1_700_000_000;
/// The timeout if it's not expected, it should be enough even if the computer is busy.
const LONG: Duration = Duration::from_secs(60);
const SHORT: Duration = Duration::from_millis(20);

#[derive(Default)]
struct CkbChain {
    verifier: Verifier,
    /// Block numbers of live cells, in the order of creation.
    live: Vec<(OutPoint, u64)>,
    /// Transactions with their block numbers.
    txs: HashMap<Byte32, (TransactionView, u64)>,
    tip: u64,
    /// The median time of blocks, in seconds.
    time: u64,
    genesis: Option<Byte32>,
    /// The status of all transactions, `committed` by default.
    tx_status: Option<&'static str>,
    /// How many blocks are mined after each transaction, before anything else.
    blocks_after_tx: u64,
    /// How many blocks the indexer is behind.
    indexer_delay: u64,
    /// The method which takes 50 ms.
    slow_method: Option<&'static str>,
    /// How many times `get_transaction` was called.
    loaded_txs: usize,
}

#[derive(Clone, Default)]
struct FakeCkb(Rc<RefCell<CkbChain>>);

impl CkbChain {
    fn commit(&mut self, tx: &TransactionView) {
        self.live
            .retain(|(out_point, _)| tx.input_pts_iter().all(|input| input != *out_point));
        for (index, (output, data)) in tx.outputs_with_data_iter().enumerate() {
            let out_point = OutPoint::new(tx.hash(), index as u32);
            self.verifier
                .create_cell_with_out_point(out_point.clone(), output, data);
            self.live.push((out_point, self.tip));
        }
        self.txs.insert(tx.hash(), (tx.clone(), self.tip));
    }

    fn verify(&self, tx: &TransactionView) -> Result<u64> {
        let mut provided = 0;
        for input in tx.inputs() {
            let out_point = input.previous_output();
            let (_, number) = self
                .live
                .iter()
                .find(|(live, _)| *live == out_point)
                .context("the input is not live")?;
            let since: u64 = input.since().unpack();
            let value = since & 0x00ff_ffff_ffff_ffff;
            let is_mature = match since >> 56 {
                0 => value == 0,
                0x40 => value <= self.time,
                0x80 => number + value <= self.tip,
                _ => false,
            };
            ensure!(is_mature, "the input is immature");
            let (output, _) = self.verifier.get_cell(&out_point).unwrap();
            provided += Unpack::<u64>::unpack(&output.capacity());
        }
        for dep in tx.cell_deps() {
            ensure!(
                self.live.iter().any(|(live, _)| *live == dep.out_point()),
                "the dep is not live"
            );
        }
        for (output, data) in tx.outputs_with_data_iter() {
            let data = Capacity::bytes(data.len())?;
            ensure!(!output.is_lack_of_capacity(data)?, "insufficient capacity");
        }
        let paid = tx.outputs_capacity()?.as_u64();
        let size = tx.data().serialized_size_in_block() as u64;
        ensure!(provided >= paid + size, "the fee is too low");
        ensure!(provided < paid + 2 * size, "the fee is too high");
        Ok(self.verifier.verify_tx(tx, 70_000_000)?)
    }
}

impl FakeCkb {
    /// The genesis block has the default lock, and some capacity for each owner.
    fn new(owners: &[Script]) -> Self {
        let bundled = |name: &str| {
            let path = format!("specs/cells/{name}");
            let cell = ckb_system_scripts::BUNDLED_CELL.get(&path).unwrap();
            Bytes::from(cell.to_vec())
        };
        let type_id = Script::new_builder()
            .code_hash(h256!("0x545950455f4944").pack())
            .hash_type(ScriptHashType::Type.into())
            .args(
                h256!("0x8536c9d5d908bd89fc70099e4284870708b6632356aad98734fcf43f6f71c304")
                    .as_bytes()
                    .pack(),
            )
            .build();
        let cell = |type_: Option<Script>, data: Bytes| {
            let output = CellOutput::new_builder().type_(type_.pack()).build();
            (output, data)
        };
        let cellbase = TransactionBuilder::default()
            .outputs(
                owners
                    .iter()
                    // More than a page.
                    .flat_map(|owner| [owner].repeat(150))
                    .map(|owner| {
                        CellOutput::new_builder()
                            .capacity((5_000 * CKB).pack())
                            .lock(owner.clone())
                            .build()
                    }),
            )
            .outputs_data(vec![Bytes::new().pack(); owners.len() * 150])
            .build();
        let scripts = [
            cell(Some(type_id), bundled("secp256k1_blake160_sighash_all")),
            cell(None, bundled("secp256k1_data")),
        ];
        let scripts = TransactionBuilder::default()
            .outputs(scripts.iter().map(|(output, _)| output.clone()))
            .outputs_data(scripts.iter().map(|(_, data)| data.pack()))
            .build();
        let out_points: Vec<_> = (0..2)
            .map(|index| OutPoint::new(scripts.hash(), index))
            .collect();
        let group: OutPointVec = out_points.pack();
        let groups = TransactionBuilder::default()
            .output(CellOutput::default())
            .output_data(group.as_bytes().pack())
            .build();

        let mut chain = CkbChain {
            genesis: Some(groups.hash()),
            time: START_TIME.into(),
            ..Default::default()
        };
        for tx in [&cellbase, &scripts, &groups] {
            chain.commit(tx);
        }
        Self(Rc::new(RefCell::new(chain)))
    }

    fn client(&self) -> Ckb {
        Ckb {
            transport: Box::new(self.clone()),
            poll_interval: Duration::ZERO,
            commit_timeout: LONG,
            indexer_timeout: LONG,
        }
    }
}

fn from<T: for<'a> Deserialize<'a>>(value: &Value) -> T {
    serde_json::from_value(value.clone()).unwrap()
}

fn to(value: impl Serialize) -> Value {
    serde_json::to_value(value).unwrap()
}

impl Transport for FakeCkb {
    /// The timeout is ignored.
    fn call_within(&self, method: &str, params: Value, _: Duration) -> Result<Value> {
        let mut chain = self.0.borrow_mut();
        if chain.slow_method == Some(method) {
            thread::sleep(Duration::from_millis(50));
        }
        Ok(match method {
            "get_tip_block_number" => to(json::BlockNumber::from(chain.tip)),
            "get_indexer_tip" => {
                let number = chain.tip - chain.indexer_delay;
                json!({ "block_number": json::BlockNumber::from(number) })
            }
            "get_block_by_number" => {
                let hash: H256 = chain.genesis.clone().unwrap().unpack();
                json!({ "transactions": [{ "hash": null }, { "hash": hash }] })
            }
            "get_transaction" => {
                let hash: H256 = from(&params[0]);
                let status = chain.tx_status.unwrap_or("committed");
                chain.loaded_txs += 1;
                match chain.txs.get(&hash.pack()) {
                    Some((tx, number)) => json!({
                        "transaction": json::TransactionView::from(tx.clone()),
                        "tx_status": {
                            "status": status,
                            "block_number": json::BlockNumber::from(*number),
                        },
                    }),
                    None => json!({
                        "transaction": null,
                        "tx_status": { "status": "unknown" },
                    }),
                }
            }
            "get_cells" => {
                let script: Script = from::<json::Script>(&params[0]["script"]).into();
                let is_type = params[0]["script_type"] == "type";
                let limit = from::<json::Uint32>(&params[2]).value() as usize;
                let start = match &params[3] {
                    Value::Null => 0,
                    cursor => from::<json::JsonBytes>(cursor).as_bytes()[0] as usize * limit,
                };
                let mut found = Vec::new();
                for (out_point, number) in &chain.live {
                    let (output, data) = chain.verifier.get_cell(out_point).unwrap();
                    let is_matched = if is_type {
                        output.type_().to_opt().as_ref() == Some(&script)
                    } else {
                        output.lock() == script && output.type_().is_none() && data.is_empty()
                    };
                    if is_matched {
                        found.push(json!({
                            "out_point": json::OutPoint::from(out_point.clone()),
                            "output": json::CellOutput::from(output),
                            "output_data": json::JsonBytes::from_bytes(data),
                            "block_number": json::BlockNumber::from(*number),
                            "tx_index": "0x0",
                        }));
                    }
                }
                let page: Vec<_> = found.into_iter().skip(start).take(limit).collect();
                let next = json::JsonBytes::from_vec(vec![(start / limit) as u8 + 1]);
                json!({ "objects": page, "last_cursor": next })
            }
            "estimate_cycles" | "send_transaction" => {
                let tx: Transaction = from::<json::Transaction>(&params[0]).into();
                let tx = tx.into_view();
                let cycles = chain.verify(&tx)?;
                if method == "estimate_cycles" {
                    return Ok(json!({ "cycles": json::Uint64::from(cycles) }));
                }
                chain.tip += 1;
                chain.commit(&tx);
                chain.tip += chain.blocks_after_tx;
                to(Unpack::<H256>::unpack(&tx.hash()))
            }
            _ => bail!("unknown method {method}"),
        })
    }
}

#[derive(Clone)]
struct FakeBitcoin(Rc<RefCell<Vec<(BlockHash, Header)>>>);

impl FakeBitcoin {
    /// Only has the genesis block.
    fn new(network: bitcoin::Network) -> Self {
        let header = genesis_block(network).header;
        Self(Rc::new(RefCell::new(vec![(header.block_hash(), header)])))
    }

    /// Mines blocks after the block at the height, and drops the other blocks after it.
    fn mine(&self, height: u32, count: u32, salt: u8) {
        let mut headers = self.0.borrow_mut();
        headers.truncate(height as usize + 1);
        for _ in 0..count {
            let (prev_blockhash, prev) = headers[headers.len() - 1];
            let time = START_TIME.max(prev.time + 1);
            let mut header = Header {
                version: Default::default(),
                prev_blockhash,
                merkle_root: bitcoin::TxMerkleNode::from_byte_array([salt; 32]),
                time,
                bits: CompactTarget::from_consensus(REGTEST_BITS),
                nonce: 0,
            };
            while !Target::from_compact(header.bits).is_met_by(header.block_hash()) {
                header.nonce += 1;
            }
            headers.push((header.block_hash(), header));
        }
    }

    fn client(&self) -> Box<dyn Bitcoin> {
        Box::new(Node(Box::new(self.clone())))
    }

    /// Some fields which are not used are omitted.
    fn esplora(&self) -> Esplora {
        let blocks = self.0.clone();
        Esplora(Box::new(move |path| {
            let blocks = blocks.borrow();
            if path == "blocks/tip/height" {
                return Ok((blocks.len() - 1).to_string());
            }
            let (name, height) = path.split_once('/').unwrap();
            let height: usize = height.parse()?;
            ensure!(height < blocks.len(), "404 Not Found");
            match name {
                "block-height" => Ok(blocks[height].0.to_string()),
                "blocks" => {
                    let page = (0..=height).rev().take(10).map(|height| {
                        let (hash, header) = &blocks[height];
                        json!({
                            "id": hash.to_string(),
                            "height": height,
                            "version": header.version.to_consensus(),
                            "timestamp": header.time,
                            "bits": header.bits.to_consensus(),
                            "nonce": header.nonce,
                            "merkle_root": header.merkle_root.to_string(),
                            "previousblockhash":
                                (height > 0).then(|| header.prev_blockhash.to_string()),
                        })
                    });
                    Ok(Value::from_iter(page).to_string())
                }
                _ => bail!("unknown path {path}"),
            }
        }))
    }
}

impl Transport for FakeBitcoin {
    fn call_within(&self, method: &str, params: Value, _: Duration) -> Result<Value> {
        let headers = self.0.borrow();
        Ok(match method {
            "getblockcount" => json!(headers.len() - 1),
            "getblockhash" => {
                let height = params[0].as_u64().unwrap() as usize;
                let (hash, _) = headers.get(height).context("Block height out of range")?;
                json!(hash.to_string())
            }
            "getblockheader" => {
                let hash: BlockHash = params[0].as_str().unwrap().parse()?;
                let height = headers
                    .iter()
                    .position(|(block_hash, _)| *block_hash == hash)
                    .context("Block not found")?;
                if params[1] == false {
                    return Ok(json!(hex::encode(serialize(&headers[height].1))));
                }
                let work = headers[..=height]
                    .iter()
                    .map(|(_, header)| header.work())
                    .fold(Work::from_be_bytes([0; 32]), |sum, work| sum + work);
                json!({ "height": height, "chainwork": hex::encode(work.to_be_bytes()) })
            }
            _ => bail!("unknown method {method}"),
        })
    }
}

struct Env {
    ckb: FakeCkb,
    btc: FakeBitcoin,
    bitcoin: Box<dyn Bitcoin>,
    relayer: Relayer,
    /// It has another key.
    other: Relayer,
    instance: Instance,
}

fn contract(name: &str) -> Bytes {
    let path = Path::new("../../build/release").join(name);
    fs::read(&path)
        .unwrap_or_else(|err| panic!("{}: {err}, build the contracts first", path.display()))
        .into()
}

impl Env {
    fn new(tip_height: u32, checkpoint_height: u32) -> Self {
        let btc = FakeBitcoin::new(bitcoin::Network::Regtest);
        btc.mine(0, tip_height, 0);

        let wallet = |byte, dep_group| {
            let key = SecretKey::from_slice(&[byte; 32]).unwrap();
            Wallet::new(key, dep_group, 1000)
        };
        let owners = [1, 2].map(|byte| wallet(byte, OutPoint::default()).lock);
        let ckb = FakeCkb::new(&owners);
        let [relayer, other] = [1, 2].map(|byte| Relayer {
            ckb: ckb.client(),
            wallet: wallet(byte, ckb.client().sighash_dep_group().unwrap()),
        });

        let mut deployment = None;
        let (lock, type_) = ("permissionless-lock", "permissionless-spv-type");
        relayer
            .deploy(contract(lock), contract(type_), |saved| {
                deployment = Some(saved.clone());
                Ok(())
            })
            .unwrap();
        let mut instance = None;
        let params = Params {
            network: Network::Regtest,
            checkpoint_height,
            snapshot_retention: 3,
        };
        relayer
            .create(
                btc.client().as_ref(),
                deployment.unwrap(),
                &params,
                |saved| {
                    instance = Some(saved.clone());
                    Ok(())
                },
            )
            .unwrap();
        Self {
            bitcoin: btc.client(),
            ckb,
            btc,
            relayer,
            other,
            instance: instance.unwrap(),
        }
    }

    fn state(&self) -> State {
        State::load(&self.relayer.ckb, &self.instance).unwrap()
    }

    fn check(&self, height: u32, generation: u64, next: &str) {
        let status = self
            .relayer
            .status(&self.instance, self.bitcoin.as_ref())
            .unwrap();
        assert_eq!(status["height"], height);
        assert_eq!(status["generation"], generation);
        // The reason, if it has to wait.
        match status["wait_reason"].as_str() {
            Some(reason) => assert_eq!((status["next"].as_str(), reason), (Some("wait"), next)),
            None => assert_eq!(status["next"], next),
        }
        if next == "none" || next == "append" {
            // The state is the same as the one which is calculated by the Bitcoin node.
            let expected = self.bitcoin.context(height).unwrap();
            assert_eq!(self.state().head.context, expected);
        }
    }

    fn append(&self, max_headers: u32) -> Result<()> {
        self.relayer
            .append(&self.instance, self.bitcoin.as_ref(), max_headers)
    }

    fn switch(&self, max_headers: u32) -> Result<()> {
        self.relayer
            .switch(&self.instance, self.bitcoin.as_ref(), max_headers)
    }
}

#[track_caller]
fn assert_err(result: Result<()>, expected: &str) {
    let err = format!("{:#}", result.unwrap_err());
    assert!(err.contains(expected), "{err}");
}

#[test]
fn append_and_switch() {
    let env = Env::new(20, 5);
    env.check(5, 0, "append");
    assert_err(env.switch(100), "use `append`");
    env.append(10).unwrap();
    env.check(15, 0, "append");
    env.append(10).unwrap();
    env.check(20, 0, "none");
    assert_err(env.append(10), "up to date");

    // The node drops some blocks, then mines others.
    env.btc.mine(12, 0, 0);
    env.check(20, 0, "behind");
    assert_err(env.append(10), "fewer blocks");
    env.btc.mine(12, 7, 1);
    env.check(20, 0, "less_work");
    assert_err(env.switch(100), "less work");
    env.btc.mine(19, 1, 1);
    // Both chains have the same work.
    env.check(20, 0, "equal_work");
    assert_err(env.switch(100), "same work");
    let update = env.relayer.update(&env.instance, env.bitcoin.as_ref(), 10);
    assert!(!update.unwrap());
    // All headers of the other chain are required to know that.
    assert_err(env.switch(7), "ChainworkIsNotGreater");
    env.btc.mine(20, 2, 1);
    env.check(20, 0, "switch");
    assert_err(env.append(10), "use `switch`");
    assert_err(env.switch(8), "ChainworkIsNotGreater");
    env.switch(9).unwrap();
    env.check(21, 1, "append");
    env.append(10).unwrap();
    env.check(22, 1, "none");

    // The fork block is the checkpoint.
    env.btc.mine(5, 20, 2);
    env.switch(100).unwrap();
    env.check(25, 2, "none");
    let guard = env.state().guard;
    assert_eq!(guard.recent_fork_heights, [0, 0, 0, 0, 0, 0, 12, 5]);

    env.btc.mine(4, 30, 3);
    assert_err(env.append(10), "the checkpoint is not in the best chain");
}

#[test]
fn across_difficulty_periods() {
    let env = Env::new(4040, 2010);
    while env.state().head.context.height < 4040 {
        env.append(700).unwrap();
    }
    env.check(4040, 0, "none");
    env.btc.mine(4030, 11, 1);
    env.switch(100).unwrap();
    env.check(4041, 1, "none");
}

#[test]
fn updated_by_others() {
    let env = Env::new(10, 0);
    let update = |relayer: &Relayer| relayer.append(&env.instance, env.bitcoin.as_ref(), 3);
    update(&env.other).unwrap();
    env.check(3, 0, "append");
    update(&env.relayer).unwrap();
    env.check(6, 0, "append");

    // Another relayer may use another order, the witness is at the first cell of the group.
    env.btc.mine(4, 5, 1);
    let state = env.state();
    let Plan::Switch {
        fork_height,
        headers,
    } = state.blocks.plan(env.bitcoin.as_ref(), 100).unwrap().1
    else {
        panic!("should switch");
    };
    let rules = env.instance.rules().unwrap();
    let proof = state.blocks.switch_proof(fork_height, &headers).unwrap();
    let (transition, guard) =
        permissionless_spv_core::switch(&rules, &state.head, &state.guard, &proof).unwrap();
    let since = (0x40 << 56) | u64::from(transition.max_time - 7200);
    let draft = Draft {
        deps: vec![
            env.instance.deployment.permissionless_lock.dep(),
            env.instance.deployment.permissionless_spv_type.dep(),
        ],
        inputs: vec![
            state.guard_cell.clone().into(),
            Input {
                cell: state.head_cell.clone(),
                since,
            },
        ],
        outputs: vec![
            (state.guard_cell.output, guard.to_bytes().to_vec().into()),
            (
                state.head_cell.output,
                transition.head.to_bytes().to_vec().into(),
            ),
        ],
        input_type: Some([rules.to_bytes().to_vec(), proof].concat().into()),
        ..Default::default()
    };
    let ckb = &env.other.ckb;
    let tx = env.other.wallet.complete(ckb, draft).unwrap();
    ckb.send(&tx).unwrap();
    env.check(9, 1, "none");
}

#[test]
fn snapshots() {
    let env = Env::new(10, 0);
    let create = |relayer: &Relayer| relayer.create_snapshot(&env.instance).unwrap();
    let destroy = |relayer: &Relayer| relayer.destroy_snapshots(&env.instance);
    let cells = || {
        let type_ = env.instance.snapshot_type().unwrap();
        env.relayer.ckb.cells_by_type(&type_).unwrap()
    };
    create(&env.relayer);
    let snapshot = Snapshot::from_slice(&cells()[0].data).unwrap();
    assert_eq!(snapshot, env.state().head.snapshot());

    env.append(100).unwrap();
    create(&env.relayer);
    create(&env.other);
    assert_eq!(cells().len(), 3);
    // Only the first one is old enough.
    destroy(&env.relayer).unwrap();
    assert_eq!(cells().len(), 2);
    assert_err(destroy(&env.other), "no snapshot could be destroyed");
    env.ckb.0.borrow_mut().tip += 3;
    destroy(&env.other).unwrap();
    destroy(&env.relayer).unwrap();
    assert_eq!(cells().len(), 0);
    assert_err(destroy(&env.relayer), "no snapshot could be destroyed");
}

#[test]
fn blocks_in_the_future() {
    let env = Env::new(10, 0);
    env.ckb.0.borrow_mut().time = u64::from(START_TIME) - 7200 + 8;
    assert_err(env.append(10), "immature");
    env.append(9).unwrap();
    env.check(9, 0, "append");
}

#[test]
fn esplora_is_the_same_as_a_node() {
    let btc = FakeBitcoin::new(bitcoin::Network::Regtest);
    btc.mine(0, 2049, 0);
    let (node, esplora) = (btc.client(), btc.esplora());
    assert_eq!(esplora.tip_height().unwrap(), 2049);
    for (start, count) in [(0, 1), (0, 10), (0, 11), (5, 25), (2030, 20), (2049, 1)] {
        let expected = node.headers(start, count).unwrap();
        assert_eq!(expected.len(), count as usize);
        assert_eq!(esplora.headers(start, count).unwrap(), expected);
    }
    for height in [0, 5, 10, 2015, 2016, 2049] {
        assert_eq!(
            esplora.block_hash(height).unwrap(),
            node.block_hash(height).unwrap()
        );
        // The total work is unknown.
        let mut expected = node.context(height).unwrap();
        expected.chainwork = [0; 32];
        assert_eq!(esplora.context(height).unwrap(), expected);
    }
    assert!(esplora.headers(2045, 10).is_err());
}

#[test]
fn update_with_esplora() {
    let mut env = Env::new(20, 5);
    env.bitcoin = Box::new(env.btc.esplora());
    let update = || env.relayer.update(&env.instance, env.bitcoin.as_ref(), 10);
    assert!(update().unwrap());
    assert!(update().unwrap());
    assert_eq!(
        env.state().head.context,
        env.btc.client().context(20).unwrap()
    );
    assert!(!update().unwrap());

    env.btc.mine(15, 0, 0);
    assert!(!update().unwrap());
    env.btc.mine(15, 6, 1);
    assert!(update().unwrap());
    assert_eq!(
        env.state().head.context,
        env.btc.client().context(21).unwrap()
    );
    assert_eq!(env.state().head.generation, 1);
}

/// Changes the responses of a source.
struct Changed<F>(Box<dyn Bitcoin>, F);

impl<F: Fn(u32, Hash) -> Hash> Bitcoin for Changed<F> {
    fn tip_height(&self) -> Result<u32> {
        self.0.tip_height()
    }

    fn block_hash(&self, height: u32) -> Result<Hash> {
        Ok((self.1)(height, self.0.block_hash(height)?))
    }

    fn headers(&self, start: u32, count: u32) -> Result<Vec<RawHeader>> {
        self.0.headers(start, count)
    }

    fn chainwork(&self, hash: &Hash) -> Result<Option<Hash>> {
        self.0.chainwork(hash)
    }
}

fn create(env: &Env, bitcoin: &dyn Bitcoin, network: Network, height: u32) -> Result<()> {
    let params = Params {
        network,
        checkpoint_height: height,
        snapshot_retention: 3,
    };
    let deployment = env.instance.deployment.clone();
    let save = |_: &Instance| Ok(());
    env.relayer.create(bitcoin, deployment, &params, save)
}

#[test]
fn network_of_the_source_is_checked() {
    let env = Env::new(1, 0);
    let networks = [
        (bitcoin::Network::Bitcoin, Network::Mainnet),
        (bitcoin::Network::Signet, Network::Signet),
        (bitcoin::Network::Regtest, Network::Regtest),
        (bitcoin::Network::Testnet, Network::Testnet4),
    ];
    for (source, actual) in networks {
        let btc = FakeBitcoin::new(source);
        for (_, network) in networks {
            for bitcoin in [btc.client(), Box::new(btc.esplora())] {
                let result = create(&env, bitcoin.as_ref(), network, 0);
                // `Testnet` is testnet3, which isn't supported.
                if network == actual && network != Network::Testnet4 {
                    result.unwrap();
                } else {
                    assert_err(result, "the source of headers is not");
                }
            }
        }
    }
}

#[test]
fn checkpoint_has_to_be_consistent() {
    let env = Env::new(4100, 0);
    let bitcoin = env.btc.client();
    create(&env, bitcoin.as_ref(), Network::Regtest, 4050).unwrap();
    // The checkpoint, and the first blocks of both periods.
    for changed in [4050, 4032, 2016] {
        let change = |height, hash| if height == changed { [1; 32] } else { hash };
        let bitcoin = Changed(env.btc.client(), change);
        let result = create(&env, &bitcoin, Network::Regtest, 4050);
        assert_err(result, &format!("the block {changed} is inconsistent"));
    }
}

#[test]
fn headers_have_to_be_linked() {
    let btc = FakeBitcoin::new(bitcoin::Network::Regtest);
    btc.mine(0, 30, 0);
    let bitcoins = [btc.client(), Box::new(btc.esplora())];
    btc.0.borrow_mut()[20].1.time += 1;
    for bitcoin in bitcoins {
        bitcoin.headers(0, 20).unwrap();
        bitcoin.headers(21, 10).unwrap();
        for (start, count) in [(0, 30), (20, 2)] {
            let err = bitcoin.headers(start, count).unwrap_err().to_string();
            assert!(err.contains("the block 20 is not the parent"), "{err}");
        }
    }
}

#[test]
fn waiting_is_limited() {
    let mut env = Env::new(10, 0);
    let ckb = env.ckb.clone();
    let chain = &ckb.0;
    env.relayer.ckb.commit_timeout = SHORT;
    for status in ["pending", "proposed"] {
        chain.borrow_mut().tx_status = Some(status);
        let err = format!("{:#}", env.append(1).unwrap_err());
        assert!(
            err.contains("is not confirmed to be committed in") && err.contains(status),
            "{err}"
        );
        assert!(err.contains("the transaction 0x"), "{err}");
    }
    env.relayer.ckb.commit_timeout = LONG;
    chain.borrow_mut().tx_status = Some("rejected");
    assert_err(env.append(1), "rejected");

    let expected = "the indexer is not confirmed to have reached the block";
    chain.borrow_mut().tx_status = None;
    chain.borrow_mut().indexer_delay = 1;
    env.relayer.ckb.indexer_timeout = SHORT;
    assert_err(env.append(1), expected);
    // It recovers after that.
    chain.borrow_mut().indexer_delay = 0;
    env.relayer.ckb.indexer_timeout = LONG;
    env.append(1).unwrap();
    env.check(5, 0, "append");

    // Only the block of the transaction matters, no matter how many blocks are after it.
    chain.borrow_mut().blocks_after_tx = 3;
    chain.borrow_mut().indexer_delay = 3;
    env.append(1).unwrap();
    chain.borrow_mut().indexer_delay = 4;
    env.relayer.ckb.indexer_timeout = SHORT;
    assert_err(env.append(1), expected);
}

#[test]
fn late_responses_are_not_accepted() {
    let mut env = Env::new(10, 0);
    env.relayer.ckb.commit_timeout = SHORT;
    env.ckb.0.borrow_mut().slow_method = Some("get_transaction");
    assert_err(env.append(1), "is not confirmed to be committed in");
    env.relayer.ckb.commit_timeout = LONG;
    env.relayer.ckb.indexer_timeout = SHORT;
    env.ckb.0.borrow_mut().slow_method = Some("get_indexer_tip");
    assert_err(env.append(1), "the indexer is not confirmed");
    env.ckb.0.borrow_mut().slow_method = None;
    env.check(2, 0, "append");
}

/// Starts a CKB node where all transactions are committed. It sends the headers of all responses, but
/// never finishes the one of the method.
fn stuck_ckb(stuck_method: &'static str) -> Http {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    thread::spawn(move || {
        let mut stuck = Vec::new();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"}") {
                let mut buffer = [0; 1024];
                let size = stream.read(&mut buffer).unwrap();
                request.extend(&buffer[..size]);
            }
            let body = json!({ "result": {
                "tx_status": { "status": "committed", "block_number": "0x1" },
                "block_number": "0x1",
            }})
            .to_string();
            let headers = "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length";
            write!(stream, "{headers}: {}\r\n\r\n", body.len()).unwrap();
            if String::from_utf8(request).unwrap().contains(stuck_method) {
                stuck.push(stream);
            } else {
                stream.write_all(body.as_bytes()).unwrap();
            }
        }
    });
    Http::new(url.parse().unwrap(), None).unwrap()
}

#[test]
fn requests_are_limited_by_the_remaining_time() {
    let wait = |stuck_method, commit_timeout, indexer_timeout| {
        let ckb = Ckb {
            transport: Box::new(stuck_ckb(stuck_method)),
            poll_interval: Duration::ZERO,
            commit_timeout,
            indexer_timeout,
        };
        let start = Instant::now();
        let result = ckb.wait(&Byte32::zero());
        assert!(start.elapsed() < LONG / 2);
        result
    };
    wait("nothing", LONG, LONG).unwrap();
    let result = wait("get_transaction", SHORT, LONG);
    assert_err(result, "is not confirmed to be committed");
    let result = wait("get_indexer_tip", LONG, SHORT);
    assert_err(result, "the indexer is not confirmed");
}

#[test]
fn status_is_consistent_if_there_are_new_blocks() {
    let env = Env::new(20, 5);
    env.append(100).unwrap();
    // A new block right after the tip is compared.
    let btc = env.btc.clone();
    let bitcoin = Changed(env.btc.client(), move |_, hash| {
        let tip = btc.client().tip_height().unwrap();
        btc.mine(tip, 1, 0);
        hash
    });
    let status = env.relayer.status(&env.instance, &bitcoin).unwrap();
    assert_eq!(env.bitcoin.tip_height().unwrap(), 21);
    assert_eq!(
        (
            &status["height"],
            &status["bitcoin_height"],
            &status["next"]
        ),
        (&json!(20), &json!(20), &json!("none"))
    );
    env.check(20, 0, "append");
}

#[test]
fn few_requests_are_required() {
    let env = Env::new(1100, 0);
    env.append(1000).unwrap();
    env.append(1000).unwrap();
    let count = Rc::new(RefCell::new(0));
    let counter = || {
        let count = count.clone();
        Changed(env.btc.client(), move |_, hash| {
            *count.borrow_mut() += 1;
            hash
        })
    };
    for fork_height in [1099, 1098, 777, 1, 0] {
        env.btc.mine(fork_height, 1101 - fork_height, 1);
        let (_, plan) = env.state().blocks.plan(&counter(), 1).unwrap();
        assert!(
            matches!(plan, Plan::Switch { fork_height: actual, .. } if actual == fork_height),
            "{fork_height}: {plan:?}"
        );
        assert!(count.take() <= 13);
    }

    // The history is not loaded to create a snapshot, except to wait for the transaction.
    env.ckb.0.borrow_mut().loaded_txs = 0;
    env.relayer.create_snapshot(&env.instance).unwrap();
    assert_eq!(env.ckb.0.borrow().loaded_txs, 1);
}

/// Returns the responses in order, then the count of requests.
fn get_from(statuses: &'static [&'static str]) -> (Result<String>, usize) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/api/", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        for (index, status) in statuses.iter().enumerate() {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 1024];
            let size = stream.read(&mut request).unwrap();
            assert!(request[..size].starts_with(b"GET /api/blocks/tip/height "));
            let body = index.to_string();
            let response = format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
        }
        // More requests would be left here.
        listener.set_nonblocking(true).unwrap();
        statuses.len() + usize::from(listener.accept().is_ok())
    });
    let result = get(url.parse().unwrap(), Duration::ZERO).unwrap()("blocks/tip/height");
    (result, server.join().unwrap())
}

#[test]
fn temporary_errors_are_retried() {
    let (result, count) = get_from(&["429 Too Many", "503 Unavailable", "200 OK"]);
    assert_eq!((result.unwrap().as_str(), count), ("2", 3));
    let (result, count) = get_from(&["404 Not Found"]);
    assert!(result.is_err() && count == 1);
    let (result, count) = get_from(&["500 Error"; 5]);
    assert!(result.is_err() && count == 5);
}

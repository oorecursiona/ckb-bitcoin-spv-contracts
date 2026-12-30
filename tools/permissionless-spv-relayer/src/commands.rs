//! Builds and sends the transactions.

use std::{thread::sleep, time::Duration};

use anyhow::{bail, ensure, Context as _, Result};
use ckb_hash::{blake2b_256, new_blake2b};
use ckb_types::{
    bytes::Bytes,
    core::TransactionView,
    packed::{CellInput, OutPoint},
    prelude::*,
};
use permissionless_spv_core::{append, create, switch, Head, Network, Rules};
use serde_json::{json, Value};

use crate::{
    bitcoin::{display, Bitcoin, RawHeader},
    ckb::{Ckb, LiveCell},
    instance::{Code, Deployment, Instance, HASH_TYPE},
    state::{core, find_cells, Plan, State, WaitReason},
    wallet::{code_dep, output, Draft, Input, Wallet},
};

const SINCE_ABSOLUTE_TIMESTAMP: u64 = 0x4000_0000_0000_0000;
const SINCE_RELATIVE_BLOCKS: u64 = 0x8000_0000_0000_0000;
/// How many headers could be submitted in a transaction by default.
pub const MAX_HEADERS: u32 = 1000;
const MAX_FUTURE_BLOCK_TIME: u32 = 2 * 60 * 60;

pub struct Relayer {
    pub ckb: Ckb,
    pub wallet: Wallet,
}

/// The parameters of an instance which are chosen by its creator.
pub struct Params {
    pub network: Network,
    pub checkpoint_height: u32,
    pub snapshot_retention: u32,
}

impl Relayer {
    /// Returns the transaction before it's committed, so that the caller could save the parameters.
    fn send(&self, name: &str, draft: Draft) -> Result<TransactionView> {
        let tx = self.wallet.complete(&self.ckb, draft)?;
        let cycles = self.ckb.estimate_cycles(&tx).context(name.to_owned())?;
        self.ckb.send(&tx).context(name.to_owned())?;
        let size = tx.data().as_slice().len();
        println!("{name}: {:#x}, {cycles} cycles, {size} bytes", tx.hash());
        Ok(tx)
    }

    fn send_and_wait(&self, name: &str, draft: Draft) -> Result<()> {
        let tx = self.send(name, draft)?;
        self.ckb.wait(&tx.hash())
    }

    /// Deploys the code. It can't be upgraded, but the owner is able to destroy the cells.
    pub fn deploy(
        &self,
        lock: Bytes,
        type_: Bytes,
        save: impl FnOnce(&Deployment) -> Result<()>,
    ) -> Result<()> {
        let outputs = [&lock, &type_]
            .into_iter()
            .map(|code| Ok((output(self.wallet.lock.clone(), None, code)?, code.clone())))
            .collect::<Result<_>>()?;
        let tx = self.send(
            "deploy",
            Draft {
                outputs,
                ..Default::default()
            },
        )?;
        let code = |index: u32, code: &Bytes| Code {
            out_point: OutPoint::new(tx.hash(), index).into(),
            data_hash: blake2b_256(code).into(),
        };
        save(&Deployment {
            permissionless_lock: code(0, &lock),
            permissionless_spv_type: code(1, &type_),
        })?;
        self.ckb.wait(&tx.hash())
    }

    pub fn create(
        &self,
        bitcoin: &dyn Bitcoin,
        deployment: Deployment,
        params: &Params,
        save: impl FnOnce(&Instance) -> Result<()>,
    ) -> Result<()> {
        // The rules can't be changed after the instance is created.
        bitcoin.check_network(params.network)?;
        let rules = Rules {
            network: params.network as u8,
            snapshot_retention: params.snapshot_retention,
            lock_code_hash: deployment.permissionless_lock.data_hash.0,
            lock_hash_type: HASH_TYPE.into(),
            checkpoint: bitcoin.context(params.checkpoint_height)?,
        };
        let (head, guard) = core(create(&rules))?;

        // The uid is calculated from the first input and the index of the first output.
        let cells = self.wallet.cells(&self.ckb)?;
        let first = cells.into_iter().next().context("no available cell")?;
        let mut hasher = new_blake2b();
        hasher.update(CellInput::new(first.out_point.clone(), 0).as_slice());
        hasher.update(&0u64.to_le_bytes());
        let mut uid = [0; 32];
        hasher.finalize(&mut uid);

        let instance = Instance::new(deployment, uid, &rules);
        let state_output = |data: &[u8]| -> Result<_> {
            let cell = output(instance.lock()?, Some(instance.state_type()?), data)?;
            Ok((cell, data.to_vec().into()))
        };
        let tx = self.send(
            "create",
            Draft {
                deps: vec![instance.deployment.permissionless_spv_type.dep()],
                inputs: vec![first.into()],
                outputs: vec![
                    state_output(&head.to_bytes())?,
                    state_output(&guard.to_bytes())?,
                ],
                output_type: Some(rules.to_bytes().to_vec().into()),
                ..Default::default()
            },
        )?;
        save(&instance)?;
        self.ckb.wait(&tx.hash())
    }

    pub fn append(
        &self,
        instance: &Instance,
        bitcoin: &dyn Bitcoin,
        max_headers: u32,
    ) -> Result<()> {
        let state = State::load(&self.ckb, instance)?;
        match state.blocks.plan(bitcoin, max_headers)?.1 {
            Plan::Append { headers } => self.send_headers(instance, &state, None, &headers),
            plan => bail!("can't append headers: {}", describe(&plan)),
        }
    }

    pub fn switch(
        &self,
        instance: &Instance,
        bitcoin: &dyn Bitcoin,
        max_headers: u32,
    ) -> Result<()> {
        let state = State::load(&self.ckb, instance)?;
        match state.blocks.plan(bitcoin, max_headers)?.1 {
            Plan::Switch {
                fork_height,
                headers,
            } => self.send_headers(instance, &state, Some(fork_height), &headers),
            plan => bail!("can't switch to another chain: {}", describe(&plan)),
        }
    }

    /// Appends headers, or switches to another chain. Returns `false` if there is nothing to do.
    pub fn update(
        &self,
        instance: &Instance,
        bitcoin: &dyn Bitcoin,
        max_headers: u32,
    ) -> Result<bool> {
        let state = State::load(&self.ckb, instance)?;
        let (fork_height, headers) = match state.blocks.plan(bitcoin, max_headers)?.1 {
            Plan::UpToDate | Plan::Wait(_) => return Ok(false),
            Plan::Append { headers } => (None, headers),
            Plan::Switch {
                fork_height,
                headers,
            } => (Some(fork_height), headers),
        };
        self.send_headers(instance, &state, fork_height, &headers)?;
        Ok(true)
    }

    /// Keeps the instance up to date, never returns.
    ///
    /// Errors are expected: a block could be too early to be submitted, another relayer could have
    /// updated the instance, or a node could be unavailable. So always try again.
    pub fn follow(
        &self,
        instance: &Instance,
        bitcoin: &dyn Bitcoin,
        max_headers: u32,
        interval: Duration,
    ) -> ! {
        loop {
            match self.update(instance, bitcoin, max_headers) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(err) => eprintln!("try again later: {err:#}"),
            }
            sleep(interval);
        }
    }

    fn send_headers(
        &self,
        instance: &Instance,
        state: &State,
        fork_height: Option<u32>,
        headers: &[RawHeader],
    ) -> Result<()> {
        let rules = instance.rules()?;
        // Check the proof before sending it.
        let (name, proof, transition, guard) = match fork_height {
            None => {
                let proof = state.blocks.append_proof(headers)?;
                let transition = core(append(&rules, &state.head, &proof))?;
                ("append", proof, transition, None)
            }
            Some(fork_height) => {
                let proof = state.blocks.switch_proof(fork_height, headers)?;
                let (transition, guard) = core(switch(&rules, &state.head, &state.guard, &proof))?;
                ("switch", proof, transition, Some(guard))
            }
        };

        let head = transition.head;
        let since = u64::from(transition.max_time.saturating_sub(MAX_FUTURE_BLOCK_TIME));
        let mut draft = Draft {
            deps: vec![
                instance.deployment.permissionless_lock.dep(),
                instance.deployment.permissionless_spv_type.dep(),
            ],
            inputs: vec![Input {
                cell: state.head_cell.clone(),
                since: SINCE_ABSOLUTE_TIMESTAMP | since,
            }],
            outputs: vec![(
                state.head_cell.output.clone(),
                head.to_bytes().to_vec().into(),
            )],
            input_type: Some([rules.to_bytes().to_vec(), proof].concat().into()),
            ..Default::default()
        };
        if let Some(guard) = guard {
            draft.inputs.push(state.guard_cell.clone().into());
            let data = guard.to_bytes().to_vec().into();
            draft.outputs.push((state.guard_cell.output.clone(), data));
        }
        let name = format!(
            "{name} {} headers, the new tip is {}",
            headers.len(),
            head.context.height
        );
        self.send_and_wait(&name, draft)
    }

    pub fn create_snapshot(&self, instance: &Instance) -> Result<()> {
        // The history is not required.
        let (head_cell, _) = find_cells(&self.ckb, instance)?;
        let data = core(Head::from_slice(&head_cell.data))?
            .snapshot()
            .to_bytes();
        let type_ = Some(instance.snapshot_type()?);
        let draft = Draft {
            deps: vec![
                instance.deployment.permissionless_spv_type.dep(),
                code_dep(head_cell.out_point),
            ],
            outputs: vec![(
                output(self.wallet.lock.clone(), type_, &data)?,
                data.to_vec().into(),
            )],
            ..Default::default()
        };
        self.send_and_wait("create a snapshot", draft)
    }

    fn snapshots(&self, instance: &Instance) -> Result<Vec<LiveCell>> {
        let mut cells = self.ckb.cells_by_type(&instance.snapshot_type()?)?;
        cells.retain(|cell| cell.output.lock() == self.wallet.lock);
        Ok(cells)
    }

    /// Destroys all snapshots of this wallet which have been kept long enough.
    pub fn destroy_snapshots(&self, instance: &Instance) -> Result<()> {
        let rules = instance.rules()?;
        let retention = u64::from(rules.snapshot_retention);
        let tip = self.ckb.tip_number()?;
        let mut cells = self.snapshots(instance)?;
        cells.retain(|cell| cell.block_number + retention <= tip);
        ensure!(!cells.is_empty(), "no snapshot could be destroyed now");
        let draft = Draft {
            deps: vec![instance.deployment.permissionless_spv_type.dep()],
            inputs: cells
                .into_iter()
                .map(|cell| Input {
                    cell,
                    since: SINCE_RELATIVE_BLOCKS | retention,
                })
                .collect(),
            input_type: Some(rules.to_bytes().to_vec().into()),
            ..Default::default()
        };
        self.send_and_wait("destroy snapshots", draft)
    }

    pub fn status(&self, instance: &Instance, bitcoin: &dyn Bitcoin) -> Result<Value> {
        let state = State::load(&self.ckb, instance)?;
        let (mut bitcoin_height, mut plan) = state.blocks.plan(bitcoin, 1)?;
        if matches!(plan, Plan::Switch { .. }) {
            // The first header is not enough to know whether the other chain has more work.
            (bitcoin_height, plan) = state.blocks.plan(bitcoin, MAX_HEADERS)?;
        }
        let wait_reason = match plan {
            Plan::Wait(reason) => Some(reason),
            _ => None,
        };
        let context = &state.head.context;
        Ok(json!({
            "height": context.height,
            "block_hash": display(&context.block_hash),
            "chainwork": display(&context.chainwork),
            "bits": format!("{:08x}", context.bits),
            "period_bits": format!("{:08x}", context.period_bits),
            "history_root": hex::encode(state.head.history_root),
            "blocks": state.blocks.count(),
            "generation": state.head.generation,
            "recent_fork_heights": state.guard.recent_fork_heights,
            "snapshots": self.snapshots(instance)?.len(),
            "bitcoin_height": bitcoin_height,
            "next": match plan {
                Plan::UpToDate => "none",
                Plan::Wait(_) => "wait",
                Plan::Append { .. } => "append",
                Plan::Switch { .. } => "switch",
            },
            "wait_reason": wait_reason,
        }))
    }
}

fn describe(plan: &Plan) -> String {
    match plan {
        Plan::UpToDate => "the instance is up to date".to_owned(),
        Plan::Wait(reason) => {
            let reason = match reason {
                WaitReason::Behind => "the Bitcoin node has fewer blocks than the instance",
                WaitReason::LessWork => "the other chain has less work",
                WaitReason::EqualWork => "the other chain has the same work",
            };
            format!("{reason}, wait for the next block")
        }
        Plan::Append { .. } => "the chain is not changed, use `append`".to_owned(),
        Plan::Switch { fork_height, .. } => {
            format!("the chain is changed after the block {fork_height}, use `switch`")
        }
    }
}

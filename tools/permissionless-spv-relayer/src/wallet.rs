//! Pays for transactions, and signs them.

use anyhow::{ensure, Context as _, Result};
use ckb_hash::{blake2b_256, new_blake2b};
use ckb_types::{
    bytes::Bytes,
    core::{Capacity, DepType, ScriptHashType, TransactionBuilder, TransactionView},
    h256, packed,
    packed::{CellDep, CellInput, CellOutput, OutPoint, Script, WitnessArgs},
    prelude::*,
    H256,
};
use secp256k1::{Message, Secp256k1, SecretKey};

use crate::ckb::{Ckb, LiveCell};

/// The type script hash of `secp256k1_blake160_sighash_all`, which is the default lock.
const SIGHASH_CODE_HASH: H256 =
    h256!("0x9bd7e06f3ecf4be0f2fcd2188b23f1b9fcc88e5d4b65a8637b17723bbda3cce8");
const SIGNATURE_SIZE: usize = 65;

pub struct Wallet {
    key: SecretKey,
    pub lock: Script,
    dep_group: OutPoint,
    /// In shannons per 1000 bytes.
    pub fee_rate: u64,
}

#[derive(Clone)]
pub struct Input {
    pub cell: LiveCell,
    pub since: u64,
}

impl From<LiveCell> for Input {
    fn from(cell: LiveCell) -> Self {
        Self { cell, since: 0 }
    }
}

/// A transaction without fees, change and signatures.
#[derive(Default)]
pub struct Draft {
    pub deps: Vec<CellDep>,
    pub inputs: Vec<Input>,
    pub outputs: Vec<(CellOutput, Bytes)>,
    /// `input_type` and `output_type` of the first witness.
    pub input_type: Option<Bytes>,
    pub output_type: Option<Bytes>,
}

pub fn code_dep(out_point: OutPoint) -> CellDep {
    CellDep::new_builder().out_point(out_point).build()
}

/// A cell whose capacity is the minimum.
pub fn output(lock: Script, type_: Option<Script>, data: &[u8]) -> Result<CellOutput> {
    Ok(CellOutput::new_builder()
        .lock(lock)
        .type_(type_.pack())
        .build_exact_capacity(Capacity::bytes(data.len())?)?)
}

fn capacity_of(output: &CellOutput) -> u64 {
    output.capacity().unpack()
}

impl Wallet {
    pub fn new(key: SecretKey, dep_group: OutPoint, fee_rate: u64) -> Self {
        let public_key = key.public_key(&Secp256k1::new()).serialize();
        let lock = Script::new_builder()
            .code_hash(SIGHASH_CODE_HASH.pack())
            .hash_type(ScriptHashType::Type.into())
            .args(blake2b_256(public_key)[..20].pack())
            .build();
        Self {
            key,
            lock,
            dep_group,
            fee_rate,
        }
    }

    pub fn cells(&self, ckb: &Ckb) -> Result<Vec<LiveCell>> {
        ckb.plain_cells(&self.lock)
    }

    /// Adds inputs to pay for the outputs and the fee, then signs the transaction.
    pub fn complete(&self, ckb: &Ckb, mut draft: Draft) -> Result<TransactionView> {
        let mut unused = self.cells(ckb)?;
        unused.retain(|cell| {
            let is_used = |input: &Input| input.cell.out_point == cell.out_point;
            !draft.inputs.iter().any(is_used)
        });
        let mut unused = unused.into_iter();

        let paid: u64 = draft
            .outputs
            .iter()
            .map(|(cell, _)| capacity_of(cell))
            .sum();
        let change = output(self.lock.clone(), None, &[])?;
        let min_change = capacity_of(&change);
        draft.outputs.push((change, Bytes::new()));
        loop {
            let provided: u64 = draft
                .inputs
                .iter()
                .map(|input| capacity_of(&input.cell.output))
                .sum();
            let tx = self.build(&draft);
            // 4 bytes for the offset of the transaction in a block.
            let size = tx.data().serialized_size_in_block() as u64;
            let fee = (size * self.fee_rate).div_ceil(1000);
            if let Some(rest) = provided
                .checked_sub(paid + fee)
                .filter(|rest| *rest >= min_change)
            {
                if let Some((change, _)) = draft.outputs.last_mut() {
                    *change = change.clone().as_builder().capacity(rest.pack()).build();
                }
                return self.sign(&draft, self.build(&draft));
            }
            let cell = unused.next().with_context(|| {
                format!(
                    "no enough capacity: {} CKB is required, but only {} CKB is available for {}",
                    (paid + fee + min_change) / 100_000_000,
                    provided / 100_000_000,
                    self.lock
                )
            })?;
            draft.inputs.push(cell.into());
        }
    }

    fn is_signed_by_this(&self, input: &Input) -> bool {
        input.cell.output.lock() == self.lock
    }

    /// The signature is filled with zeros.
    fn build(&self, draft: &Draft) -> TransactionView {
        let first_signed = draft
            .inputs
            .iter()
            .position(|input| self.is_signed_by_this(input));
        let witnesses = (0..draft.inputs.len()).map(|index| {
            let mut witness = WitnessArgs::new_builder();
            if index == 0 {
                witness = witness
                    .input_type(draft.input_type.clone().pack())
                    .output_type(draft.output_type.clone().pack());
            }
            if Some(index) == first_signed {
                witness = witness.lock(Some(Bytes::from(vec![0; SIGNATURE_SIZE])).pack());
            } else if index != 0 {
                return packed::Bytes::default();
            }
            witness.build().as_bytes().pack()
        });
        let sighash_dep = CellDep::new_builder()
            .out_point(self.dep_group.clone())
            .dep_type(DepType::DepGroup.into())
            .build();
        TransactionBuilder::default()
            .cell_dep(sighash_dep)
            .cell_deps(draft.deps.iter().cloned())
            .inputs(
                draft
                    .inputs
                    .iter()
                    .map(|input| CellInput::new(input.cell.out_point.clone(), input.since)),
            )
            .outputs(draft.outputs.iter().map(|(output, _)| output.clone()))
            .outputs_data(draft.outputs.iter().map(|(_, data)| data.pack()))
            .witnesses(witnesses)
            .build()
    }

    /// Signs the first witness of the inputs which use the lock of this wallet.
    fn sign(&self, draft: &Draft, tx: TransactionView) -> Result<TransactionView> {
        let mut witnesses: Vec<packed::Bytes> = tx.witnesses().into_iter().collect();
        let signed: Vec<_> = (0..draft.inputs.len())
            .filter(|index| self.is_signed_by_this(&draft.inputs[*index]))
            .collect();
        ensure!(!signed.is_empty(), "nothing to sign");

        let mut hasher = new_blake2b();
        hasher.update(tx.hash().as_slice());
        for index in &signed {
            let witness = witnesses[*index].raw_data();
            hasher.update(&(witness.len() as u64).to_le_bytes());
            hasher.update(&witness);
        }
        let mut message = [0; 32];
        hasher.finalize(&mut message);

        let (id, signature) = Secp256k1::new()
            .sign_ecdsa_recoverable(&Message::from_digest(message), &self.key)
            .serialize_compact();
        let mut signature = signature.to_vec();
        signature.push(id.to_i32() as u8);

        let witness = WitnessArgs::from_slice(&witnesses[signed[0]].raw_data())?
            .as_builder()
            .lock(Some(Bytes::from(signature)).pack())
            .build();
        witnesses[signed[0]] = witness.as_bytes().pack();
        Ok(tx.as_advanced_builder().set_witnesses(witnesses).build())
    }
}

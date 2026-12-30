//! The type script is tested together with the permissionless lock.

mod create;
mod mainnet;
mod relayer;
mod snapshot;
mod testnet4;
mod update;

use ckb_testtool::{
    builtin::ALWAYS_SUCCESS,
    ckb_hash::blake2b_256,
    ckb_types::{
        bytes::Bytes,
        core::{Capacity, Cycle, ScriptHashType, TransactionBuilder},
        packed::*,
        prelude::*,
    },
    context::Context,
};

use crate::{prelude::*, utilities, Loader};

const CKB: u64 = 100_000_000;
const HEAD_CAP: u64 = 400 * CKB;
const GUARD_CAP: u64 = 300 * CKB;
// The owner lock in the design has 20 bytes of args.
const SNAPSHOT_CAP: u64 = 271 * CKB;
// What is left to the updater after creating a snapshot and paying the fee.
const CHANGE_CAP: u64 = 728 * CKB;

/// The same as the error codes of the type script.
mod code {
    use permissionless_spv_core::Error;

    pub const SHOULD_NOT_USE_TYPE_HASH: i8 = 0x10;
    pub const MODE_IS_UNKNOWN: i8 = 0x11;
    pub const OPERATION_IS_UNKNOWN: i8 = 0x12;
    pub const CELL_DUPLICATED: i8 = 0x13;
    pub const WITNESS_IS_MISSING: i8 = 0x14;
    pub const RULES_NOT_MATCHED: i8 = 0x15;
    pub const WITNESS_IS_MALFORMED: i8 = 0x16;
    pub const SHOULD_BE_TYPE: i8 = 0x17;
    pub const UID_IS_INCORRECT: i8 = 0x20;
    pub const LOCK_HASH_TYPE_IS_INCORRECT: i8 = 0x21;
    pub const LOCK_IS_INCORRECT: i8 = 0x22;
    pub const LOCK_CHANGED: i8 = 0x23;
    pub const CAPACITY_CHANGED: i8 = 0x24;
    pub const HEAD_IS_INCORRECT: i8 = 0x25;
    pub const GUARD_IS_INCORRECT: i8 = 0x26;
    pub const SINCE_IS_INCORRECT: i8 = 0x27;
    pub const SNAPSHOT_HEAD_NOT_FOUND: i8 = 0x30;
    pub const SNAPSHOT_IS_INCORRECT: i8 = 0x31;
    pub const SNAPSHOT_SINCE_IS_INCORRECT: i8 = 0x32;

    pub fn core(err: Error) -> i8 {
        err as i8
    }
}

#[derive(Debug, Clone, Copy)]
enum Expected {
    Passed,
    /// The type script fails with this code, all locks pass.
    TypeFailed(i8),
    /// A lock fails with this code.
    LockFailed(i8),
}
use Expected::*;

fn script(code: &Bytes, hash_type: ScriptHashType, args: &[u8]) -> Script {
    Script::new_builder()
        .code_hash(blake2b_256(code).pack())
        .hash_type(hash_type.into())
        .args(args.pack())
        .build()
}

fn type_code() -> Bytes {
    Loader::default().load_binary("permissionless-spv-type")
}

fn lock_code() -> Bytes {
    Loader::default().load_binary("permissionless-lock")
}

/// A lock which always passes.
fn owner_lock() -> Script {
    script(&ALWAYS_SUCCESS, ScriptHashType::Data1, &[0; 20])
}

#[derive(Clone)]
struct Cell {
    lock: Script,
    type_: Option<Script>,
    capacity: u64,
    data: Vec<u8>,
}

impl Cell {
    fn owner() -> Self {
        Self::change(1000 * CKB)
    }

    fn change(capacity: u64) -> Self {
        Self {
            lock: owner_lock(),
            type_: None,
            capacity,
            data: vec![],
        }
    }

    fn output(&self) -> CellOutput {
        CellOutput::new_builder()
            .capacity(self.capacity.pack())
            .lock(self.lock.clone())
            .type_(self.type_.clone().pack())
            .build()
    }

    fn assert_enough_capacity(&self) {
        let data_capacity = Capacity::bytes(self.data.len()).unwrap();
        assert!(!self.output().is_lack_of_capacity(data_capacity).unwrap());
    }
}

#[derive(Clone)]
struct Input {
    cell: Cell,
    since: u64,
}

impl From<Cell> for Input {
    fn from(cell: Cell) -> Self {
        Self { cell, since: 0 }
    }
}

type Field = Option<Vec<u8>>;

#[derive(Clone, Default)]
struct Tx {
    inputs: Vec<Input>,
    outputs: Vec<Cell>,
    deps: Vec<Cell>,
    /// Witnesses for the type scripts: the index, `input_type` and `output_type`.
    witnesses: Vec<(usize, Field, Field)>,
}

impl Tx {
    /// Out points are fixed, so the first input is known before the transaction is built.
    fn out_point(index: usize) -> OutPoint {
        OutPoint::new([index as u8 + 1; 32].pack(), 0)
    }

    fn edit(&self, edit: impl FnOnce(&mut Self)) -> Self {
        let mut tx = self.clone();
        edit(&mut tx);
        tx
    }

    /// The witness of the state cells or the snapshot cells.
    fn witness(&mut self) -> &mut Vec<u8> {
        let (_, input_type, output_type) = &mut self.witnesses[0];
        input_type.as_mut().or(output_type.as_mut()).unwrap()
    }

    /// The mocked chain doesn't check this, but the real one does.
    fn assert_capacity(&self) {
        self.inputs
            .iter()
            .map(|input| &input.cell)
            .chain(&self.deps)
            .chain(&self.outputs)
            .for_each(Cell::assert_enough_capacity);
        let inputs: u64 = self.inputs.iter().map(|input| input.cell.capacity).sum();
        let outputs: u64 = self.outputs.iter().map(|output| output.capacity).sum();
        assert!(inputs >= outputs, "inputs: {inputs}, outputs: {outputs}");
    }

    fn run(&self, expected: Expected) -> Cycle {
        self.run_in(&mut Context::default(), expected)
    }

    fn run_in(&self, context: &mut Context, expected: Expected) -> Cycle {
        utilities::setup();
        for code in [type_code(), lock_code(), ALWAYS_SUCCESS.clone()] {
            context.deploy_cell(code);
        }

        let mut inputs = Vec::new();
        for (index, Input { cell, since }) in self.inputs.iter().enumerate() {
            let out_point = Self::out_point(index);
            context.create_cell_with_out_point(
                out_point.clone(),
                cell.output(),
                cell.data.clone().into(),
            );
            inputs.push(CellInput::new(out_point, *since));
        }
        let deps: Vec<_> = self
            .deps
            .iter()
            .map(|cell| {
                let out_point = context.create_cell(cell.output(), cell.data.clone().into());
                CellDep::new_builder().out_point(out_point).build()
            })
            .collect();
        let mut witnesses = vec![Bytes::new(); inputs.len().max(self.outputs.len())];
        for (index, input_type, output_type) in &self.witnesses {
            let pack = |field: &Field| field.clone().map(Bytes::from).pack();
            witnesses[*index] = WitnessArgs::new_builder()
                .input_type(pack(input_type))
                .output_type(pack(output_type))
                .build()
                .as_bytes();
        }
        let outputs_data: Vec<Bytes> = self.outputs.iter().map(|c| c.data.clone().into()).collect();
        let tx = TransactionBuilder::default()
            .inputs(inputs)
            .outputs(self.outputs.iter().map(Cell::output))
            .outputs_data(outputs_data.pack())
            .cell_deps(deps)
            .witnesses(witnesses.pack())
            .build();
        let tx = context.complete_tx(tx);

        let (source, code) = match expected {
            Passed => {
                self.assert_capacity();
                return context.should_be_passed(&tx, 70_000_000).unwrap();
            }
            TypeFailed(code) => (".Type", code),
            LockFailed(code) => (".Lock", code),
        };
        let err = context
            .should_be_failed(&tx, 70_000_000)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains(source) && err.contains(&format!("error code {code} ")),
            "expected {expected:?}, but got: {err}"
        );
        0
    }
}

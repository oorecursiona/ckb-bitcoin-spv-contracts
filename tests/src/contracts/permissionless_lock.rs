use ckb_testtool::{
    builtin::ALWAYS_SUCCESS,
    ckb_types::{
        bytes::Bytes,
        core::{Capacity, ScriptHashType, TransactionBuilder},
        packed::*,
        prelude::*,
    },
    context::Context,
};

use crate::{prelude::*, utilities, Loader};

const HEAD: u8 = 1;
const GUARD: u8 = 2;

// All capacities are in shannons.
const CKB: u64 = 100_000_000;
const HEAD_CAP: u64 = 400 * CKB;
const GUARD_CAP: u64 = 300 * CKB;

// Same as the error codes of the contract.
const ARGS_IS_MALFORMED: i8 = 0x10;
const SHOULD_BE_LOCK: i8 = 0x11;
const SHOULD_NOT_USE_TYPE_HASH: i8 = 0x12;
const INPUT_IS_NOT_STATE_CELL: i8 = 0x20;
const INPUT_ROLE_DUPLICATED: i8 = 0x21;
const OUTPUT_NOT_FOUND: i8 = 0x30;
const OUTPUT_UNEXPECTED: i8 = 0x31;
const OUTPUT_LOCK_CHANGED: i8 = 0x32;
const OUTPUT_CAPACITY_CHANGED: i8 = 0x33;
const OUTPUT_IS_NOT_STATE_CELL: i8 = 0x34;
const ROLE_IS_MISSING: i8 = 0x40;

#[derive(Clone, Copy)]
enum Lock {
    Permissionless,
    // Same code, but the args is another state id.
    PermissionlessOfOther,
    // Owned by the updater.
    Owner,
}

#[derive(Clone, Copy)]
enum Type {
    None,
    State,
    // Same code, but the args is another one, such as a snapshot or another instance.
    Other,
    // Uses the permissionless lock as a type script.
    PermissionlessLock,
}

#[derive(Clone)]
struct Cell {
    lock: Lock,
    type_: Type,
    capacity: u64,
    data: Vec<u8>,
}

impl Cell {
    fn head(version: u8) -> Self {
        Self::state(HEAD, HEAD_CAP, version)
    }

    fn guard(version: u8) -> Self {
        Self::state(GUARD, GUARD_CAP, version)
    }

    fn state(role: u8, capacity: u64, version: u8) -> Self {
        Self {
            lock: Lock::Permissionless,
            type_: Type::State,
            capacity,
            data: vec![role, version, version],
        }
    }

    fn owner(capacity: u64) -> Self {
        Self {
            lock: Lock::Owner,
            type_: Type::None,
            capacity,
            data: vec![],
        }
    }

    fn snapshot() -> Self {
        Self::owner(271 * CKB).type_(Type::Other).data(&[HEAD])
    }

    fn lock(mut self, lock: Lock) -> Self {
        self.lock = lock;
        self
    }

    fn type_(mut self, type_: Type) -> Self {
        self.type_ = type_;
        self
    }

    fn capacity(mut self, capacity: u64) -> Self {
        self.capacity = capacity;
        self
    }

    fn data(mut self, data: &[u8]) -> Self {
        self.data = data.to_vec();
        self
    }
}

/// The mocked chain doesn't check this, but the real one does.
fn assert_enough_capacity(output: &CellOutput, data_len: usize) {
    let data_capacity = Capacity::bytes(data_len).expect("data capacity");
    let is_lack = output
        .is_lack_of_capacity(data_capacity)
        .expect("occupied capacity");
    assert!(!is_lack, "lack of capacity: {output}, data: {data_len}");
}

/// Runs a transaction whose permissionless lock uses `hash_type`, and its args is changed by
/// `edit_args`.
fn run_with_script(
    input_cells: &[Cell],
    output_cells: &[Cell],
    hash_type: ScriptHashType,
    edit_args: impl Fn(&mut Vec<u8>),
    expected: Result<(), i8>,
) {
    utilities::setup();

    let mut context = Context::default();
    let lock_out_point = context.deploy_cell(Loader::default().load_binary("permissionless-lock"));
    // The real type script checks the data. It's mocked here, so only the lock can fail.
    let mock_out_point = context.deploy_cell(ALWAYS_SUCCESS.clone());

    let mut build = |out_point: &OutPoint, hash_type: ScriptHashType, args: Vec<u8>| {
        context
            .build_script_with_hash_type(out_point, hash_type, args.into())
            .expect("script")
    };
    let state_type = build(&mock_out_point, ScriptHashType::Data1, vec![0; 65]);
    let other_type = build(&mock_out_point, ScriptHashType::Data1, vec![1; 65]);
    let owner_lock = build(&mock_out_point, ScriptHashType::Data1, vec![]);
    let args_of = |script: &Script| script.calc_script_hash().raw_data().to_vec();
    let lock = {
        let mut args = args_of(&state_type);
        edit_args(&mut args);
        build(&lock_out_point, hash_type, args)
    };
    let lock_of_other = build(&lock_out_point, hash_type, args_of(&other_type));

    let build_output = |cell: &Cell| {
        let cell_lock = match cell.lock {
            Lock::Permissionless => &lock,
            Lock::PermissionlessOfOther => &lock_of_other,
            Lock::Owner => &owner_lock,
        };
        let type_ = match cell.type_ {
            Type::None => None,
            Type::State => Some(state_type.clone()),
            Type::Other => Some(other_type.clone()),
            Type::PermissionlessLock => Some(lock.clone()),
        };
        CellOutput::new_builder()
            .capacity(cell.capacity.pack())
            .lock(cell_lock.clone())
            .type_(type_.pack())
            .build()
    };

    let inputs = input_cells
        .iter()
        .map(|cell| {
            let out_point = context.create_cell(build_output(cell), cell.data.clone().into());
            CellInput::new_builder().previous_output(out_point).build()
        })
        .collect::<Vec<_>>();
    let outputs_data = output_cells
        .iter()
        .map(|cell| Bytes::from(cell.data.clone()))
        .collect::<Vec<_>>();
    let tx = TransactionBuilder::default()
        .inputs(inputs)
        .outputs(output_cells.iter().map(build_output))
        .outputs_data(outputs_data.pack())
        .build();
    let tx = context.complete_tx(tx);

    match expected {
        Ok(()) => {
            for cell in input_cells.iter().chain(output_cells) {
                assert_enough_capacity(&build_output(cell), cell.data.len());
            }
            let _ = context.should_be_passed(&tx, MAX_CYCLES);
        }
        Err(code) => {
            let err = context
                .should_be_failed(&tx, MAX_CYCLES)
                .expect_err("should be failed")
                .to_string();
            assert!(
                err.contains(&format!("error code {code} ")),
                "expected error code {code}, but got: {err}"
            );
        }
    }
}

fn run_with_args(
    inputs: &[Cell],
    outputs: &[Cell],
    edit_args: impl Fn(&mut Vec<u8>),
    expected: Result<(), i8>,
) {
    run_with_script(inputs, outputs, ScriptHashType::Data1, edit_args, expected);
}

fn run(inputs: &[Cell], outputs: &[Cell], expected: Result<(), i8>) {
    run_with_args(inputs, outputs, |_| {}, expected);
}

#[test]
fn update_head() {
    run(&[Cell::head(0)], &[Cell::head(1)], Ok(()));
}

#[test]
fn update_guard() {
    run(&[Cell::guard(0)], &[Cell::guard(1)], Ok(()));
}

#[test]
fn update_head_and_guard() {
    run(
        &[Cell::head(0), Cell::guard(0)],
        &[Cell::head(1), Cell::guard(1)],
        Ok(()),
    );
}

#[test]
fn update_in_any_order_with_fee_and_snapshot() {
    run(
        &[Cell::owner(1000 * CKB), Cell::head(0), Cell::guard(0)],
        &[
            Cell::snapshot(),
            Cell::guard(1),
            Cell::owner(700 * CKB),
            Cell::head(1),
        ],
        Ok(()),
    );
}

#[test]
fn data_size_can_be_changed() {
    for data in [&[HEAD][..], &[HEAD, 1, 2, 3, 4, 5]] {
        run(&[Cell::head(0)], &[Cell::head(0).data(data)], Ok(()));
        run(&[Cell::head(0).data(data)], &[Cell::head(0)], Ok(()));
    }
}

#[test]
fn destroy_head() {
    run(
        &[Cell::head(0)],
        &[Cell::owner(HEAD_CAP)],
        Err(OUTPUT_NOT_FOUND),
    );
}

#[test]
fn destroy_guard_when_update_head() {
    run(
        &[Cell::head(0), Cell::guard(0)],
        &[Cell::head(1)],
        Err(OUTPUT_NOT_FOUND),
    );
}

#[test]
fn replace_guard_with_head() {
    // Even if both cells have the same capacity.
    run(
        &[Cell::head(0), Cell::guard(0).capacity(HEAD_CAP)],
        &[Cell::head(1), Cell::head(1)],
        Err(OUTPUT_UNEXPECTED),
    );
    run(
        &[Cell::guard(0).capacity(HEAD_CAP)],
        &[Cell::head(1)],
        Err(OUTPUT_UNEXPECTED),
    );
}

#[test]
fn add_state_cell() {
    run(
        &[Cell::head(0)],
        &[Cell::head(1), Cell::guard(1)],
        Err(OUTPUT_UNEXPECTED),
    );
    run(
        &[Cell::head(0)],
        &[Cell::head(1), Cell::head(1).lock(Lock::Owner)],
        Err(OUTPUT_UNEXPECTED),
    );
}

#[test]
fn change_lock() {
    for lock in [Lock::Owner, Lock::PermissionlessOfOther] {
        run(
            &[Cell::head(0)],
            &[Cell::head(1).lock(lock)],
            Err(OUTPUT_LOCK_CHANGED),
        );
        run(
            &[Cell::head(0), Cell::guard(0)],
            &[Cell::head(1), Cell::guard(1).lock(lock)],
            Err(OUTPUT_LOCK_CHANGED),
        );
    }
}

#[test]
fn change_type() {
    for type_ in [Type::None, Type::Other] {
        run(
            &[Cell::head(0)],
            &[Cell::head(1).lock(Lock::Owner).type_(type_)],
            Err(OUTPUT_NOT_FOUND),
        );
        run(
            &[Cell::head(0)],
            &[Cell::head(1).type_(type_)],
            Err(OUTPUT_IS_NOT_STATE_CELL),
        );
    }
}

#[test]
fn change_capacity() {
    for capacity in [HEAD_CAP - 1, HEAD_CAP + 1] {
        run(
            &[Cell::owner(100 * CKB), Cell::head(0)],
            &[Cell::head(1).capacity(capacity)],
            Err(OUTPUT_CAPACITY_CHANGED),
        );
    }
}

#[test]
fn move_capacity_between_head_and_guard() {
    // The total capacity is unchanged.
    run(
        &[Cell::head(0), Cell::guard(0)],
        &[
            Cell::head(1).capacity(GUARD_CAP),
            Cell::guard(1).capacity(HEAD_CAP),
        ],
        Err(OUTPUT_CAPACITY_CHANGED),
    );
}

#[test]
fn role_is_missing() {
    run(
        &[Cell::head(0)],
        &[Cell::head(1).data(&[])],
        Err(ROLE_IS_MISSING),
    );
    run(
        &[Cell::head(0).data(&[])],
        &[Cell::head(1)],
        Err(ROLE_IS_MISSING),
    );
}

#[test]
fn duplicated_role_in_inputs() {
    run(
        &[Cell::head(0), Cell::head(0)],
        &[Cell::head(1), Cell::head(1)],
        Err(INPUT_ROLE_DUPLICATED),
    );
}

#[test]
fn input_is_not_state_cell() {
    for type_ in [Type::None, Type::Other] {
        let cell = Cell::head(0).type_(type_);
        let cells = [cell.clone()];
        run(&cells, &cells, Err(INPUT_IS_NOT_STATE_CELL));
        run(
            &[Cell::head(0), cell.clone()],
            &[Cell::head(1), cell],
            Err(INPUT_IS_NOT_STATE_CELL),
        );
    }
}

#[test]
fn args_is_malformed() {
    let inputs = [Cell::head(0)];
    let outputs = [Cell::head(1)];
    let expected = Err(ARGS_IS_MALFORMED);
    run_with_args(&inputs, &outputs, |args| args.clear(), expected);
    run_with_args(&inputs, &outputs, |args| args.truncate(31), expected);
    run_with_args(&inputs, &outputs, |args| args.push(0), expected);
}

#[test]
fn args_is_not_matched() {
    run_with_args(
        &[Cell::head(0)],
        &[Cell::head(1)],
        |args| args[31] ^= 1,
        Err(INPUT_IS_NOT_STATE_CELL),
    );
}

#[test]
fn used_as_type() {
    run(
        &[Cell::owner(1000 * CKB)],
        &[Cell::owner(1000 * CKB).type_(Type::PermissionlessLock)],
        Err(SHOULD_BE_LOCK),
    );
}

#[test]
fn used_as_input_lock_and_output_type() {
    // The lock group passes, but the type group doesn't.
    run(
        &[Cell::head(0), Cell::owner(1000 * CKB)],
        &[
            Cell::head(1),
            Cell::owner(1000 * CKB).type_(Type::PermissionlessLock),
        ],
        Err(SHOULD_BE_LOCK),
    );
}

#[test]
fn other_output_uses_the_lock() {
    let change = Cell::owner(300 * CKB);
    for cell in [change, Cell::snapshot()] {
        let inputs = [Cell::owner(1000 * CKB), Cell::head(0)];
        run(&inputs, &[Cell::head(1), cell.clone()], Ok(()));

        let locked = cell.lock(Lock::Permissionless);
        for outputs in [
            [Cell::head(1), locked.clone()],
            [locked.clone(), Cell::head(1)],
        ] {
            run(&inputs, &outputs, Err(OUTPUT_IS_NOT_STATE_CELL));
        }
    }
}

#[test]
fn update_two_instances() {
    let of_other = |cell: Cell| {
        cell.lock(Lock::PermissionlessOfOther)
            .type_(Type::Other)
            .capacity(500 * CKB)
    };
    let inputs = [Cell::head(0), of_other(Cell::head(0))];
    run(&inputs, &[of_other(Cell::head(1)), Cell::head(1)], Ok(()));
    // Each instance is still checked.
    run(&inputs, &[of_other(Cell::head(1))], Err(OUTPUT_NOT_FOUND));
    run(&inputs, &[Cell::head(1)], Err(OUTPUT_NOT_FOUND));
}

#[test]
fn hash_type() {
    for (hash_type, expected) in [
        (ScriptHashType::Data1, Ok(())),
        (ScriptHashType::Data2, Ok(())),
        (ScriptHashType::Type, Err(SHOULD_NOT_USE_TYPE_HASH)),
    ] {
        run_with_script(
            &[Cell::head(0)],
            &[Cell::head(1)],
            hash_type,
            |_| {},
            expected,
        );
    }
}

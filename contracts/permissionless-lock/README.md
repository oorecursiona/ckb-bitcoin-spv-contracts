# Permissionless Lock

> [!WARNING]
> This contract has not been audited, and the type script it is designed to work with (`SpvType`)
> has not been implemented yet.

A lock script for the state cells (the **Head** cell and the **Guard** cell) of a Bitcoin SPV
instance. It doesn't verify any signature: anyone can consume these cells, but they have to be
recreated in the same transaction.

## Script

```yaml
Lock Script:
  code hash: "..."
  hash type: "data1" or later; not "type", so that the code can't be replaced
  args: "state_id"
```

`state_id` is the 32-byte type script hash of the Head cell and the Guard cell.

## Rules

The Head cell and the Guard cell share the same type script. They are told apart by their `role`,
**which has to be the first byte of the cell data**. So the data has to be encoded in a fixed layout
such as a molecule `struct`. A molecule `table`, which starts with its total size, or a version field
before the role doesn't work. This has to be settled with `SpvType` before this lock is deployed.

- The hash type is not "type", and `args` is exactly 32 bytes.

- Each input which uses this lock is a state cell, that is, its type script hash is `state_id`.
  Their roles are different from each other.

- Outputs whose type script hash is `state_id` match these inputs one-to-one by role, in any order.
  So a consumed cell can't be destroyed, and no extra state cell can be added.

- No other output uses this lock.

- The lock, the type and the capacity of each recreated cell are the same as the consumed one.

Only the data can be changed. The lock doesn't check the data except that the role is kept, this
**must** be done by the type script. Transaction fees have to be paid from other cells.

Any other cell that uses this lock can never be unlocked, don't send assets to it. The lock only
prevents this in the transactions which consume a state cell, since it doesn't run in the others.

## Requirements for the Type Script

This lock only keeps the roles and the capacities of the consumed cells. `SpvType` **must**:

- Accept only the valid roles. This lock keeps the role unchanged, but doesn't know which values are
  valid.

- Reject transactions that update the Guard cell alone. This lock accepts them.

- Check the code hash, the hash type and the `args` of this lock when an instance is created.
  This lock doesn't run when a cell which uses it is created. If the hash type or the `args` is wrong,
  the cells are created, but they can't be updated.

- Ensure that an instance has exactly one Head cell and one Guard cell, and that each state
  transition is valid.

Once `SpvType` is implemented, integration tests have to cover all of them, especially that the
transaction in the test `update_guard`, which this lock accepts, is rejected by `SpvType`.

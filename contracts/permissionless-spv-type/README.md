# Permissionless SPV Type

> [!WARNING]
> This contract has not been audited.

A type script for Bitcoin SPV clients that anyone can update. It only accepts valid Bitcoin headers,
and follows the chain with the most work. It works with the [permissionless lock].

The state transitions are in the crate [`permissionless-spv-core`], which doesn't depend on CKB.

## Cells

| Cell         | Lock                 | Mode | Count     | Updated when               |
| ------------ | -------------------- | ---- | --------- | -------------------------- |
| **Head**     | [permissionless lock] | 0    | 1         | headers are submitted      |
| **Guard**    | [permissionless lock] | 0    | 1         | the chain is switched      |
| **Snapshot** | any                  | 1    | on demand | never, it can be destroyed |

```yaml
Type Script:
  code hash: "..."
  hash type: "data1" or later; "type" is rejected, so that the code can't be replaced
  args: SpvTypeArgs
```

## Data Structures

All structures are the concatenation of their fields, and integers are little-endian. This is the
same as a molecule `struct`. Hashes of blocks are in the internal byte order, which is the reverse of
the order used by block explorers. `chainwork` is a little-endian 256-bit integer.

```rust
struct SpvTypeArgs {               // 65 bytes
    mode: u8,
    uid: [u8; 32],                 // calculated in the same way as the type id
    rules_hash: [u8; 32],          // blake2b_256(Rules)
}

struct Rules {                     // 166 bytes
    network: u8,                   // 0: mainnet, 1: signet, 2: regtest, 3: testnet4
    snapshot_retention: u32,       // in CKB blocks
    lock_code_hash: [u8; 32],      // the permissionless lock
    lock_hash_type: u8,            // 2: data1, 4: data2
    checkpoint: Context,
}

struct Head {                      // 169 bytes
    role: u8,                      // 1
    generation: u64,
    context: Context,
    history_root: [u8; 32],
}

struct Context {                   // 128 bytes
    height: u32,
    block_hash: [u8; 32],
    chainwork: [u8; 32],
    bits: u32,
    period_bits: u32,              // of the first block in this difficulty period
    prev_period_bits: u32,
    period_start_time: u32,
    last_times: [u32; 11],         // ordered by height, the first ones are not used if there are
                                   // fewer blocks since the genesis block
}

struct Guard {                     // 41 bytes
    role: u8,                      // 2
    generation: u64,
    recent_fork_heights: [u32; 8], // the last one is the latest fork
}

struct Snapshot {                  // 112 bytes
    generation: u64,
    height: u32,
    block_hash: [u8; 32],
    chainwork: [u8; 32],
    bits: u32,
    history_root: [u8; 32],
}
```

The rules are not stored on chain. **Users of an instance have to know its rules**, since anyone can
create an instance with any checkpoint, and blocks of regtest can be mined at no cost.

### History Root

`history_root` is the root of a Merkle Mountain Range. Its leaves are the contexts of all blocks from
the checkpoint to the tip. All hashes are `blake2b_256` with the personalization of CKB:

- `leaf = hash(0x00 | context)`
- `node = hash(0x01 | left | right)`
- `root = hash(0x02 | leaves_count as u32 | bagged_peaks)`, where peaks are bagged from right to
  left with `bagged = node(left_peak, bagged)`.

## Operations

"Proof" is the part of the witness after the rules. The witness is in the field `input_type` of the
`WitnessArgs` of the first input cell which uses this type script, or in the field `output_type` of
the first output cell if there is no such input cell.

| Operation         | Inputs      | Outputs     | Cell deps      | Witness         |
| ----------------- | ----------- | ----------- | -------------- | --------------- |
| Create            | -           | Head, Guard | -              | rules           |
| Append            | Head        | Head        | -              | rules and proof |
| Switch            | Head, Guard | Head, Guard | -              | rules and proof |
| Create Snapshot   | -           | Snapshot    | Head, or none if it's in the outputs | - |
| Destroy Snapshots | Snapshots   | -           | -              | rules           |

Any other combination is rejected, and so are extra bytes in the witness. In particular, the Guard
cell can't be updated alone, and the Head cell and the Guard cell can't be destroyed.

This script can't be used as a lock. Cells which use it as their lock can't be unlocked, except those
which also use it as their type.

A transaction which updates the Head cell can also create a snapshot, or destroy snapshots, but not
both: a snapshot can't be recycled into a new one in the same transaction.

### Create

- `uid` is `blake2b_256(first_input | index of the first output cell as u64)`.
- Both cells use the lock in the rules, whose args is their type script hash.
- The Head cell is the checkpoint. The generation and the fork heights are 0.
- `period_bits` of the checkpoint is not easier than the limit of the network, and `bits` follows
  from it: they are the same, except for the minimum difficulty of testnet4. The other fields of the
  checkpoint are not checked.

### Append

The proof is the concatenation of the MMR peaks of the current history, from the highest to the
lowest, and one or more 80-byte headers. For each header:

- The previous block hash is the hash of the last block.
- `nBits` is the result of the difficulty adjustment.
- The block hash is not greater than the target.
- The time is greater than the median time of the last 11 blocks, or of all blocks if there are fewer
  than 11.

Testnet4 has more rules, which are defined in [BIP 94]:

- Except for the first block of a difficulty period, if the time of a block is more than 20 minutes
  after the previous block, it has to use the minimum difficulty. Otherwise, it has to use the
  difficulty of the period, `period_bits`.
- The difficulty adjustment is based on `period_bits` rather than the difficulty of the last block.
- The first block of a difficulty period is not more than 600 seconds earlier than the previous
  block.

`since` of the Head cell is the absolute timestamp `max(times of headers) - 7200`, so CKB rejects the
transaction if a block is more than 2 hours in the future.

### Switch

The proof is the concatenation of:

- the context of the fork block, which is the last common block, it could be the checkpoint;
- the MMR peaks of the history before the fork block;
- the leaves of all blocks after the fork block in the current chain;
- the headers after the fork block in the new chain.

Besides the rules for headers and `since` which are the same as above:

- The fork block and the leaves are in the current history.
- The first block after the fork block is different in the two chains.
- The new chain has more work than the current one.
- The generations of both cells are increased by 1, and the height of the fork block is appended to
  `recent_fork_heights`.

### Snapshot

A snapshot is the same as the Head cell in the outputs, or the one in the cell deps if the Head cell
is not in the outputs.

To destroy snapshots, `since` of each of them has to be a relative block number which is not less
than `snapshot_retention`. The owner is checked by the lock.

## Limits

- Testnet3 is not supported.
- Only the rules above are checked. For example, the version of blocks, transactions, and the
  signatures of signet blocks are not checked.
- A header takes about 41,000 cycles. To replace 1000 blocks takes 49 to 51 million cycles and 112 KB
  of witness.

[permissionless lock]: ../permissionless-lock
[BIP 94]: https://github.com/bitcoin/bips/blob/master/bip-0094.mediawiki
[`permissionless-spv-core`]: ../../crates/permissionless-spv-core

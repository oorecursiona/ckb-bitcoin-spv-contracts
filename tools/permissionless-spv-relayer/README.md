# Permissionless SPV Relayer

> [!WARNING]
> This is a tool to test the contracts with real nodes. It isn't a service for production, and it
> refuses to run on the mainnet of CKB.

It deploys the [permissionless lock] and the [permissionless SPV type], creates an instance, and
follows a Bitcoin chain with it.

This crate isn't a member of the workspace in the root directory, so that its dependencies can't
change the versions which are used to build the contracts. Run `cargo` in this directory.

## Run With Local Nodes

`scripts/e2e.sh` starts a CKB devnet and a Bitcoin regtest node in Docker, goes through all
operations in about a minute, then removes the containers. It requires Docker, `jq`, `curl` and Rust
1.76.0, and the contracts have to be built in `build/release`. The images take about 110 MB to
download.

```bash
./scripts/e2e.sh
```

`scripts/testnet4.sh` only starts a CKB devnet. It creates an instance 20 blocks before the latest
difficulty adjustment of the Bitcoin testnet4, submits all headers after it, then follows new blocks
for 10 minutes. The headers are from the public API of `mempool.space`.

```bash
FOLLOW_SECONDS=600 ./scripts/testnet4.sh
```

It passes only if the instance has followed at least one new block and reached the best chain in time.
The exit status is 77 rather than 0 if nothing failed but this was not verified: there was no new
block, or there are two chains with the same work at the end. The latter is common on testnet4, the
instance keeps the first one until the next block. If the API is behind the instance, it fails.

## Usage

```bash
export CKB_RPC=http://127.0.0.1:8114    # the module `Indexer` has to be enabled
export CKB_KEY_FILE=path/to/key         # a private key in hex
export BTC_RPC=http://127.0.0.1:18443
export BTC_AUTH_FILE=path/to/.cookie    # `username:password`
# Or use a public API rather than a node:
export BTC_ESPLORA=https://mempool.space/testnet4/api

permissionless-spv-relayer deploy --lock LOCK_BINARY --type TYPE_BINARY
permissionless-spv-relayer create --network regtest --checkpoint 100 --snapshot-retention 10
permissionless-spv-relayer status
```

| Command             | Description                                                                   |
| ------------------- | ----------------------------------------------------------------------------- |
| `deploy`            | Deploys both contracts in a transaction                                       |
| `create`            | Creates an instance, whose checkpoint is a block of the Bitcoin node          |
| `status`            | Shows the state. `next` is `none`, `append`, `switch`, or `wait`              |
| `append`            | Submits the headers after the tip                                             |
| `switch`            | Switches to the best chain of the Bitcoin node if the tip is not in it        |
| `follow`            | Runs `append` or `switch` when necessary, until the process is stopped        |
| `create-snapshot`   | Creates a snapshot of the current state                                       |
| `destroy-snapshots` | Destroys all snapshots of the key which have been kept long enough            |

`status` compares the instance with the tip at `bitcoin_height`. If `next` is `wait`, there is nothing to
submit until the next block, and `wait_reason` is one of:

- `behind`: the Bitcoin node has the same chain, but fewer blocks.
- `less_work`: the Bitcoin node is on another chain, which has less work.
- `equal_work`: the Bitcoin node is on another chain, which has the same work. The first one is kept.

Each command except `follow` sends at most one transaction, and waits until it's committed. `append`
and `switch` submit at most `--max-headers` headers, which is 1000 by default. `switch` doesn't split
them, so the new chain has to have more work than the current one within this limit.

`deployment.json` and `instance.json` are saved in the data directory, `relayer-data` by default.
**Keep `instance.json`**: the rules in it are required to update the instance, and only their hash is
in the type script. The state isn't saved. It's restored from the transactions which updated the
instance, no matter who sent them, so each command takes longer if there were more updates.

`create` checks that the genesis block of the source is the one of `--network`, since the network can't
be changed after that. If both `BTC_ESPLORA` and `BTC_RPC` are set, `BTC_ESPLORA` is used.

A command fails if it can't confirm in time that its transaction is committed (`--commit-timeout`), and
that the indexer has reached the block of the transaction (`--indexer-timeout`). The transaction could
be committed anyway, so check it before trying again. `follow` always tries again by itself.

The public API is trusted when an instance is created, since the checkpoint is from it. It doesn't
provide the total work, so `chainwork` of the instance starts from 0 at the checkpoint. This is enough
to compare chains, but use a node to create an instance if the absolute value is required.

## Test

The nodes are simulated in the tests, but all scripts are executed. The contracts have to be built
before.

```bash
cargo +1.76.0 test --locked
```

[permissionless lock]: ../../contracts/permissionless-lock
[permissionless SPV type]: ../../contracts/permissionless-spv-type

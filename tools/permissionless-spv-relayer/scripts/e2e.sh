#!/usr/bin/env bash
#
# Runs the contracts and the relayer with a CKB devnet and a Bitcoin regtest node.
#
# Requires Docker, jq and cargo. The nodes run in new containers, which are removed at the end. The
# contracts have to be built before, they are in `build/release`.

# shellcheck source=common.sh
source "$(dirname "$0")/common.sh"

# It takes precedence over the local node.
unset BTC_ESPLORA

BITCOIN_IMAGE="bitcoin/bitcoin:28.1@sha256:f332e1117453886b704e8f985dc21594917e79422860effe7842f2aa45a3ac6e"
CHECKPOINT=100
RETENTION=10

# --- Nodes ---

btc() {
    docker exec "$bitcoin" bitcoin-cli -regtest -rpccookiefile=/tmp/cookie \
        -rpcclienttimeout=60 "$@"
}

# Mines blocks. Blocks with different scripts are different, even if they have the same parent.
mine() {
    local count=$1 script=$2
    # In batches, so that a call doesn't take too long.
    while [ "$count" -gt 0 ]; do
        local batch=$((count > 200 ? 200 : count))
        btc generatetodescriptor "$batch" "raw($script)" >/dev/null
        count=$((count - batch))
    done
}

# Drops the block at the height, and all blocks after it.
drop_from() {
    btc invalidateblock "$(btc getblockhash "$1")"
}

# --- Checks ---

# The current state has to be the same as the block in the Bitcoin node.
check() {
    local height=$1 generation=$2 next=$3 status
    status="$(relayer status)"
    local actual expected
    # The reason, if it has to wait.
    actual="$(jq -r '"\(.height) \(.generation) \(.wait_reason // .next)"' <<<"$status")"
    expected="$height $generation $next"
    [ "$actual" = "$expected" ] || fail "the status is '$actual', but '$expected' is expected"
    if [ "$next" = none ] || [ "$next" = append ]; then
        local hash work
        hash="$(btc getblockhash "$height")"
        work="$(btc getblockheader "$hash" | jq -r .chainwork)"
        [ "$(jq -r .block_hash <<<"$status")" = "$hash" ] || fail "the block hash is incorrect"
        [ "$(jq -r .chainwork <<<"$status")" = "$work" ] || fail "the chainwork is incorrect"
    fi
    echo "ok: height $height, generation $generation, next: $next"
}

check_snapshots() {
    [ "$(relayer status | jq .snapshots)" = "$1" ] || fail "there should be $1 snapshots"
    echo "ok: $1 snapshots"
}

rejected() {
    local expected=$1 output
    shift
    if output="$(relayer "$@" 2>&1)"; then
        fail "'$*' should be rejected"
    fi
    grep -qF -- "$expected" <<<"$output" || fail "unexpected error of '$*': $output"
    echo "ok: '$*' is rejected: $expected"
}

# --- Main ---

prepare

step "Start the nodes"
bitcoin="$(docker run --detach --publish 127.0.0.1::18443 "$BITCOIN_IMAGE" \
    -regtest -server -listen=0 -rpccookiefile=/tmp/cookie -rpccookieperms=all \
    -rpcbind=0.0.0.0 -rpcallowip=0.0.0.0/0)"
containers+=("$bitcoin")
BTC_RPC="http://$(address_of "$bitcoin" 18443)"
export BTC_RPC BTC_AUTH_FILE="$work_dir/cookie"

start_ckb
retry 60 btc getblockcount
docker exec "$bitcoin" cat /tmp/cookie >"$BTC_AUTH_FILE"
mine 120 51

step "Deploy the contracts, and create an instance"
deploy
relayer create --network regtest --checkpoint "$CHECKPOINT" --snapshot-retention "$RETENTION"
check 100 0 append

step "Append headers"
relayer append --max-headers 15
check 115 0 append
# Anyone can update the instance, not only the one who created it.
relayer --ckb-key-file "$CKB_KEY_FILE.other" append --max-headers 15
check 120 0 none
rejected "up to date" append

step "Switch to another chain"
drop_from 111
check 120 0 behind
mine 5 52
check 120 0 less_work
mine 5 52
check 120 0 equal_work
rejected "the other chain has the same work" switch
mine 5 52
check 120 0 switch
rejected "use \`switch\`" append
rejected "ChainworkIsNotGreater" switch --max-headers 10
relayer switch
check 125 1 none
mine 5 52
relayer append
check 130 1 none

step "Create a snapshot, and destroy it"
relayer create-snapshot
check_snapshots 1
rejected "no snapshot could be destroyed" destroy-snapshots
height="$(ckb_height)"
# A block per second.
retry 120 has_reached $((height + RETENTION + 1))
relayer destroy-snapshots
check_snapshots 0

step "Switch from the checkpoint"
drop_from 101
mine 31 53
relayer switch
check 131 2 none

step "Append 1000 blocks, and replace them, in a transaction each"
mine 1000 53
relayer append
check 1131 2 none
drop_from 132
mine 1001 54
relayer switch --max-headers 1001
check 1132 3 none

step "All passed"

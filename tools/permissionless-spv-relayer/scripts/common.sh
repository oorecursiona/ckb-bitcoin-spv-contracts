# Shared by the scripts which run the relayer with local nodes in Docker.
# shellcheck shell=bash

set -euo pipefail

CKB_IMAGE="nervos/ckb:v0.207.0@sha256:f83ee4c4fc61ddb9b069d33da0a3e336b2b2ff2f84ca519c95a1d8ab226acde4"
RUST_TOOLCHAIN="${RUST_TOOLCHAIN:-1.76.0}"

relayer_dir="$(cd "$(dirname "$0")/.." && pwd)"
top="$(cd "$relayer_dir/../.." && pwd)"
work_dir="$(mktemp -d)"
containers=()

# The exit status if nothing failed, but something was not verified.
NOT_VERIFIED=77
is_verified=true

cleanup() {
    local status=$?
    if ! "$is_verified"; then
        status=$NOT_VERIFIED
    elif [ "$status" -ne 0 ]; then
        # Other programs could use the same status, such as curl.
        [ "$status" -ne "$NOT_VERIFIED" ] || status=1
        echo "FAILED, logs of the nodes:" >&2
        for id in ${containers[@]+"${containers[@]}"}; do
            docker logs --tail 20 "$id" >&2 || true
        done
    fi
    # shellcheck disable=SC2046
    kill $(jobs -p) 2>/dev/null || true
    for id in ${containers[@]+"${containers[@]}"}; do
        docker rm --force --volumes "$id" >/dev/null || true
    done
    rm -rf "$work_dir"
    exit "$status"
}
trap cleanup EXIT

sha256() {
    if command -v sha256sum >/dev/null; then
        sha256sum "$@"
    else
        shasum -a 256 "$@"
    fi
}

step() {
    printf '\n== %s\n' "$*"
}

# Nothing failed, but it's not enough to pass.
not_verified() {
    step "NOT VERIFIED: $*, nothing failed"
    is_verified=false
    exit "$NOT_VERIFIED"
}

fail() {
    echo "error: $*" >&2
    exit 1
}

# Tries again each second until the command succeeds. It has to be finished in time.
retry() {
    local timeout=$1 end=$((SECONDS + $1))
    shift
    while [ "$SECONDS" -lt "$end" ]; do
        if "$@" >/dev/null 2>&1 && [ "$SECONDS" -lt "$end" ]; then
            return
        fi
        sleep 1
    done
    fail "'$*' has not succeeded in $timeout seconds"
}

ckb_rpc() {
    curl --silent --show-error --fail --max-time 5 --noproxy '*' -H 'Content-Type: application/json' "$CKB_RPC" \
        -d "{\"id\":0,\"jsonrpc\":\"2.0\",\"method\":\"$1\",\"params\":[]}"
}

ckb_height() {
    local height
    height="$(ckb_rpc get_tip_block_number | jq -er .result)" || return 1
    printf '%d' "$height"
}

# The CKB node has reached the height.
has_reached() {
    local height
    height="$(ckb_height)" || return 1
    [ "$height" -ge "$1" ]
}

address_of() {
    docker port "$1" "$2/tcp" | head -n 1
}

relayer() {
    "$bin" "$@"
}

# Checks the contracts, and builds the relayer.
prepare() {
    step "Check the contracts, and build the relayer"
    for name in permissionless-lock permissionless-spv-type; do
        [ -f "$top/build/release/$name" ] || fail "$name is not built"
    done
    (cd "$top" && grep permissionless checksums.txt | sha256 -c -) ||
        echo "warning: these are not the official binaries" >&2
    (cd "$relayer_dir" && cargo "+$RUST_TOOLCHAIN" build --locked)
    bin="${CARGO_TARGET_DIR:-$relayer_dir/target}/debug/permissionless-spv-relayer"
}

start_ckb() {
    local ckb
    # shellcheck disable=SC2016
    ckb="$(docker run --detach --publish 127.0.0.1::8114 --workdir /tmp --entrypoint sh "$CKB_IMAGE" -ec '
    mkdir devnet
    ckb init -C devnet --chain dev
    sed -i "s/^listen_address = .*/listen_address = \"0.0.0.0:8114\"/" devnet/ckb.toml
    # A block per second.
    sed -i "s/^value = .*/value = 1000/" devnet/ckb-miner.toml
    cat >>devnet/ckb.toml <<TOML

[block_assembler]
code_hash = "0x9bd7e06f3ecf4be0f2fcd2188b23f1b9fcc88e5d4b65a8637b17723bbda3cce8"
args = "0x0000000000000000000000000000000000000000"
hash_type = "type"
message = "0x"
TOML
    (sleep 3; exec ckb miner -C devnet) &
    exec ckb run -C devnet --indexer
')"
    containers+=("$ckb")
    CKB_RPC="http://$(address_of "$ckb" 8114)"
    export CKB_RPC CKB_KEY_FILE="$work_dir/key" RELAYER_DATA_DIR="$work_dir/data"
    retry 60 has_reached 3
    # The owners of the cells which are issued in the genesis block of any devnet. Their keys are
    # published in the chain spec.
    local keys
    keys="$(docker exec "$ckb" cat /tmp/devnet/specs/dev.toml |
        sed -n 's/^# issue for random generated private key: //p')"
    sed -n 1p <<<"$keys" >"$CKB_KEY_FILE"
    sed -n 2p <<<"$keys" >"$CKB_KEY_FILE.other"
}

deploy() {
    relayer deploy --lock "$top/build/release/permissionless-lock" \
        --type "$top/build/release/permissionless-spv-type"
}

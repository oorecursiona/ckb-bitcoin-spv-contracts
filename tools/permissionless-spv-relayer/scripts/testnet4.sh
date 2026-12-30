#!/usr/bin/env bash
#
# Follows the Bitcoin testnet4 with a CKB devnet, the headers are from a public API.
#
# Requires Docker, jq, curl and cargo. The contracts have to be built before, they are in
# `build/release`.
#
# Environment variables:
# - CHECKPOINT: 20 blocks before the latest difficulty adjustment by default.
# - SYNC_TIMEOUT: how many seconds the first synchronization could take.
# - FOLLOW_SECONDS: how many seconds to follow new blocks after that.
# - CATCH_UP_TIMEOUT: how many seconds the relayer could take to reach the tip at the end.
#
# Exit status:
# - 0: all passed, and at least one new block was followed.
# - 77: nothing failed, but following new blocks was not verified: there was no new block, or there are
#   two chains with the same work at the end, and the instance has to wait for the next block.
# - Others: failed.

# shellcheck source=common.sh
source "$(dirname "$0")/common.sh"

export BTC_ESPLORA="${BTC_ESPLORA:-https://mempool.space/testnet4/api}"
SYNC_TIMEOUT="${SYNC_TIMEOUT:-900}"
FOLLOW_SECONDS="${FOLLOW_SECONDS:-600}"
CATCH_UP_TIMEOUT="${CATCH_UP_TIMEOUT:-300}"

# When to give up, in `SECONDS`. There is no limit if it's empty.
deadline=
status='{}'

is_expired() {
    [ -n "$deadline" ] && [ "$SECONDS" -ge "$deadline" ]
}

# Runs a program, and stops it at the deadline. It can't be a function, otherwise only the subshell is
# stopped. There is no `timeout` on macOS.
limited() {
    ! is_expired || return 124
    "$@" &
    local pid=$!
    while kill -0 "$pid" 2>/dev/null; do
        if is_expired; then
            kill "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
            return 124
        fi
        sleep 0.2
    done
    wait "$pid"
}

api() {
    limited curl --silent --show-error --fail --retry 5 --max-time 60 "$BTC_ESPLORA/$1"
}

field() {
    jq -r ".$1" <<<"$status"
}

load_status() {
    if ! status="$(limited "$bin" status)"; then
        status='{}'
        return 1
    fi
}

# Succeeds only if the tip of the instance is the tip of the best chain.
is_synced() {
    local hash bits tip
    load_status || return 1
    [ "$(field next)" = none ] || return 1
    hash="$(field block_hash)"
    bits="$(api "block/$hash" | jq -r .bits)" || return 1
    [ "$(field bits)" = "$(printf '%08x' "$bits")" ] || fail "the bits of $hash are incorrect"
    # The last one, since there could be a new block after the status is loaded. The height and the
    # hash can't be from different chains in a single request.
    tip="$(api blocks/tip/hash)" || return 1
    [ "$hash" = "$tip" ]
}

# Another chain has the same work, so the first one is kept. It's common on testnet4, and different
# servers of the public API could be on different chains.
is_tied() {
    [ "$(field wait_reason)" = equal_work ]
}

show() {
    jq -c '{height, block_hash, bits, period_bits, blocks, generation, bitcoin_height, next,
        wait_reason}' <<<"$status"
}

# Waits until the condition is true, runs the command before each new attempt. Everything has to be
# finished in time. After a timeout, the status is loaded again to know the reason.
wait_until() {
    local condition=$1 timeout=$2
    shift 2
    deadline=$((SECONDS + timeout))
    while ! is_expired; do
        if "$condition" && ! is_expired; then
            deadline=
            show
            return
        fi
        "$@" || true
        sleep 2
    done
    deadline=$((SECONDS + 30))
    load_status || echo "the status is not available" >&2
    deadline=
    show
    return 1
}

is_synced_or_tied() {
    is_synced || is_tied
}

update() {
    case "$(field next)" in
    append) limited "$bin" append ;;
    switch) limited "$bin" switch ;;
    esac
}

check_follower() {
    kill -0 "$follower" 2>/dev/null || fail "the relayer has exited"
}

prepare

step "Start a CKB devnet"
start_ckb

tip="$(api blocks/tip/height)"
adjustment=$((tip - tip % 2016))
CHECKPOINT="${CHECKPOINT:-$((adjustment - 20))}"
echo "checkpoint: $CHECKPOINT, the latest adjustment: $adjustment, tip: $tip"

step "Deploy the contracts, and create an instance"
deploy
relayer create --network testnet4 --checkpoint "$CHECKPOINT" --snapshot-retention 10

step "Submit headers until the instance is synchronized"
wait_until is_synced_or_tied "$SYNC_TIMEOUT" update ||
    fail "the instance is not synchronized in $SYNC_TIMEOUT seconds"
old_height="$(field height)"
old_hash="$(field block_hash)"

step "Follow new blocks for $FOLLOW_SECONDS seconds"
# Not through the function, otherwise the process id is the one of a subshell.
"$bin" follow --interval 20 &
follower=$!
sleep "$FOLLOW_SECONDS"
check_follower
# Only the relayer in the background could update the instance now.
if ! wait_until is_synced "$CATCH_UP_TIMEOUT" check_follower; then
    check_follower
    ! is_tied || not_verified "another chain has the same work"
    fail "the instance is not synchronized in $CATCH_UP_TIMEOUT seconds"
fi
check_follower
kill "$follower"
wait "$follower" 2>/dev/null || true

[ "$(field block_hash)" != "$old_hash" ] ||
    not_verified "there was no new block in $FOLLOW_SECONDS seconds"
echo "followed: $old_height -> $(field height), $(field generation) switches in total"

step "All passed"

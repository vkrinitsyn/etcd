#!/usr/bin/env bash
# Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
#
# etcds end to end: three `etcds` nodes of one cluster, each a process of its own on this host
# (agent.md, "Running it standalone"), driven as a user drives etcd - by etcd's own `etcdctl`, and
# by the etcd client crate (tests/e2e_cluster.rs) - and one of them killed and started again.
# GitHub Actions runs it (.github/workflows/e2e.yml) with the binary built for line coverage; by
# hand: `cargo build`, etcdctl on the PATH (or ETCDCTL), then e2e/run.sh. E2E_CARGO_FEATURES: the
# features the client test is built with (the workflow's --all-features, as the binary).
#
# ## What is asserted
#
# K1 etcdctl: a put on one node is read on the others; a delete on another is gone everywhere;
#    a prefix get; `endpoint status` answers on every node, all naming one leader
# K2 etcdctl watch on one node prints the put made on another
# K3 etcdctl lease: a key with a lease granted on one node is on every node, and gone from
#    every node once the lease is revoked
# K4 a lock (the Lock service, in C1): two holders through two nodes run one after the other,
#    never together
# C1 the etcd client crate (tests/e2e_cluster.rs): put and delete, compare and swap, watch,
#    lease expiry, lock, a queue message across nodes, one leader
# F1 a node killed: the two left go on taking puts; started again, it loads the keys written
#    while it was down from a peer and takes new ones
# F2 the leader stopped: a lock is granted through the nodes left
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/.." && pwd)"
BIN="${ETCDS_BIN:-$ROOT/target/debug/etcds}"
CTL="${ETCDCTL:-etcdctl}"
WORK="${E2E_WORK:-$(mktemp -d /tmp/etcds-e2e.XXXXXX)}"
CLUSTER=6d1f0c2a-7b3e-4c5d-8e9f-0a1b2c3d4e5f
ID=(11111111-1111-4111-8111-111111111111 22222222-2222-4222-8222-222222222222 33333333-3333-4333-8333-333333333333)
PORT=(23791 23792 23793)
EP=("127.0.0.1:${PORT[0]}" "127.0.0.1:${PORT[1]}" "127.0.0.1:${PORT[2]}")
PEERS="http://${EP[0]},http://${EP[1]},http://${EP[2]}"
PID=("" "" "")
mkdir -p "$WORK"

PASS=0; FAIL=0
ok() { PASS=$((PASS + 1)); echo "  ok   $*"; }
bad() { FAIL=$((FAIL + 1)); echo "  FAIL $*"; }
check() { if [ "$2" = "$3" ]; then ok "$1"; else bad "$1: expected [$2], got [$3]"; fi; }
summary() { echo "== e2e: $PASS passed, $FAIL failed"; [ "$FAIL" = 0 ]; exit $?; }
stop() { # stop <i>: SIGTERM, a clean exit - an instrumented binary writes its counts then
	local p="${PID[$1]}"; [ -n "$p" ] || return 0
	kill -TERM "$p" 2>/dev/null
	for _ in $(seq 1 100); do kill -0 "$p" 2>/dev/null || break; sleep 0.1; done
	kill -KILL "$p" 2>/dev/null; PID[$1]=""
}
WP=""
finish() {
	[ -n "$WP" ] && kill "$WP" 2>/dev/null
	stop 0; stop 1; stop 2
	if [ "$FAIL" -gt 0 ]; then for f in "$WORK"/*.log; do [ -f "$f" ] && { echo "-- $f (tail)"; tail -20 "$f"; }; done; fi
}
trap finish EXIT
# node i's peers: itself and the nodes started before it. A node exits when it reaches no more than
# half of the peers it lists (ETCD-E030): the first starts alone, each next one joins those up and
# announces itself to them (member_add) - as tests/sys.rs bootstraps its cluster
peers_of() { local i u=""; for ((i = 0; i <= $1; i++)); do u+="${u:+,}http://${EP[$i]}"; done; echo "$u"; }
start() { # start <i>: node i, its config file, until it answers
	cat > "$WORK/node$1.yml" <<EOF
node: ${ID[$1]}
cluster: $CLUSTER
listen_client_urls: http://${EP[$1]}
initial_advertise_peer_urls: $(peers_of "$1")
log_level: info
EOF
	"$BIN" --config "$WORK/node$1.yml" >>"$WORK/node$1.log" 2>&1 &
	PID[$1]=$!
	for _ in $(seq 1 100); do ctl "$1" endpoint health >/dev/null 2>&1 && return 0; sleep 0.2; done
	return 1
}
ctl() { local i="$1"; shift; ETCDCTL_API=3 "$CTL" --endpoints="${EP[$i]}" --command-timeout=10s "$@"; }
val() { ctl "$1" get "$2" --print-value-only 2>/dev/null; }
until_val() { # until_val <i> <key> <want>: polled for 10 s, the value then
	for _ in $(seq 1 50); do [ "$(val "$1" "$2")" = "$3" ] && break; sleep 0.2; done
	val "$1" "$2"
}

echo "== etcds e2e: etcds $(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1), etcdctl $("$CTL" version 2>/dev/null | head -1), work in $WORK"
for i in 0 1 2; do start "$i" || { bad "node $i did not answer: $(tail -3 "$WORK/node$i.log" | tr '\n' ' ')"; summary; }; done
ok "the three nodes answer"
ok "three nodes up: ${EP[*]}"
sleep 2   # each has found its peers

# ── K1 put, get, delete ─────────────────────────────────────────────────────
check "K1 a put on node 0" "OK" "$(ctl 0 put /e2e/k1/a one 2>&1)"
check "K1 ...is read on node 1" "one" "$(until_val 1 /e2e/k1/a one)"
check "K1 ...and on node 2" "one" "$(until_val 2 /e2e/k1/a one)"
ctl 1 put /e2e/k1/b two >/dev/null
until_val 0 /e2e/k1/b two >/dev/null
check "K1 a prefix get on node 0 lists both" "/e2e/k1/a /e2e/k1/b" "$(ctl 0 get /e2e/k1/ --prefix --keys-only 2>/dev/null | grep -v '^$' | tr '\n' ' ' | sed 's/ $//')"
ctl 2 del /e2e/k1/a >/dev/null
check "K1 a delete on node 2 is gone on node 0" "" "$(until_val 0 /e2e/k1/a "")"
check "K1 ...and on node 1" "" "$(until_val 1 /e2e/k1/a "")"
leaders="$(for i in 0 1 2; do ctl "$i" endpoint status -w json 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin)[0]["Status"]["leader"])'; done | sort -u)"
[ "$(wc -l <<< "$leaders")" = 1 ] && [ -n "$leaders" ] && [ "$leaders" != 0 ] && ok "K1 endpoint status answers on every node, one leader: $leaders" \
	|| bad "K1 endpoint status leaders: $(tr '\n' ' ' <<< "$leaders")"

# ── K2 watch ────────────────────────────────────────────────────────────────
# etcdctl itself in the background, not through ctl(): $! is then the watch, which the kill below
# ends - through the function it was the subshell, and each run left an etcdctl watching behind
ETCDCTL_API=3 "$CTL" --endpoints="${EP[2]}" --command-timeout=10s watch /e2e/k2/ --prefix >"$WORK/watch.out" 2>&1 &
WP=$!
sleep 1
ctl 0 put /e2e/k2/x seen >/dev/null
for _ in $(seq 1 50); do grep -q '^seen$' "$WORK/watch.out" && break; sleep 0.2; done
kill "$WP" 2>/dev/null; wait "$WP" 2>/dev/null
check "K2 a watch on node 2 printed node 0's put" "PUT /e2e/k2/x seen" "$(head -3 "$WORK/watch.out" | tr '\n' ' ' | sed 's/ $//')"

# ── K3 lease ────────────────────────────────────────────────────────────────
lease="$(ctl 1 lease grant 60 2>/dev/null | awk '/granted/ {print $2}')"
[ -n "$lease" ] && ok "K3 a lease granted on node 1: $lease" || bad "K3 no lease granted"
ctl 1 put /e2e/k3/k leased --lease="$lease" >/dev/null 2>&1
check "K3 the leased key is on node 0" "leased" "$(until_val 0 /e2e/k3/k leased)"
check "K3 ...and on node 2" "leased" "$(until_val 2 /e2e/k3/k leased)"
ctl 0 lease revoke "$lease" >/dev/null 2>&1 || bad "K3 the revoke on node 0"
for i in 0 1 2; do check "K3 revoked: the key is gone from node $i" "" "$(until_val "$i" /e2e/k3/k "")"; done

# ── K4 lock ─────────────────────────────────────────────────────────────────
# through the Lock service, in C1 (two_holders_through_two_nodes_run_one_after_the_other):
# etcdctl's `lock` is etcd's client-side mutex over key revisions, which etcds has none of
# (agent.md) - it is no client of the Lock service

# ── C1 the etcd client crate ────────────────────────────────────────────────
if ETCDS_E2E_ENDPOINTS="http://${EP[0]},http://${EP[1]},http://${EP[2]}" cargo test --manifest-path "$ROOT/Cargo.toml" \
	${E2E_CARGO_FEATURES:-} --test e2e_cluster -- --test-threads 4 >"$WORK/client.log" 2>&1; then
	ok "C1 the etcd client crate: $(grep -E '^test result' "$WORK/client.log" | tail -1)"
else
	bad "C1 the etcd client crate: $(grep -E '^test .* FAILED|panicked' "$WORK/client.log" | head -5 | tr '\n' ' ')"
fi

# ── F1 a node killed ────────────────────────────────────────────────────────
kill -KILL "${PID[2]}"; wait "${PID[2]}" 2>/dev/null; PID[2]=""
ctl 2 get /e2e/k1/b >/dev/null 2>&1 && bad "F1 node 2 still answers after its kill" || ok "F1 node 2 killed: it answers no more"
check "F1 node 0 still takes a put" "OK" "$(ctl 0 put /e2e/f1/while-down yes 2>&1)"
check "F1 ...which node 1 has" "yes" "$(until_val 1 /e2e/f1/while-down yes)"
start 2 || bad "F1 node 2 did not start again: $(tail -3 "$WORK/node2.log" | tr '\n' ' ')"
check "F1 node 2 started again loads the key written while it was down" "yes" "$(until_val 2 /e2e/f1/while-down yes)"
check "F1 ...and keys from before" "two" "$(until_val 2 /e2e/k1/b two)"
ctl 1 put /e2e/f1/after back >/dev/null
check "F1 ...and takes new ones" "back" "$(until_val 2 /e2e/f1/after back)"

# ── F2 the leader stopped ───────────────────────────────────────────────────
# the leader is the lowest node id among the nodes up (agent.md, "Leader, leases and locks"): node 0
stop 0
sleep 3
# the Lock service through node 1, by the client crate (a_lock_is_granted_with_the_leader_stopped)
if ETCDS_E2E_LEADER_STOPPED="http://${EP[1]},http://${EP[2]}" cargo test --manifest-path "$ROOT/Cargo.toml" \
	${E2E_CARGO_FEATURES:-} --test e2e_cluster a_lock_is_granted_with_the_leader_stopped >"$WORK/f2.log" 2>&1; then
	ok "F2 node 0, the leader, stopped: a lock is granted through node 1"
else
	bad "F2 node 0, the leader, stopped: no lock through node 1: $(grep -E 'panicked|Error' "$WORK/f2.log" | head -3 | tr '\n' ' ')"
fi
summary

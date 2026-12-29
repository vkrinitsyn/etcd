```
╔════════════════════════════╗
║   ███████╗  ███████╗   2 2 ║
║   ██╔═══██╗ ██╔═══██╗  0 0 ║
║   ██║   ██║ ███████╔╝  1 2 ║
║   ██║   ██║ ██╔═══██╗  9 6 ║
║ _ ███████╔╝ ███████╔╝  _(c)║
║(_)╚══════╝  ╚══════╝  | |  ║
║___  ____   _____ _ __ | |_ ║
║| | '_ \ \ / / _ \ '_ \| __|║
║| | | | \ V /  __/ | | | |_ ║
║|_|_| |_|\_/ \___|_| |_|\__|║
╚════════════════════════════╝
```

# etcd

[![ci](https://github.com/vkrinitsyn/etcd/actions/workflows/ci.yml/badge.svg)](https://github.com/vkrinitsyn/etcd/actions/workflows/ci.yml)
[![coverage](https://raw.githubusercontent.com/vkrinitsyn/etcd/badges/coverage.svg?sanitize=true)](https://github.com/vkrinitsyn/etcd/actions/workflows/ci.yml)
[![audit](https://github.com/vkrinitsyn/etcd/actions/workflows/audit.yml/badge.svg)](https://github.com/vkrinitsyn/etcd/actions/workflows/audit.yml)
[![crates.io](https://img.shields.io/crates/v/etcds.svg)](https://crates.io/crates/etcds)
[![docs.rs](https://docs.rs/etcds/badge.svg)](https://docs.rs/etcds)

[![License: Apache](https://img.shields.io/badge/License-Apache%202.0-red.svg)](LICENSE-APACHE)
OR
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE-MIT)
 
Server implementation of a [etcd](https://github.com/etcd-io/etcd) v3 API client on Rust.
It provides asynchronous client backed by [tokio](https://github.com/tokio-rs/tokio)
and [tonic](https://github.com/hyperium/tonic).

Main idea is to get a memory only distributed KeyValue storage with queue capability
by utilizing a steaming API of notification of KV changes.


> [!NOTE]
> Provided by [DBinvent](https://www.dbinvent.com), and an essential part of
> [YT Cluster](https://www.dbinvent.com/cluster/)

## Features
- etcd API v3 compatible client using protobuf to leverage existing ecosystem
- priority is a [queue](https://github.com/vkrinitsyn/etcd/blob/main/queue.md#etcd-based-queue) implementation with order and delivery guarantee
- point-to-point [routing](https://github.com/vkrinitsyn/etcd/blob/main/queue-p2p-route.md#point-to-point-routing-for-linked-queues)
  for a linked request/reply queue pair, and using that route as transport for a
  requested process
- a queue named `ch:<table>` writes its messages straight into a ClickHouse table
  ([clickhouse.md](clickhouse.md), feature `clickhouse`)
- approvals: a message put to a gated queue waits until enough different accounts
  approved it, each by its level - approve, veto, override
  ([approval.md](approval.md), feature `approvals`)
- a bridge from a queue or key prefix to a JMS queue (AMQP 1.0), an MQTT 5 topic,
  a Kafka topic or an HTTP(S) endpoint, or JMS clients served as an AMQP peer
  ([bridge.md](bridge.md), feature `bridge`)
- no message storage, cluster election, as use another cluster implementation
- messages, errors and `--help` in English, Russian, French, German, Chinese and
  Japanese: `LANG`, `etcds::set_lang`, or the embedder's logger `o!("lang" => ..)`;
  every error starts with its `ETCD-Ennn` code
- ability to build into another rust application as a component, see [rppd](https://github.com/vkrinitsyn/rppd?tab=readme-ov-file#rppd---rust-python-postgres-discovery)

## Documentation

- [queue.md](queue.md) - using a queue: produce, consume, acknowledge, and what delivery guarantees
- [clickhouse.md](clickhouse.md) - queues that insert into ClickHouse
- [approval.md](approval.md) - approvals of a queue's messages: who may approve, veto and override
- [queue-p2p-route.md](queue-p2p-route.md) - how a message is routed between nodes
- [agent.md](agent.md) - for coding agents and embedders: the API, the configuration, YT Cluster's use of it, and the known gaps

## Supported APIs

- [x] KV (wo: filter, range, version, pagination, linearizable read)
- [x] Watch (wo: filter, fragment, ranges, revision)
 
- [x] Lease - granted, kept alive and expired on the leader, replicated to every peer; a key put with one goes with it
- [x] Lock - queued on the leader, first come first served, freed by `Unlock` or its lease ending
- [x] Namespace - the client's (`KvClientPrefix`, `LeaseClientPrefix`): ranges, deletes and txns hold under a prefix
- [x] Maintenance - status (with the leader), alarms, hash, snapshot; defragment and downgrade have nothing to do
- [x] Sequences (a queue pair, etcd's own API) - cluster sequences, a block per node or every number from the leader; never a number twice, a leader switch included
- [x] Embedding (in process): leases and locks as the node's own calls, a lock's try, the leader the embedder names, and a per-node keep of the system records that brings them back after the whole cluster stopped
- [x] TLS - feature `tls`, on by default: an `https://` port for clients and peers, certificates of both checked ([agent.md](agent.md#tls))
- [x] Auth - feature `auth`: signon's accounts, roles and key-range permissions (an optional dependency on [signon](https://crates.io/crates/signon), its PostgreSQL database in `auth_db_url`)
- [x] A caller the embedder names, with its key-range grants, beside signon's accounts; limits per key prefix (keys, bytes, watchers)

The leader decides leases and locks for the cluster: an embedder names it (`leader`, YT
Cluster its Raft leader), or it is the lowest node id among a node and its peers. See
[agent.md](agent.md), "Leader, leases and locks" and "Auth".

### Won't do:
*this cluster relay on YT Cluster RAFT and storage (Postrges) implementation*
- [ ] Cluster
- [ ] Election
- [ ] Storage


## Usage

Add this to your `Cargo.toml`:

```toml
[dependencies]
etcd-client = "0.21"
tokio = { version = "1.0", features = ["full"] }
```

To get started using `etcd`:

```rust
use etcd_client::{Client, Error};

#[tokio::main]
async fn main() -> Result<(), Error> {
    let mut client = Client::connect(["localhost:2379"], None).await?;
    // put kv
    client.put("foo", "bar", None).await?;
    // get kv
    let resp = client.get("foo", None).await?;
    if let Some(kv) = resp.kvs().first() {
        println!("Get kv: {{{}: {}}}", kv.key_str()?, kv.value_str()?);
    }

    Ok(())
}
```

## Examples

Examples can be found in [`examples`](./examples).


## Checks

```shell
cargo audit      # known vulnerabilities (RustSec) in the dependencies Cargo.lock pins
cargo geiger     # unsafe code in etcds and in each dependency it uses
```

`cargo install cargo-audit cargo-geiger` installs them; with cargo-make,
`cargo make audit` and `cargo make geiger` run the same. A library keeps no `Cargo.lock` in git, so the audit reads the one the
last build resolved; `cargo generate-lockfile` makes one. geiger reads
every dependency file in the target directory, so give it one of its own
(`CARGO_TARGET_DIR=target/geiger`), or an old build's can name a source file
that is gone.

## License

Dual-licensed to be compatible with the Rust project.

Licensed under the Apache License, Version 2.0 http://www.apache.org/licenses/LICENSE-2.0 or the MIT
license http://opensource.org/licenses/MIT, at your option. This file may not be copied, modified, or distributed except
according to those terms.

## Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in `etcd` by you, shall be licensed as Apache-2.0 and MIT, without any additional
terms or conditions.

## End-to-end tests

The etcd API v3 surface a YT Cluster node exposes, built on this crate, is tested
from the yt-cluster-lite/tests repository (DBinvent/yt-cluster-lite) next to this one:
`yt-cluster-lite/tests/topology/93_etcd.sh` drives a seven-node docker cluster with the
`yxetcd` example of this repository (`cargo build --release --example yxetcd`).
`yt-cluster-lite/tests/nightly/nightly.sh` builds that example and runs the suite every
night this repository (or another watched one) changed.

// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
//! [e2e] The etcd client crate against a running cluster of `etcds` nodes, each a process of its
//! own: `ETCDS_E2E_ENDPOINTS` names their client URLs, comma separated, the lowest node id first
//! (e2e/run.sh starts three and runs this). Without it every test here is skipped. Each test
//! works under a prefix of its own, so they run side by side.
use std::time::Duration;

use etcd_client::{Client, Compare, CompareOp, EventType, LockOptions, PutOptions, Txn, TxnOp, WatchOptions};
use uuid::Uuid;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// The cluster's client URLs; None - the test skipped - without ETCDS_E2E_ENDPOINTS.
fn endpoints() -> Option<Vec<String>> {
    let e = std::env::var("ETCDS_E2E_ENDPOINTS").ok().filter(|v| !v.is_empty());
    if e.is_none() {
        eprintln!("skipped: ETCDS_E2E_ENDPOINTS names no cluster (e2e/run.sh)");
    }
    e.map(|v| v.split(',').map(|s| s.trim().to_string()).collect())
}

/// A client of one node: that node alone, so a call is answered there.
async fn node(endpoints: &[String], i: usize) -> Client {
    Client::connect([endpoints[i].as_str()], None).await.unwrap_or_else(|e| panic!("{}: {}", endpoints[i], e))
}

/// The key's value on a node, polled until it is `want` (None: gone) or 10 s pass.
async fn until_value(c: &mut Client, key: &str, want: Option<&str>) -> Option<String> {
    let mut got = None;
    for _ in 0..100 {
        got = c.get(key, None).await.ok().and_then(|r| r.kvs().first().map(|kv| kv.value_str().unwrap_or("").to_string()));
        if got.as_deref() == want {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    got
}

async fn next_event(stream: &mut etcd_client::WatchStream, wait: Duration) -> Option<(EventType, String, String)> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let resp = tokio::time::timeout_at(deadline, stream.message()).await.ok()?.ok()??;
        if let Some(ev) = resp.events().first() {
            let kv = ev.kv()?;
            return Some((ev.event_type(), kv.key_str().unwrap_or("").to_string(), kv.value_str().unwrap_or("").to_string()));
        }
    }
}

/// A put on one node is on every node; a delete on another is gone from every node.
#[tokio::test]
async fn a_put_and_a_delete_reach_every_node() -> Result<()> {
    let Some(e) = endpoints() else { return Ok(()) };
    let mut a = node(&e, 0).await;
    a.put("/e2e/kv/a", "one", None).await?;
    for i in 1..e.len() {
        assert_eq!(until_value(&mut node(&e, i).await, "/e2e/kv/a", Some("one")).await.as_deref(), Some("one"), "on node {}", i);
    }
    let last = e.len() - 1;
    node(&e, last).await.delete("/e2e/kv/a", None).await?;
    for i in 0..last {
        assert_eq!(until_value(&mut node(&e, i).await, "/e2e/kv/a", None).await, None, "deleted, on node {}", i);
    }
    Ok(())
}

/// A transaction's compare and swap on one node, its put seen on the others; a compare that
/// no longer holds changes nothing.
#[tokio::test]
async fn a_compare_and_swap_holds_across_nodes() -> Result<()> {
    let Some(e) = endpoints() else { return Ok(()) };
    let mut b = node(&e, 1).await;
    b.put("/e2e/txn/k", "1", None).await?;
    let swap = || Txn::new().when([Compare::value("/e2e/txn/k", CompareOp::Equal, "1")])
        .and_then([TxnOp::put("/e2e/txn/k", "2", None)]).or_else([TxnOp::get("/e2e/txn/k", None)]);
    assert!(b.txn(swap()).await?.succeeded(), "the value was 1: swapped");
    let mut c = node(&e, 2 % e.len()).await;
    assert_eq!(until_value(&mut c, "/e2e/txn/k", Some("2")).await.as_deref(), Some("2"));
    assert!(!c.txn(swap()).await?.succeeded(), "the value is 2: no swap");
    assert_eq!(until_value(&mut b, "/e2e/txn/k", Some("2")).await.as_deref(), Some("2"));
    Ok(())
}

/// A watch on one node sees the puts and deletes made on another.
#[tokio::test]
async fn a_watch_sees_another_nodes_writes() -> Result<()> {
    let Some(e) = endpoints() else { return Ok(()) };
    let last = e.len() - 1;
    let mut w = node(&e, last).await;
    let mut stream = w.watch("/e2e/w/", Some(WatchOptions::new().with_prefix())).await?;
    let mut a = node(&e, 0).await;
    a.put("/e2e/w/x", "v1", None).await?;
    assert_eq!(next_event(&mut stream, Duration::from_secs(10)).await, Some((EventType::Put, "/e2e/w/x".into(), "v1".into())));
    a.delete("/e2e/w/x", None).await?;
    let ev = next_event(&mut stream, Duration::from_secs(10)).await;
    assert_eq!(ev.map(|(t, k, _)| (t, k)), Some((EventType::Delete, "/e2e/w/x".into())));
    Ok(())
}

/// A key put with a lease is on every node, and goes from every node when the lease ends.
#[tokio::test]
async fn a_leased_key_ends_with_its_lease_on_every_node() -> Result<()> {
    let Some(e) = endpoints() else { return Ok(()) };
    let mut b = node(&e, 1).await;
    let lease = b.lease_grant(3, None).await?.id();
    b.put("/e2e/lease/k", "v", Some(PutOptions::new().with_lease(lease))).await?;
    for i in 0..e.len() {
        assert_eq!(until_value(&mut node(&e, i).await, "/e2e/lease/k", Some("v")).await.as_deref(), Some("v"), "on node {}", i);
    }
    tokio::time::sleep(Duration::from_secs(4)).await;
    for i in 0..e.len() {
        assert_eq!(until_value(&mut node(&e, i).await, "/e2e/lease/k", None).await, None, "expired, on node {}", i);
    }
    Ok(())
}

/// A lock held through one node keeps a lock asked through another waiting until it is freed.
#[tokio::test]
async fn a_lock_is_held_once_across_nodes() -> Result<()> {
    let Some(e) = endpoints() else { return Ok(()) };
    let mut a = node(&e, 0).await;
    let l1 = a.lease_grant(30, None).await?.id();
    let held = a.lock("/e2e/lock", Some(LockOptions::new().with_lease(l1))).await?;
    let mut b = node(&e, 1).await;
    let l2 = b.lease_grant(30, None).await?.id();
    let waiting = tokio::spawn(async move { b.lock("/e2e/lock", Some(LockOptions::new().with_lease(l2))).await });
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!waiting.is_finished(), "the second lock waits while the first is held");
    a.unlock(held.key()).await?;
    let second = tokio::time::timeout(Duration::from_secs(10), waiting).await.expect("freed: the second lock is granted")??;
    assert_ne!(second.key(), held.key());
    Ok(())
}

/// [K4] Two holders through two nodes run one after the other, never together: each notes
/// when it starts and when it ends under the lock. (etcdctl's `lock` is etcd's client-side mutex
/// over key revisions, which etcds has none of - agent.md; the Lock service is what etcds serves.)
#[tokio::test]
async fn two_holders_through_two_nodes_run_one_after_the_other() -> Result<()> {
    let Some(e) = endpoints() else { return Ok(()) };
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let hold = |i: usize, name: &'static str, after_ms: u64| {
        let (e, log) = (e.clone(), log.clone());
        async move {
            tokio::time::sleep(Duration::from_millis(after_ms)).await;
            let mut c = node(&e, i).await;
            let l = c.lease_grant(30, None).await?.id();
            let k = c.lock("/e2e/k4", Some(LockOptions::new().with_lease(l))).await?;
            log.lock().unwrap().push(format!("start {}", name));
            tokio::time::sleep(Duration::from_secs(2)).await;
            log.lock().unwrap().push(format!("end {}", name));
            c.unlock(k.key()).await?;
            Result::Ok(())
        }
    };
    let (a, b) = tokio::join!(hold(0, "a", 0), hold(1, "b", 300));
    a?;
    b?;
    assert_eq!(log.lock().unwrap().join(" "), "start a end a start b end b");
    Ok(())
}

/// [F2] Run by e2e/run.sh with the leader (node 0) stopped, `ETCDS_E2E_LEADER_STOPPED` naming the
/// nodes left (skipped without it): a lock asked through one of them is granted once another
/// node took over - asked again while none has yet, for 30 s.
#[tokio::test]
async fn a_lock_is_granted_with_the_leader_stopped() -> Result<()> {
    let Some(e) = std::env::var("ETCDS_E2E_LEADER_STOPPED").ok().filter(|v| !v.is_empty())
        .map(|v| v.split(',').map(|s| s.trim().to_string()).collect::<Vec<_>>()) else { return Ok(()) };
    let mut c = node(&e, 0).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let tried = async {
            let l = c.lease_grant(30, None).await?.id();
            let k = c.lock("/e2e/f2", Some(LockOptions::new().with_lease(l))).await?;
            c.unlock(k.key()).await?;
            Result::Ok(())
        };
        match tokio::time::timeout(Duration::from_secs(10), tried).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(err)) if tokio::time::Instant::now() >= deadline => return Err(err),
            Err(_) if tokio::time::Instant::now() >= deadline => panic!("no lock within 30 s of the leader's stop"),
            _ => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    }
}

/// A message put on one node reaches a consumer watching on another, once; its delete
/// acknowledges it.
#[tokio::test]
async fn a_queue_message_reaches_a_consumer_on_another_node() -> Result<()> {
    let Some(e) = endpoints() else { return Ok(()) };
    let last = e.len() - 1;
    let mut c = node(&e, last).await;
    let me = Uuid::new_v4();
    let mut stream = c.watch(format!("/q/e2e/c/{}", me), None).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    node(&e, 0).await.put("/q/e2e/p/m1", "payload", None).await?;
    let (t, key, value) = next_event(&mut stream, Duration::from_secs(15)).await.expect("the message is delivered");
    assert_eq!((t, value.as_str()), (EventType::Put, "payload"), "{}", key);
    c.delete(key.as_str(), None).await?;
    assert_eq!(next_event(&mut stream, Duration::from_secs(2)).await.map(|x| x.2), None, "acknowledged: not delivered again");
    Ok(())
}

/// Every node names the same leader in its status.
#[tokio::test]
async fn every_node_names_one_leader() -> Result<()> {
    let Some(e) = endpoints() else { return Ok(()) };
    let mut leaders = Vec::new();
    for i in 0..e.len() {
        let s = node(&e, i).await.status().await?;
        leaders.push(s.leader());
    }
    assert!(leaders.iter().all(|l| *l == leaders[0] && *l != 0), "{:?}", leaders);
    Ok(())
}

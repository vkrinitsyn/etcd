// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
//! [embed] the embedder's leases and locks, in process
use super::*;
use crate::queue::node_tests::node;

const A: &str = "44444444-4444-5444-8444-444444444441";

/// [embed] A lease granted, kept and revoked in process; a lock taken on it, refused to a
/// try while held, taken again by the same lease at once, freed by its key
#[tokio::test]
async fn an_embedder_takes_leases_and_locks_in_process() {
    let n = node(A).await;
    let l1 = n.embed_lease_grant(30).await.unwrap();
    let l2 = n.embed_lease_grant(30).await.unwrap();
    assert_eq!(n.embed_lease_keep(l1).await.unwrap(), 30);
    let key = n.embed_lock(b"/.yt/advisory/db/1", l1, false).await.unwrap().unwrap();
    assert_eq!(key, lock_holder_key(b"/.yt/advisory/db/1", l1));
    assert_eq!(n.embed_lock(b"/.yt/advisory/db/1", l2, true).await.unwrap(), None, "held: a try is refused");
    assert_eq!(n.embed_lock(b"/.yt/advisory/db/1", l1, true).await.unwrap(), Some(key.clone()), "the same lease: the one acquisition");
    n.embed_unlock(&key).await.unwrap();
    let k2 = n.embed_lock(b"/.yt/advisory/db/1", l2, true).await.unwrap();
    assert_eq!(k2, Some(lock_holder_key(b"/.yt/advisory/db/1", l2)), "free: a try takes it");
    // the lease's end frees its lock
    n.embed_lease_revoke(l2).await.unwrap();
    n.embed_lease_revoke(l2).await.unwrap();
    assert_eq!(n.embed_lease_keep(l2).await.unwrap(), 0, "gone");
    assert!(n.embed_lock(b"/.yt/advisory/db/1", l1, true).await.unwrap().is_some());
    assert_eq!(n.lock_ttl().await, 60);
}

/// [embed] A try waits behind no one: a lock someone waits for is refused to it too
#[tokio::test]
async fn a_try_does_not_jump_the_queue() {
    let n = node(A).await;
    let (l1, l2, l3) = (n.embed_lease_grant(30).await.unwrap(), n.embed_lease_grant(30).await.unwrap(), n.embed_lease_grant(30).await.unwrap());
    let key = n.embed_lock(b"q", l1, false).await.unwrap().unwrap();
    let waiter = { let n = n.clone(); tokio::spawn(async move { n.embed_lock(b"q", l2, false).await }) };
    tokio::time::sleep(Duration::from_millis(200)).await;
    n.embed_unlock(&key).await.unwrap();
    assert_eq!(n.embed_lock(b"q", l3, true).await.unwrap(), None, "the waiter's, not the try's");
    assert!(waiter.await.unwrap().unwrap().is_some());
}

/// [embed] A block forgotten: the next number comes from the leader, past an `at_least`
#[tokio::test]
async fn a_forgotten_block_gives_way_to_the_leaders_next() {
    let n = node(A).await;
    n.seq_define(crate::sys::SeqDefine { name: "db.public.s".into(), cache: 10, create: true, ..Default::default() }).await.unwrap();
    assert_eq!(n.seq_next("db.public.s").await.unwrap(), 1);
    n.seq_define(crate::sys::SeqDefine { name: "db.public.s".into(), at_least: 500, ..Default::default() }).await.unwrap();
    assert_eq!(n.seq_next("db.public.s").await.unwrap(), 2, "the block held yet");
    n.seq_forget_block("db.public.s").await;
    assert_eq!(n.seq_next("db.public.s").await.unwrap(), 500);
}

/// [embed] The embedder's leader over the configured one, kept across a reconfigure; a
/// uuid that does not read refused
#[tokio::test]
async fn the_embedders_leader_stands_over_the_configured_one() {
    const B: &str = "44444444-4444-5444-8444-444444444442";
    let n = node(A).await;
    assert!(n.is_leader().await, "alone: itself");
    assert_eq!(n.set_leader(B).await, Ok(true));
    assert_eq!(n.set_leader(B).await, Ok(false), "the same: no change");
    assert!(!n.is_leader().await, "B named");
    n.cfg.write().await.leader = A.into();
    assert!(!n.is_leader().await, "the embedder's over the configured one");
    assert!(n.set_leader("not a uuid").await.is_err());
    assert!(!n.is_leader().await, "kept");
    assert_eq!(n.set_leader("").await, Ok(true));
    assert!(n.is_leader().await, "the configured one again");
}

/// [ycoord] A drop answers the mark, and a drop of one dropped the mark again; one that never
/// was is not found
#[tokio::test]
async fn a_drop_answers_the_mark_each_time() {
    let n = node(A).await;
    n.seq_define(crate::sys::SeqDefine { name: "d".into(), create: true, start: 10, ..Default::default() }).await.unwrap();
    assert_eq!(n.seq_next("d").await.unwrap(), 10);
    let drop = || crate::sys::SeqDefine { name: "d".into(), drop: true, ..Default::default() };
    assert_eq!(n.seq_define(drop()).await.unwrap().next, 11);
    let again = n.seq_define(drop()).await.unwrap();
    assert_eq!((again.next, again.exists), (11, false));
    let none = crate::sys::SeqDefine { name: "never".into(), drop: true, ..Default::default() };
    assert_eq!(n.seq_define(none).await.unwrap_err().code(), tonic::Code::NotFound);
}

fn put_req(key: &[u8], value: &[u8]) -> tonic::Request<crate::etcdpb::etcdserverpb::PutRequest> {
    tonic::Request::new(crate::etcdpb::etcdserverpb::PutRequest { key: key.to_vec(), value: value.to_vec(), ..Default::default() })
}

/// [quota] A prefix's key and byte limits refuse a client's put past them; an overwrite adds no
/// key; a delete frees one; a peer's put is taken as it comes; taken away, nothing is refused
#[tokio::test]
async fn a_prefix_limit_refuses_a_client_s_put_past_it() {
    use crate::etcdpb::etcdserverpb::kv_server::Kv;
    use crate::etcdpb::etcdserverpb::DeleteRangeRequest;
    use crate::vault::{PrefixLimit, PrefixUse};
    let n = node("44444444-4444-5444-8444-444444444461").await;
    n.put(put_req(b"/a/t/1", b"v")).await.unwrap();
    n.set_prefix_limit(b"/a/t/", Some(PrefixLimit { keys: 2, bytes: 40, watchers: 0 })).await;
    assert_eq!(n.prefix_limit(b"/a/t/").await.unwrap().1, PrefixUse { keys: 1, bytes: 7 });
    n.put(put_req(b"/a/t/2", b"v")).await.unwrap();
    let e = n.put(put_req(b"/a/t/3", b"v")).await.unwrap_err();
    assert_eq!(e.code(), tonic::Code::ResourceExhausted);
    assert!(e.message().contains("ETCD-E233"), "{}", e.message());
    n.put(put_req(b"/a/t/2", b"vvvv")).await.unwrap();
    let e = n.put(put_req(b"/a/t/2", &[b'x'; 40])).await.unwrap_err();
    assert!(e.message().contains("ETCD-E234"), "{}", e.message());
    n.put(put_req(b"/a/u/9", &[b'x'; 400])).await.unwrap();
    n.delete_range(tonic::Request::new(DeleteRangeRequest { key: b"/a/t/1".to_vec(), ..Default::default() })).await.unwrap();
    n.put(put_req(b"/a/t/3", b"v")).await.unwrap();
    let mut peer = put_req(b"/a/t/4", b"v");
    peer.metadata_mut().insert(crate::etcdpb::XPEER, tonic::metadata::MetadataValue::from_static("1"));
    n.put(peer).await.unwrap();
    assert_eq!(n.prefix_limit(b"/a/t/").await.unwrap().1.keys, 3, "a peer's put taken and counted");
    n.kv_put(b"/a/t/6".to_vec(), b"v".to_vec()).await.unwrap();
    assert_eq!(n.prefix_limit(b"/a/t/").await.unwrap().1.keys, 4, "the embedder's own put: counted, not refused");
    n.set_prefix_limit(b"/a/t/", None).await;
    n.put(put_req(b"/a/t/5", b"v")).await.unwrap();
}

/// [quota] A client's txn is admitted with its chosen branch's puts together
#[tokio::test]
async fn a_txn_s_puts_count_together() {
    use crate::etcdpb::etcdserverpb::kv_server::Kv;
    use crate::etcdpb::etcdserverpb::{request_op, PutRequest, RequestOp, TxnRequest};
    use crate::vault::PrefixLimit;
    let n = node("44444444-4444-5444-8444-444444444462").await;
    n.set_prefix_limit(b"/p/", Some(PrefixLimit { keys: 2, bytes: 0, watchers: 0 })).await;
    let p = |k: &[u8]| RequestOp { request: Some(request_op::Request::RequestPut(PutRequest { key: k.to_vec(), value: b"v".to_vec(), ..Default::default() })) };
    let three = TxnRequest { success: vec![p(b"/p/1"), p(b"/p/2"), p(b"/p/3")], ..Default::default() };
    let e = n.txn(tonic::Request::new(three)).await.unwrap_err();
    assert!(e.message().contains("ETCD-E233"), "{}", e.message());
    assert!(n.vault.read().await.get(&b"/p/1"[..]).is_none(), "nothing of a refused txn is written");
    let two = TxnRequest { success: vec![p(b"/p/1"), p(b"/p/2"), p(b"/p/1")], ..Default::default() };
    n.txn(tonic::Request::new(two)).await.unwrap();
    assert_eq!(n.prefix_limit(b"/p/").await.unwrap().1.keys, 2);
    let nested = TxnRequest { success: vec![RequestOp { request: Some(request_op::Request::RequestTxn(TxnRequest { failure: vec![p(b"/p/9")], ..Default::default() })) }], ..Default::default() };
    assert!(n.txn(tonic::Request::new(nested)).await.is_err(), "a nested branch's put counts");
}

/// [quota] A watch past its prefix's watcher limit is refused; other prefixes are not
#[tokio::test]
async fn a_watch_past_the_watcher_limit_is_refused() {
    use crate::vault::PrefixLimit;
    let n = node("44444444-4444-5444-8444-444444444463").await;
    assert!(n.admit_watch(b"/a/t/g/").await.is_ok(), "no limit");
    n.set_prefix_limit(b"/a/t/", Some(PrefixLimit { keys: 0, bytes: 0, watchers: 2 })).await;
    n.observers.write().await.insert(b"/a/t/g/".to_vec(), vec![(uuid::Uuid::new_v4(), 1)]);
    assert!(n.admit_watch(b"/a/t/d/s/").await.is_ok());
    n.observers.write().await.insert(b"/a/t/d/s/".to_vec(), vec![(uuid::Uuid::new_v4(), 2)]);
    n.observers.write().await.insert(b"/a/u/g/".to_vec(), vec![(uuid::Uuid::new_v4(), 3)]);
    let e = n.admit_watch(b"/a/t/x").await.unwrap_err();
    assert!(e.code() == tonic::Code::ResourceExhausted && e.message().contains("ETCD-E235"), "{}", e.message());
    assert!(n.admit_watch(b"/a/u/g/").await.is_ok(), "another prefix");
}

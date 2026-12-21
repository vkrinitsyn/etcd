// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
//! [auth] the peer proof and a txn's ranges, without a server
use super::*;
use crate::etcdpb::etcdserverpb::{request_op, Compare, DeleteRangeRequest, PutRequest, RangeRequest, RequestOp, TxnRequest};
use tonic::metadata::MetadataValue;

fn meta(pairs: &[(&'static str, &str)]) -> MetadataMap {
    let mut m = MetadataMap::new();
    for (k, v) in pairs {
        m.insert(*k, MetadataValue::try_from(*v).unwrap());
    }
    m
}

#[test]
fn a_secret_compares_whole() {
    assert!(same_secret(b"abc", b"abc"));
    assert!(!same_secret(b"abc", b"abd"));
    assert!(!same_secret(b"abc", b"ab"), "a prefix is not the secret");
    assert!(same_secret(b"", b""));
}

#[test]
fn a_call_is_a_peer_s_only_with_x_peer_and_the_cluster_s_token() {
    assert!(peer_proof(&meta(&[]), "t").is_none(), "a client's call");
    assert!(peer_proof(&meta(&[(crate::etcdpb::XPEER, "1")]), "").unwrap().is_ok(), "no token set: as before");
    assert!(peer_proof(&meta(&[(crate::etcdpb::XPEER, "1")]), "t").unwrap().is_err(), "x-peer alone, a token set");
    assert!(peer_proof(&meta(&[(crate::etcdpb::XPEER, "1"), (crate::coord::XPEER_TOKEN, "u")]), "t").unwrap().is_err());
    assert!(peer_proof(&meta(&[(crate::etcdpb::XPEER, "1"), (crate::coord::XPEER_TOKEN, "t")]), "t").unwrap().is_ok());
    assert!(peer_proof(&meta(&[(crate::coord::XPEER_TOKEN, "t")]), "t").is_none(), "the token without x-peer is a client's call");
}

#[test]
fn a_txn_reads_its_compares_and_ranges_and_writes_its_puts_and_deletes() {
    let op = |r| RequestOp { request: Some(r) };
    let inner = TxnRequest { success: vec![op(request_op::Request::RequestPut(PutRequest { key: b"/n".to_vec(), ..Default::default() }))], ..Default::default() };
    let t = TxnRequest {
        compare: vec![Compare { key: b"/c".to_vec(), range_end: b"/d".to_vec(), ..Default::default() }],
        success: vec![
            op(request_op::Request::RequestRange(RangeRequest { key: b"/r".to_vec(), ..Default::default() })),
            op(request_op::Request::RequestTxn(inner)),
        ],
        failure: vec![
            op(request_op::Request::RequestDeleteRange(DeleteRangeRequest { key: b"/x".to_vec(), range_end: b"/y".to_vec(), ..Default::default() })),
            op(request_op::Request::RequestPut(PutRequest { key: b"/p".to_vec(), prev_kv: true, ..Default::default() })),
        ],
    };
    let got = EtcdNode::txn_access(&t);
    assert_eq!(got, vec![
        (b"/c".to_vec(), b"/d".to_vec(), crate::coord::READ),
        (b"/r".to_vec(), vec![], crate::coord::READ),
        (b"/n".to_vec(), vec![], crate::coord::WRITE),
        (b"/x".to_vec(), b"/y".to_vec(), crate::coord::WRITE),
        (b"/p".to_vec(), vec![], crate::coord::WRITE),
        (b"/p".to_vec(), vec![], crate::coord::READ),
    ]);
}

/// [identity] a hook that names the caller in `x-test-cell` as tenant `t`'s user, reads `/a/t/g/`,
/// writes `/a/t/o/<user>/`; `x-test-refuse` refused; no header: not its caller
fn hook() -> crate::identity::IdentityHook {
    use crate::identity::{Grant, Identity, READ, READWRITE};
    std::sync::Arc::new(|m: &MetadataMap| {
        if m.get("x-test-refuse").is_some() {
            return Identified::Refused("refused by the host".into());
        }
        let Some(u) = m.get("x-test-cell").and_then(|v| v.to_str().ok()) else { return Identified::NotMine };
        Identified::Caller(Identity {
            name: u.to_string(),
            grants: vec![Grant::prefix(b"/a/t/g/", READ), Grant::prefix(format!("/a/t/o/{u}/").as_bytes(), READWRITE)],
        })
    })
}

/// [identity] The embedder's caller: its grants decide each range, a refused call is refused, a
/// call the hook does not know falls through to the checks before - none in this build
#[tokio::test]
async fn the_embedder_s_caller_is_checked_by_its_grants() {
    let n = crate::queue::node_tests::node("44444444-4444-5444-8444-444444444451").await;
    let cell = meta(&[("x-test-cell", "s")]);
    assert!(n.check_call(&cell, Some((b"/a/t/x", b"", crate::coord::READ))).await.is_ok(), "no hook: as before");
    n.set_identity(Some(hook())).await;
    assert!(n.check_call(&cell, Some((b"/a/t/g/k", b"", crate::coord::READ))).await.is_ok());
    let e = n.check_call(&cell, Some((b"/a/t/g/k", b"", crate::coord::WRITE))).await.unwrap_err();
    assert_eq!(e.code(), tonic::Code::PermissionDenied);
    assert!(e.message().contains("ETCD-E231") && e.message().contains('s'), "{}", e.message());
    assert!(n.check_call(&cell, Some((b"/a/t/o/s/k", b"", crate::coord::WRITE))).await.is_ok(), "its own outbox");
    assert!(n.check_call(&cell, Some((b"/a/t/o/u/k", b"", crate::coord::WRITE))).await.is_err(), "another user's outbox");
    assert!(n.check_call(&cell, Some((b"/a/u/g/k", b"", crate::coord::READ))).await.is_err(), "another tenant");
    assert!(n.check_call(&cell, None).await.is_ok(), "a call on no keys: any caller");
    let r = n.check_call(&meta(&[("x-test-refuse", "1")]), None).await.unwrap_err();
    assert_eq!((r.code(), r.message()), (tonic::Code::Unauthenticated, "refused by the host"));
    assert!(n.check_call(&meta(&[]), Some((b"/x", b"", crate::coord::WRITE))).await.is_ok(), "not the host's: the checks before");
    n.set_identity(None).await;
    assert!(n.check_call(&cell, Some((b"/a/u/g/k", b"", crate::coord::WRITE))).await.is_ok(), "the hook taken away");
}

/// [identity] A caller the host named is never root, and never passes for a peer
#[tokio::test]
async fn the_embedder_s_caller_is_never_root_and_a_peer_passes_first() {
    let n = crate::queue::node_tests::node("44444444-4444-5444-8444-444444444452").await;
    n.set_identity(Some(hook())).await;
    let e = n.check_root(&meta(&[("x-test-cell", "s")])).await.unwrap_err();
    assert_eq!(e.code(), tonic::Code::PermissionDenied);
    assert!(e.message().contains("ETCD-E232"), "{}", e.message());
    assert_eq!(n.check_root(&meta(&[("x-test-refuse", "1")])).await.unwrap_err().code(), tonic::Code::Unauthenticated);
    assert!(n.check_root(&meta(&[])).await.is_ok(), "not the host's: the checks before");
    let peer = meta(&[(crate::etcdpb::XPEER, "1")]);
    assert!(n.check_root(&peer).await.is_ok(), "a peer's call, no token set");
    assert!(n.check_call(&peer, Some((b"/a/u/g/k", b"", crate::coord::WRITE))).await.is_ok());
    let posing = meta(&[(crate::etcdpb::XPEER, "1"), ("x-test-cell", "s")]);
    let e = n.check_call(&posing, Some((b"/a/u/g/k", b"", crate::coord::WRITE))).await.unwrap_err();
    assert!(e.code() == tonic::Code::Unauthenticated && e.message().contains("ETCD-E236"), "{}", e.message());
    assert!(n.check_root(&posing).await.unwrap_err().message().contains("ETCD-E236"));
}

/// [identity] Through the KV service: a put outside the grants is refused, inside it is stored;
/// a range over the whole read prefix is let, one wider is not
#[tokio::test]
async fn the_kv_service_takes_the_embedder_s_caller() {
    use crate::etcdpb::etcdserverpb::kv_server::Kv;
    let n = crate::queue::node_tests::node("44444444-4444-5444-8444-444444444453").await;
    n.set_identity(Some(hook())).await;
    let req = |key: &[u8], end: &[u8]| {
        let mut r = tonic::Request::new(RangeRequest { key: key.to_vec(), range_end: end.to_vec(), ..Default::default() });
        r.metadata_mut().insert("x-test-cell", MetadataValue::from_static("s"));
        r
    };
    let put = |key: &[u8]| {
        let mut r = tonic::Request::new(PutRequest { key: key.to_vec(), value: b"v".to_vec(), ..Default::default() });
        r.metadata_mut().insert("x-test-cell", MetadataValue::from_static("s"));
        r
    };
    assert_eq!(n.put(put(b"/a/t/g/k")).await.unwrap_err().code(), tonic::Code::PermissionDenied, "read only");
    n.put(put(b"/a/t/o/s/k")).await.unwrap();
    let all = crate::identity::prefix_end(b"/a/t/g/");
    assert!(n.range(req(b"/a/t/g/", &all)).await.is_ok());
    assert_eq!(n.range(req(b"/a/t/", &crate::identity::prefix_end(b"/a/t/"))).await.unwrap_err().code(), tonic::Code::PermissionDenied);
}

// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
use super::*;
use crate::etcdpb::etcdserverpb::PutRequest;

fn kv(key: &str, value: &str) -> Kv {
    PutRequest { key: key.as_bytes().to_vec(), value: value.as_bytes().to_vec(), ..Default::default() }.into()
}

fn put(v: &mut Vault, key: &str, value: &str) -> Option<Kv> {
    v.insert(key.as_bytes().to_vec(), kv(key, value))
}

fn lim(keys: u64, bytes: u64) -> Option<PrefixLimit> {
    Some(PrefixLimit { keys, bytes, watchers: 0 })
}

#[test]
fn a_limit_counts_what_is_there_and_every_change_after() {
    let mut v = Vault::default();
    put(&mut v, "/a/t/1", "vv");
    put(&mut v, "/a/u/1", "vvvv");
    v.set_limit(b"/a/t/", lim(10, 100));
    assert_eq!(v.limit_of(b"/a/t/").unwrap().1, PrefixUse { keys: 1, bytes: 8 }, "the key there when set");
    put(&mut v, "/a/t/2", "x");
    assert_eq!(v.limit_of(b"/a/t/").unwrap().1, PrefixUse { keys: 2, bytes: 15 });
    put(&mut v, "/a/t/2", "xyz");
    assert_eq!(v.limit_of(b"/a/t/").unwrap().1, PrefixUse { keys: 2, bytes: 17 }, "overwritten: its new size, one key");
    v.remove(b"/a/t/1");
    assert_eq!(v.limit_of(b"/a/t/").unwrap().1, PrefixUse { keys: 1, bytes: 9 });
    v.remove(b"/a/t/none");
    v.remove(b"/a/t/2");
    assert_eq!(v.limit_of(b"/a/t/").unwrap().1, PrefixUse::default());
    assert_eq!(v.len(), 1, "/a/u/1 untouched");
    v.set_limit(b"/a/t/", Some(PrefixLimit { keys: 5, bytes: 0, watchers: 1 }));
    assert_eq!(v.limit_of(b"/a/t/").unwrap(), (PrefixLimit { keys: 5, bytes: 0, watchers: 1 }, PrefixUse::default()), "set again: the new limit");
    v.set_limit(b"/a/t/", None);
    assert!(v.limit_of(b"/a/t/").is_none());
}

#[test]
fn a_key_counts_for_its_longest_limited_prefix() {
    let mut v = Vault::default();
    put(&mut v, "/a/t/g/1", "v");
    put(&mut v, "/a/t/d/1", "v");
    v.set_limit(b"/a/t/", lim(0, 0));
    assert_eq!(v.limit_of(b"/a/t/").unwrap().1.keys, 2);
    v.set_limit(b"/a/t/g/", lim(0, 0));
    assert_eq!(v.limit_of(b"/a/t/").unwrap().1.keys, 1, "the longer prefix took its key");
    assert_eq!(v.limit_of(b"/a/t/g/").unwrap().1.keys, 1);
    put(&mut v, "/a/t/g/2", "v");
    assert_eq!((v.limit_of(b"/a/t/").unwrap().1.keys, v.limit_of(b"/a/t/g/").unwrap().1.keys), (1, 2));
    v.set_limit(b"/a/t/g/", None);
    assert_eq!(v.limit_of(b"/a/t/").unwrap().1.keys, 3, "the longer one gone: counted again");
}

#[test]
fn a_put_past_a_limit_is_not_admitted() {
    let mut v = Vault::default();
    v.set_limit(b"/a/t/", lim(2, 30));
    put(&mut v, "/a/t/1", "v");
    assert!(v.admits(&[(b"/a/t/2", 1)]).is_ok());
    put(&mut v, "/a/t/2", "v");
    assert_eq!(v.admits(&[(b"/a/t/3", 1)]), Err(Over::Keys { prefix: b"/a/t/".to_vec(), limit: 2 }));
    assert!(v.admits(&[(b"/a/t/2", 3)]).is_ok(), "an overwrite adds no key");
    assert_eq!(v.admits(&[(b"/a/t/2", 30)]), Err(Over::Bytes { prefix: b"/a/t/".to_vec(), limit: 30 }));
    assert!(v.admits(&[(b"/a/u/9", 1000)]).is_ok(), "no limit there");
    assert!(v.admits(&[(b"/a/t/2", 0)]).is_ok(), "smaller: always");
}

#[test]
fn a_batch_counts_together_and_a_key_twice_once() {
    let mut v = Vault::default();
    v.set_limit(b"/p/", lim(2, 0));
    put(&mut v, "/p/1", "v");
    assert!(v.admits(&[(b"/p/2", 1), (b"/p/2", 5)]).is_ok(), "one new key, written twice");
    assert!(v.admits(&[(b"/p/2", 1), (b"/p/3", 1)]).is_err(), "two new keys: one past");
    let empty = Vault::default();
    assert!(empty.admits(&[(b"/p/2", 1)]).is_ok(), "no limits at all");
}

#[test]
fn a_watcher_limit_is_its_prefix_s() {
    let mut v = Vault::default();
    v.set_limit(b"/a/t/", Some(PrefixLimit { keys: 0, bytes: 0, watchers: 3 }));
    v.set_limit(b"/a/u/", lim(1, 0));
    assert_eq!(v.watcher_limit(b"/a/t/g/"), Some((b"/a/t/".to_vec(), 3)));
    assert_eq!(v.watcher_limit(b"/a/u/g/"), None, "no watcher limit there");
    assert_eq!(v.watcher_limit(b"/b/"), None);
}

#[test]
fn a_refusal_names_the_prefix_and_the_limit() {
    let k = Over::Keys { prefix: b"/a/t/".to_vec(), limit: 2 }.message();
    assert!(k.contains("ETCD-E233") && k.contains("/a/t/") && k.contains('2'), "{k}");
    let b = Over::Bytes { prefix: b"/a/t/".to_vec(), limit: 30 }.message();
    assert!(b.contains("ETCD-E234") && b.contains("30"), "{b}");
}

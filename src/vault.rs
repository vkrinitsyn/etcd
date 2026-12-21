// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
//! [quota] The key store, and limits per key prefix (YT global 2.6, owner 2026-12-20).
//!
//! Every key and value lives in a `Vault`: reads see its map as it was, but every write
//! goes through its own `insert` and `remove`, so the use of each limited prefix -
//! its keys and their bytes, key and value - is counted on every path that changes a key: a
//! client's, a peer's, a lease's end, a queue's. A limit is set by the embedder
//! ([`crate::cluster::EtcdNode::set_prefix_limit`]); setting it counts the prefix's keys as
//! they are. A key counts for the longest limited prefix it starts with.
//!
//! What is refused, and only a client's call is: a put or txn over gRPC that would take a
//! prefix past its keys or its bytes (`Vault::admits`), and a watch past its watchers. A peer's
//! write is taken as it comes - the node that served the client checked it - and so is the
//! process's own (`kv_put`, a lock's key, a queue's registry, approvals).

use std::collections::{BTreeMap, HashMap};
use std::ops::Deref;

use crate::cluster::KvKey;
use crate::kv::Kv;

/// A prefix's limits; `0` for no limit on that count
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PrefixLimit {
    pub keys: u64,
    /// key and value bytes together
    pub bytes: u64,
    pub watchers: u64,
}

/// What a limited prefix holds
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PrefixUse {
    pub keys: u64,
    pub bytes: u64,
}

/// Why a write is refused: the prefix, the limit it would pass, which one
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Over {
    Keys { prefix: Vec<u8>, limit: u64 },
    Bytes { prefix: Vec<u8>, limit: u64 },
}

impl Over {
    /// the refusal's message
    pub(crate) fn message(&self) -> String {
        match self {
            Over::Keys { prefix, limit } => tr!("quota.keys", prefix = String::from_utf8_lossy(prefix), limit = limit),
            Over::Bytes { prefix, limit } => tr!("quota.bytes", prefix = String::from_utf8_lossy(prefix), limit = limit),
        }
    }
}

/// what a key counts for
fn size(kv: &Kv) -> u64 {
    (kv.key.len() + kv.value.len()) as u64
}

/// The key store: the map, and the use of each limited prefix
#[derive(Default)]
pub(crate) struct Vault {
    map: HashMap<KvKey, Kv>,
    limits: BTreeMap<Vec<u8>, (PrefixLimit, PrefixUse)>,
}

impl Deref for Vault {
    type Target = HashMap<KvKey, Kv>;
    fn deref(&self) -> &Self::Target {
        &self.map
    }
}

impl Vault {
    /// the longest limited prefix `key` starts with
    fn prefix_of(&self, key: &[u8]) -> Option<Vec<u8>> {
        if self.limits.is_empty() {
            return None;
        }
        self.limits.keys().filter(|p| key.starts_with(p)).max_by_key(|p| p.len()).cloned()
    }

    /// `kv`'s count added to (`add`) or taken from its prefix's use
    fn count(&mut self, kv: &Kv, add: bool) {
        if let Some(p) = self.prefix_of(&kv.key)
            && let Some((_, u)) = self.limits.get_mut(&p) {
                if add {
                    u.keys += 1;
                    u.bytes += size(kv);
                } else {
                    u.keys = u.keys.saturating_sub(1);
                    u.bytes = u.bytes.saturating_sub(size(kv));
                }
            }
    }

    /// as `HashMap::insert`, counted
    pub(crate) fn insert(&mut self, key: KvKey, kv: Kv) -> Option<Kv> {
        self.count(&kv, true);
        let prev = self.map.insert(key, kv);
        if let Some(p) = &prev {
            self.count(p, false);
        }
        prev
    }

    /// as `HashMap::remove`, counted
    pub(crate) fn remove(&mut self, key: &[u8]) -> Option<Kv> {
        let prev = self.map.remove(key);
        if let Some(p) = &prev {
            self.count(p, false);
        }
        prev
    }

    /// The limits of `prefix`, `None` taking them away. Setting them counts the prefix's keys
    /// as they are now - its keys, not those of a longer limited prefix inside it - and a
    /// shorter limited prefix stops counting the keys this one now holds.
    pub(crate) fn set_limit(&mut self, prefix: &[u8], limit: Option<PrefixLimit>) {
        match limit {
            None => {
                self.limits.remove(prefix);
            }
            Some(l) => {
                let keep = self.limits.get(prefix).map(|(_, u)| *u);
                self.limits.insert(prefix.to_vec(), (l, keep.unwrap_or_default()));
            }
        }
        self.recount();
    }

    /// every limited prefix's use counted again from the map
    fn recount(&mut self) {
        for (_, u) in self.limits.values_mut() {
            *u = PrefixUse::default();
        }
        if self.limits.is_empty() {
            return;
        }
        let kvs: Vec<(Vec<u8>, u64)> = self.map.values().map(|kv| (kv.key.clone(), size(kv))).collect();
        for (key, n) in kvs {
            if let Some(p) = self.prefix_of(&key)
                && let Some((_, u)) = self.limits.get_mut(&p) {
                    u.keys += 1;
                    u.bytes += n;
                }
        }
    }

    /// `prefix`'s limits and use, when it is limited
    pub(crate) fn limit_of(&self, prefix: &[u8]) -> Option<(PrefixLimit, PrefixUse)> {
        self.limits.get(prefix).copied()
    }

    /// The watcher limit for a watch on `key`: its longest limited prefix and that prefix's
    /// limit, when it has one
    pub(crate) fn watcher_limit(&self, key: &[u8]) -> Option<(Vec<u8>, u64)> {
        let p = self.prefix_of(key)?;
        let (l, _) = self.limits.get(&p)?;
        (l.watchers > 0).then(|| (p, l.watchers))
    }

    /// Whether the puts `writes` - each a key and its new value's length - fit their prefixes'
    /// limits together: a key already there counts its new size in place of its old one, a key
    /// written twice counts once, at its last size
    pub(crate) fn admits(&self, writes: &[(&[u8], usize)]) -> Result<(), Over> {
        if self.limits.is_empty() {
            return Ok(());
        }
        let mut last: HashMap<&[u8], usize> = HashMap::new();
        for (k, len) in writes {
            last.insert(*k, *len);
        }
        let mut delta: HashMap<Vec<u8>, (i64, i64)> = HashMap::new();
        for (k, len) in last {
            let Some(p) = self.prefix_of(k) else { continue };
            let d = delta.entry(p).or_default();
            let new = (k.len() + len) as i64;
            match self.map.get(k) {
                Some(old) => d.1 += new - size(old) as i64,
                None => {
                    d.0 += 1;
                    d.1 += new;
                }
            }
        }
        for (p, (keys, bytes)) in delta {
            let Some((l, u)) = self.limits.get(&p) else { continue };
            if l.keys > 0 && keys > 0 && u.keys as i64 + keys > l.keys as i64 {
                return Err(Over::Keys { prefix: p, limit: l.keys });
            }
            if l.bytes > 0 && bytes > 0 && u.bytes as i64 + bytes > l.bytes as i64 {
                return Err(Over::Bytes { prefix: p, limit: l.bytes });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "vault_test.rs"]
mod tests;

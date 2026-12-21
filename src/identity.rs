// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
//! [identity] A caller the embedder names (YT global 2.10, owner 2026-12-20).
//!
//! An embedder that verifies its callers itself - a gateway's assertion on a connection
//! whose certificate is the gateway's, say - hands etcd a hook. Every client call asks it
//! first, after a peer's proof and before signon's accounts (`auth`):
//!
//! - [`Identified::Caller`]: the call is that caller's. Its grants decide: a range read or
//!   written must lie inside what the grants giving that access cover together, as signon's
//!   permissions do. A call on no keys - a lease's grant, the member list, an alarm's list, a
//!   compaction (none here) - is let, as to any signed-in account. A caller the host named is
//!   never `root`: the management calls refuse it; nor a peer: `x-peer` with it is refused.
//! - [`Identified::Refused`]: the host knows the call is not to be served - refused, unheard.
//! - [`Identified::NotMine`]: not a caller of the host's; the other checks decide, as before.
//!
//! The hook sees the call's metadata only: what it trusts in it - a header its own layer
//! set after taking away any the client sent - is the embedder's to make sure of.

use std::sync::Arc;

use tonic::metadata::MetadataMap;

/// read, as `coord::READ`
pub const READ: i16 = crate::coord::READ;
/// write, as `coord::WRITE`
pub const WRITE: i16 = crate::coord::WRITE;
/// both
pub const READWRITE: i16 = READ | WRITE;

/// A range of keys a caller may read, write or both: etcd's range - `range_end` empty, the
/// key alone; `\0`, every key from `key` on; else `key` up to `range_end`, not included
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub key: Vec<u8>,
    pub range_end: Vec<u8>,
    /// [`READ`], [`WRITE`] or [`READWRITE`]
    pub perm: i16,
}

impl Grant {
    /// every key that starts with `prefix`
    pub fn prefix(prefix: &[u8], perm: i16) -> Grant {
        Grant { key: prefix.to_vec(), range_end: prefix_end(prefix), perm }
    }
}

/// A caller as the embedder knows it: its name (for the messages) and its grants
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub grants: Vec<Grant>,
}

/// What the hook says of a call
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identified {
    /// not the host's caller: the other checks decide
    NotMine,
    /// the host's caller
    Caller(Identity),
    /// refused, with the reason the caller is told
    Refused(String),
}

/// The embedder's hook, asked on every client call
pub type IdentityHook = Arc<dyn Fn(&MetadataMap) -> Identified + Send + Sync>;

/// [identity] The HTTP request of a client call
pub type HttpRequest = tonic::codegen::http::Request<tonic::body::Body>;

/// [identity] The embedder's hook on each call's HTTP request, before etcd's service sees it
/// (`EtcdNode::add_all_services_hooked`): what the embedder knows of the connection - the uuid
/// its verified certificate names, from the request's `TcpConnectInfo` - put into a header its
/// [`IdentityHook`] trusts, after taking away any the client sent.
pub type RequestHook = Arc<dyn Fn(&mut HttpRequest) + Send + Sync>;

/// [identity] A service of etcd's behind the embedder's [`RequestHook`]
#[derive(Clone)]
pub struct Hooked<S> {
    inner: S,
    hook: RequestHook,
}

impl<S> Hooked<S> {
    pub fn new(inner: S, hook: RequestHook) -> Self {
        Hooked { inner, hook }
    }
}

impl<S: tonic::server::NamedService> tonic::server::NamedService for Hooked<S> {
    const NAME: &'static str = S::NAME;
}

impl<S> tonic::codegen::Service<HttpRequest> for Hooked<S>
where
    S: tonic::codegen::Service<HttpRequest, Response = tonic::codegen::http::Response<tonic::body::Body>,
        Error = std::convert::Infallible> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: HttpRequest) -> Self::Future {
        (self.hook)(&mut req);
        self.inner.call(req)
    }
}

/// The end of the range of every key starting with `prefix`: the prefix with its last byte
/// short of 0xff raised by one, the bytes after it dropped; `\0` (every key) when there is
/// none - an empty prefix, or one of 0xff alone
pub fn prefix_end(prefix: &[u8]) -> Vec<u8> {
    let mut end = prefix.to_vec();
    while let Some(last) = end.pop() {
        if last < 0xff {
            end.push(last + 1);
            return end;
        }
    }
    vec![0]
}

/// `[start, end)`, `end` `None` for no end: one of etcd's ranges as an interval of keys
fn interval(key: &[u8], range_end: &[u8]) -> (Vec<u8>, Option<Vec<u8>>) {
    if range_end.is_empty() {
        // the key alone: up to its immediate successor
        let mut next = key.to_vec();
        next.push(0);
        (key.to_vec(), Some(next))
    } else if range_end == [0] {
        (key.to_vec(), None)
    } else {
        (key.to_vec(), Some(range_end.to_vec()))
    }
}

/// Whether `grants` let `want` ([`READ`], [`WRITE`] or both) on the range `key`..`range_end`:
/// the range must lie inside what the grants giving `want` cover together - two adjacent
/// grants cover a range across both. A range whose end is not after its start is let
/// nowhere; `want` 0 or past [`READWRITE`] is let nowhere. As signon's `permits`.
pub fn permits(grants: &[Grant], key: &[u8], range_end: &[u8], want: i16) -> bool {
    if want & READWRITE == 0 || want & !READWRITE != 0 {
        return false;
    }
    let (start, end) = interval(key, range_end);
    if matches!(&end, Some(e) if *e <= start) {
        return false;
    }
    let mut granted: Vec<(Vec<u8>, Option<Vec<u8>>)> = grants
        .iter()
        .filter(|g| g.perm & want == want)
        .map(|g| interval(&g.key, &g.range_end))
        .filter(|(s, e)| e.as_ref().is_none_or(|e| e > s))
        .collect();
    granted.sort_by(|a, b| a.0.cmp(&b.0));
    // the covered stretch is [start, to); each grant beginning at or before `to` may
    // stretch it, the first one beginning after it is a gap no later one can close
    let mut to = start;
    for (s, e) in granted {
        if s > to {
            return false;
        }
        match e {
            None => return true,
            Some(e) if e > to => to = e,
            Some(_) => {}
        }
        if matches!(&end, Some(want_to) if to >= *want_to) {
            return true;
        }
    }
    false
}

#[cfg(test)]
#[path = "identity_test.rs"]
mod tests;

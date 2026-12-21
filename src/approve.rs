// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
//! [approve] Approvals of a queue's messages (feature `approvals`): the permission counter.
//!
//! A queue with an approval definition is gated. A message put to it is held, not handed to a
//! consumer, until enough different accounts approved it. The votes are collected on a key - the
//! message's state, `/approval/<queue>/<key>`, readable and watchable as any key - and once the
//! count is reached the message goes into the queue for processing, as any other message.
//!
//! - **The definition** is the queue's and labac's: `/approval/<queue>` holds
//!   `{"need": 2, "alias": "queue"}`, put and deleted by `root`. `need` is how many different
//!   accounts approve; `alias` the labac resource kind the queue is a resource of - in signon a
//!   resource of that kind with the queue's name as its id, and ACL entries that give a group its
//!   level there (an entry on `*`: on every queue).
//! - **Who may what** is signon's approval scale (`labac::APPROVAL_ACTIONS`): view 1, comment 2,
//!   recommend 3, approve 4, veto 5, override 6 - a level gives its action and the ones below.
//!   The account is the token's, so authentication is on; its groups are its labac subject's and
//!   its signon roles.
//! - **A vote** is a put on the message's state key, its value the action: `approve`, `veto`,
//!   `override`, `recommend`, or `comment <text>`.
//!   - An approval counts once an account and is not taken back: to approve is not to disapprove.
//!   - A veto blocks every approval and drops the voting: the approvals collected are gone.
//!   - An override lifts a veto, and the voting starts again.
//!   - A recommendation and a comment are kept on the state and count for nothing.
//! - **Steps** (`{"steps": [{"name": "manager", "need": 1}, {"name": "finance", "need": 2,
//!   "auto": "pay-check"}]}`): every step predefined, voted in order - the next one opens when its
//!   count is complete, the message goes on after the last. A step's `resource` is the labac
//!   resource its voters are judged on (the queue's name unless said). A step's `auto` is a queue
//!   an rppd function consumes: when the step opens, the message is put there, and the function -
//!   the business logic - approves it as its own account (`approve @<step>`) when its conditions
//!   hold; otherwise it leaves the step to the people who vote on it.
//!   `{"need": 2}` is one step.
//! - **A message is withdrawn** by a delete of its state key: by its producer, or `root`.
//! - **One node decides**, the leader, as for leases and locks: a put on another node is sent
//!   on to it. A definition and a waiting message with its votes are system records (`sys.rs`),
//!   written before the answer, so a new leader goes on with them.
//!
//! The rules themselves are plain functions here ([`vote`]); the node's side follows them.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// the namespace of the definitions and of the messages' state keys
pub const PREFIX: &str = "/approval/";
/// the labac resource kind a queue is a resource of, unless its definition names another
pub const ALIAS: &str = "queue";
/// a definition's system record: this, then the queue's name
pub(crate) const DEF_REC: &str = "apv/def/";
/// a waiting message's system record: this, the queue's name, `/`, the message key in hex
pub(crate) const MSG_REC: &str = "apv/msg/";
/// [approve-steps] a definition's steps, apart from its record: this, then the queue's name. The
/// definition's own record keeps `need` (every step's count added up) and `alias` only, as a node
/// before steps reads it - such a node gates the queue by that count, never opens it
pub(crate) const STEPS_REC: &str = "apv/steps/";
/// [approve-steps] an auto step's queue: this, then its name - the queue whose step it serves. Its
/// messages are the server's to put
pub(crate) const AUTO_REC: &str = "apv/auto/";
/// the most comments a message keeps, and the longest text of one
pub(crate) const MAX_COMMENTS: usize = 100;
pub(crate) const MAX_COMMENT: usize = 1000;

/// the most steps a definition has
pub const MAX_STEPS: usize = 32;
/// the name of the one step of a definition given by `need` alone
pub const ONE_STEP: &str = "approve";

/// A queue's approval definition
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    /// how many different accounts approve a message before it goes into the queue: 1 or more -
    /// the definition of one step; 0 with `steps`
    #[serde(default, skip_serializing_if = "is_zero")]
    pub need: u32,
    /// the labac resource kind the queue is a resource of
    #[serde(default = "alias_default")]
    pub alias: String,
    /// [approve-steps] the steps, voted in order; empty: the one step `need` says
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Step>,
}

/// [approve-steps] One step of a definition: every step is predefined
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    /// its name: a vote may name it (`approve @<name>`), the state shows it
    pub name: String,
    /// how many different accounts approve at this step: 1 or more
    pub need: u32,
    /// the labac resource its voters are judged on, of the definition's kind: the queue's name
    /// unless said
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// a queue an rppd function consumes: the message is put there when the step opens, and the
    /// function approves it as its own account when its conditions hold
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto: Option<String>,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

fn alias_default() -> String {
    ALIAS.to_string()
}

impl Definition {
    /// a definition as its key's value says it; what is wrong with it otherwise
    pub fn parse(text: &[u8]) -> Result<Definition, String> {
        let d: Definition = serde_json::from_slice(text).map_err(|e| e.to_string())?;
        if !name_ok(&d.alias) {
            return Err("alias is a plain name: letters, digits, _ and -".to_string());
        }
        if d.steps.is_empty() {
            if d.need < 1 {
                return Err("need is 1 or more".to_string());
            }
            return Ok(d);
        }
        if d.need != 0 {
            return Err("need or steps, not both: each step has its own need".to_string());
        }
        if d.steps.len() > MAX_STEPS {
            return Err(format!("{MAX_STEPS} steps at most"));
        }
        let mut names = BTreeSet::new();
        for s in &d.steps {
            if !name_ok(&s.name) {
                return Err(format!("a step's name is a plain name, not {:?}", s.name));
            }
            if !names.insert(s.name.as_str()) {
                return Err(format!("the step {} is named twice", s.name));
            }
            if s.need < 1 {
                return Err(format!("the step {}: need is 1 or more", s.name));
            }
            if let Some(r) = &s.resource && !name_ok(r) {
                return Err(format!("the step {}: resource is a plain name", s.name));
            }
            if let Some(a) = &s.auto && !name_ok(a) {
                return Err(format!("the step {}: auto is a queue's name", s.name));
            }
        }
        Ok(d)
    }

    /// [approve-steps] its steps: the ones it lists, or the one `need` says
    pub fn all_steps(&self) -> Vec<Step> {
        if self.steps.is_empty() {
            vec![Step { name: ONE_STEP.to_string(), need: self.need.max(1), resource: None, auto: None }]
        } else {
            self.steps.clone()
        }
    }

    /// [approve-steps] the step a waiting message is at - the last one for an index past them
    pub fn step_at(&self, p: &Pending) -> Step {
        let all = self.all_steps();
        let i = (p.step as usize).min(all.len() - 1);
        all[i].clone()
    }
}

/// a queue's name, a message key or an alias as a key's one segment: not empty, no `/`
pub(crate) fn name_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= 255 && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
}

/// A message that waits for its approvals, with the votes collected so far
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    /// the key its producer put it on, as it goes into the queue once approved - hex
    pub key: String,
    /// the message - hex
    pub value: String,
    /// its producer's account
    pub by: String,
    /// the accounts that approved, each once
    #[serde(default)]
    pub approved: BTreeSet<String>,
    /// the accounts that recommended it
    #[serde(default)]
    pub recommended: BTreeSet<String>,
    /// the comments, in order: the account and its text
    #[serde(default)]
    pub comments: Vec<(String, String)>,
    /// the account whose veto blocks it
    #[serde(default)]
    pub vetoed_by: Option<String>,
    /// [approve-steps] the step it is at: its index in the definition's steps
    #[serde(default)]
    pub step: u32,
    /// [approve-steps] this message's id, made when it was put: a vote naming it (`#<id>`) counts on
    /// this message only, never on a later one put on the same key
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    /// [approve-steps] the steps it passed, in order: each one's name and the accounts that approved
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub passed: Vec<(String, BTreeSet<String>)>,
}

/// What an account does with a waiting message
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Approve,
    Veto,
    Override,
    Recommend,
    Comment(String),
}

impl Action {
    /// a vote's value: the action's word, any case, and for a comment its text after it
    pub fn parse(value: &[u8]) -> Option<Action> {
        let text = String::from_utf8_lossy(value);
        let text = text.trim();
        let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
        match (word.to_ascii_lowercase().as_str(), rest.trim()) {
            ("approve", "") => Some(Action::Approve),
            ("veto", "") => Some(Action::Veto),
            ("override", "") => Some(Action::Override),
            ("recommend", "") => Some(Action::Recommend),
            ("comment", t) if !t.is_empty() => Some(Action::Comment(t.chars().take(MAX_COMMENT).collect())),
            _ => None,
        }
    }

    /// its name on signon's approval scale: what the account's level is asked for
    pub fn name(&self) -> &'static str {
        match self {
            Action::Approve => "approve",
            Action::Veto => "veto",
            Action::Override => "override",
            Action::Recommend => "recommend",
            Action::Comment(_) => "comment",
        }
    }
}

/// What a vote came to
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// an approval counted: so many of the ones needed
    Counted(u32, u32),
    /// the approval that completes the count: the message goes into the queue
    Released,
    /// this account approved before: counted once
    Already(u32, u32),
    /// vetoed: no approval counts, the ones collected are dropped
    Vetoed,
    /// the veto lifted: the voting starts again
    Lifted,
    /// a recommendation or a comment, kept on the state
    Noted,
    /// [approve-steps] the approval that completes a step's count: the next step opens - its name
    Next(String),
}

/// Why a vote is not taken
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// vetoed by this account: an override first
    Vetoed(String),
    /// an override of a message nobody vetoed
    NotVetoed,
}

/// [approve] The rules: `who` - an account the caller found allowed to - does `action` with the
/// waiting message `p` of a queue that needs `need` approvals
pub fn vote(p: &mut Pending, need: u32, who: &str, action: &Action) -> Result<Outcome, Refused> {
    match action {
        Action::Approve => {
            if let Some(v) = &p.vetoed_by {
                return Err(Refused::Vetoed(v.clone()));
            }
            let new = p.approved.insert(who.to_string());
            let have = p.approved.len() as u32;
            Ok(if have >= need.max(1) {
                Outcome::Released
            } else if new {
                Outcome::Counted(have, need)
            } else {
                Outcome::Already(have, need)
            })
        }
        Action::Veto => {
            p.vetoed_by = Some(who.to_string());
            p.approved.clear();
            Ok(Outcome::Vetoed)
        }
        Action::Override => {
            if p.vetoed_by.take().is_none() {
                return Err(Refused::NotVetoed);
            }
            Ok(Outcome::Lifted)
        }
        Action::Recommend => {
            p.recommended.insert(who.to_string());
            Ok(Outcome::Noted)
        }
        Action::Comment(text) => {
            if p.comments.len() >= MAX_COMMENTS {
                p.comments.remove(0);
            }
            p.comments.push((who.to_string(), text.clone()));
            Ok(Outcome::Noted)
        }
    }
}

/// [approve-steps] The rules with steps: a vote at the step `p` is at; the approval that completes
/// a step's count opens the next one, and the last step's releases the message
pub fn step_vote(p: &mut Pending, d: &Definition, who: &str, action: &Action) -> Result<Outcome, Refused> {
    let all = d.all_steps();
    let i = (p.step as usize).min(all.len() - 1);
    match vote(p, all[i].need, who, action)? {
        Outcome::Released if i + 1 < all.len() => {
            let approved = std::mem::take(&mut p.approved);
            p.passed.push((all[i].name.clone(), approved));
            p.step = (i + 1) as u32;
            Ok(Outcome::Next(all[i + 1].name.clone()))
        }
        o => Ok(o),
    }
}

/// [approve-steps] A vote's value, the step it names (`@<step>`) and the message it names
/// (`#<id>`), each a last word of it, in either order: a vote meant for one step is not counted at
/// another, nor one meant for a message on a later message put on the same key (an auto step's
/// function that answers late). A comment's text is its own: never read for either.
pub fn named_step(value: &[u8]) -> (Vec<u8>, Option<String>) {
    let (v, step, _) = named(value);
    (v, step)
}

/// [approve-steps] a vote's value, the step and the message id it names
pub fn named(value: &[u8]) -> (Vec<u8>, Option<String>, Option<String>) {
    let text = String::from_utf8_lossy(value);
    let mut text = text.trim().to_string();
    if text.split_whitespace().next().is_some_and(|w| w.eq_ignore_ascii_case("comment")) {
        return (value.to_vec(), None, None);
    }
    let (mut step, mut id) = (None, None);
    for _ in 0..2 {
        let Some((head, last)) = text.rsplit_once(char::is_whitespace) else { break };
        let (head, last) = (head.trim().to_string(), last.to_string());
        match last.split_at_checked(1) {
            Some(("@", n)) if step.is_none() && name_ok(n) => step = Some(n.to_string()),
            Some(("#", n)) if id.is_none() && name_ok(n) => id = Some(n.to_string()),
            _ => break,
        }
        text = head;
    }
    if step.is_none() && id.is_none() {
        return (value.to_vec(), None, None);
    }
    (text.into_bytes(), step, id)
}

/// [approve-steps] the key an auto step's message is put on, in its queue: one a waiting message
/// and step - the queue, the key and the step, `/` between them (no name has one), in hex - so a
/// step opened again (after an override) puts it again on the same key, and no two meet
pub fn auto_key(auto: &str, queue: &str, key: &str, step: &str) -> Vec<u8> {
    format!("/q/{auto}/p/{}", crate::sys::hex(format!("{queue}/{key}/{step}").as_bytes())).into_bytes()
}

/// [approve-steps] the message an auto step's function gets: the waiting message, where to vote and
/// the vote that approves this step
pub fn auto_message(queue: &str, key: &str, step: &str, p: &Pending) -> String {
    let value = crate::sys::unhex(&p.value).unwrap_or_default();
    serde_json::json!({
        "queue": queue,
        "key": key,
        "step": step,
        "by": p.by,
        "value": String::from_utf8_lossy(&value),
        "id": p.id,
        "vote_key": String::from_utf8_lossy(&state_key(queue, key)),
        "approve": if p.id.is_empty() { format!("approve @{step}") } else { format!("approve @{step} #{}", p.id) },
    }).to_string()
}

/// What a key of the approvals' namespace names
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// `/approval/<queue>`: the queue's definition
    Definition(String),
    /// `/approval/<queue>/<key>`: a waiting message's state
    Message(String, String),
}

/// the definition or the message a key of `/approval/` names; `None` no key of theirs
pub fn target(key: &[u8]) -> Option<Target> {
    let rest = std::str::from_utf8(key).ok()?.strip_prefix(PREFIX)?;
    match rest.split_once('/') {
        None if name_ok(rest) => Some(Target::Definition(rest.to_string())),
        Some((q, k)) if name_ok(q) && name_ok(k) => Some(Target::Message(q.to_string(), k.to_string())),
        _ => None,
    }
}

/// the queue and the message key of a producer's put - `/q/<queue>/p/<key>` or
/// `/queue/<queue>/producer/<key>`, the key its first segment, as the queue takes it
pub fn produced(key: &[u8]) -> Option<(String, String)> {
    let text = std::str::from_utf8(key).ok()?;
    let (rest, mark) = match text.strip_prefix("/q/") {
        Some(r) => (r, "/p/"),
        None => (text.strip_prefix("/queue/")?, "/producer/"),
    };
    let (queue, tail) = rest.split_once(mark)?;
    let k = tail.split('/').next().unwrap_or("");
    (name_ok(queue) && name_ok(k)).then(|| (queue.to_string(), k.to_string()))
}

/// the queue a key of `/q/` or `/queue/` is of, whatever the key is there
pub fn queue_of(key: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(key).ok()?;
    let name = text.strip_prefix("/q/").or_else(|| text.strip_prefix("/queue/"))?.split('/').next().unwrap_or("");
    name_ok(name).then(|| name.to_string())
}

/// whether the range `key`..`end` (etcd's: an empty end the key alone, a zero byte every key from
/// it on) reaches into the approvals' namespace
pub fn reaches(key: &[u8], end: &[u8]) -> bool {
    let prefix = PREFIX.as_bytes();
    if end.is_empty() {
        return key.starts_with(prefix);
    }
    // the namespace is the keys from `/approval/` up to `/approval0`
    let mut after = prefix.to_vec();
    if let Some(last) = after.last_mut() {
        *last += 1;
    }
    key < after.as_slice() && (end == [0] || end > prefix)
}

/// a waiting message's state key
pub fn state_key(queue: &str, key: &str) -> Vec<u8> {
    format!("{PREFIX}{queue}/{key}").into_bytes()
}

/// a queue's definition record, and a waiting message's
pub(crate) fn def_rec(queue: &str) -> String {
    format!("{DEF_REC}{queue}")
}

pub(crate) fn steps_rec(queue: &str) -> String {
    format!("{STEPS_REC}{queue}")
}

pub(crate) fn auto_rec(auto: &str) -> String {
    format!("{AUTO_REC}{auto}")
}

/// [approve-steps] the record a node before steps reads: `need` every step's count added up
pub(crate) fn def_record(d: &Definition) -> Definition {
    Definition { need: d.all_steps().iter().map(|s| s.need).sum::<u32>().max(1), alias: d.alias.clone(), steps: vec![] }
}

pub(crate) fn msg_rec(queue: &str, key: &str) -> String {
    format!("{MSG_REC}{queue}/{}", crate::sys::hex(key.as_bytes()))
}

/// [approve] A waiting message's state as its key shows it: who put it, the count and the votes -
/// and the message itself, for the ones who decide on it
pub fn state(queue: &str, d: &Definition, p: &Pending) -> String {
    let value = crate::sys::unhex(&p.value).unwrap_or_default();
    let at = d.step_at(p);
    let mut shown = serde_json::json!({
        "queue": queue,
        "need": at.need,
        "by": p.by,
        "approved": p.approved,
        "recommended": p.recommended,
        "comments": p.comments.iter().map(|(by, text)| serde_json::json!({ "by": by, "text": text })).collect::<Vec<_>>(),
        "vetoed_by": p.vetoed_by,
        "value": String::from_utf8_lossy(&value),
    });
    // [approve-steps] with steps: the step it is at, every step, and the ones it passed
    if !d.steps.is_empty() {
        shown["step"] = serde_json::json!(at.name);
        shown["steps"] = serde_json::json!(d.steps.iter().map(|s| serde_json::json!({ "name": s.name, "need": s.need, "auto": s.auto })).collect::<Vec<_>>());
        shown["passed"] = serde_json::json!(p.passed.iter().map(|(s, by)| serde_json::json!({ "step": s, "approved": by })).collect::<Vec<_>>());
    }
    shown.to_string()
}

// ---- the node's side ---------------------------------------------------------------------

use tonic::metadata::MetadataMap;
use tonic::{Request, Response, Status};

use crate::cluster::EtcdNode;
use crate::coord::{has, XFWD};
use crate::etcdpb::etcdserverpb::kv_client::KvClient;
use crate::etcdpb::etcdserverpb::{DeleteRangeRequest, DeleteRangeResponse, PutRequest, PutResponse};

/// one vote, one message put, one definition at a time on a node: each reads a record, changes
/// it and writes it
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

impl EtcdNode {
    /// a queue's definition, as this node holds it: `None` the queue is not gated
    pub(crate) async fn approval_of(&self, queue: &str) -> Option<Definition> {
        let mut d: Definition = self.sys.get(&def_rec(queue)).await.and_then(|t| serde_json::from_str(&t).ok())?;
        // [approve-steps] its steps, kept apart: a definition of one step has none
        if let Some(steps) = self.sys.get(&steps_rec(queue)).await.and_then(|t| serde_json::from_str::<Vec<Step>>(&t).ok())
            && !steps.is_empty() {
            d.need = 0;
            d.steps = steps;
        }
        Some(d)
    }

    /// [approve-steps] the queue whose auto step a queue serves: `None` it serves none
    pub(crate) async fn auto_of(&self, queue: &str) -> Option<String> {
        self.sys.get(&auto_rec(queue)).await
    }

    /// the caller's account: authentication is on - a vote is an account's - and its token good
    async fn approver(&self, meta: &MetadataMap) -> Result<(crate::auth::Approver, signon::labac::Acl), Status> {
        let Some(auth) = self.auth.as_ref().filter(|a| a.is_on()) else {
            return Err(Status::failed_precondition(tr!("approve.no_auth")));
        };
        let Some(token) = meta.get("token").and_then(|t| t.to_str().ok()) else {
            return Err(Status::unauthenticated(tr!("auth.no_token")));
        };
        let who = auth.approver(token).await?.ok_or_else(|| Status::unauthenticated(tr!("auth.bad_token")))?;
        Ok((who, auth.acl().await?))
    }

    /// a call of the approvals' as the leader takes it: `None` here, on the leader
    async fn approve_route(&self, meta: &MetadataMap) -> Result<Option<tonic::transport::Channel>, Status> {
        self.route_to_leader(has(meta, XFWD)).await
    }

    fn approve_ok(&self) -> Response<PutResponse> {
        Response::new(PutResponse { header: Some(self.response_header()), prev_kv: None })
    }

    /// the state a waiting message's key shows, put as an ordinary key: every node has it, and a
    /// watch of it sees each vote
    async fn approve_show(&self, queue: &str, key: &str, d: &Definition, p: &Pending) -> Result<(), Status> {
        let put = PutRequest { key: state_key(queue, key), value: state(queue, d, p).into_bytes(), ..Default::default() };
        self.put_kv(put, &None).await.map(|_| ())
    }

    /// [approve] A put that is the approvals' own: a definition (`target_only`: asked before the
    /// key's own permission, which is labac's and `root`'s here), a vote, or a message put to a
    /// gated queue. `None`: no put of theirs - it goes on as any put.
    pub(crate) async fn approve_put(&self, meta: &MetadataMap, r: &PutRequest, target_only: bool) -> Result<Option<Response<PutResponse>>, Status> {
        // a peer's own put - the state key replicated, a released message on its way to its
        // dispatcher - is no client's: only a client's call, also one sent on for it, is asked
        if meta.get(crate::etcdpb::XPEER).is_some() && !has(meta, XFWD) {
            return Ok(None);
        }
        let named = target(&r.key);
        let produced = match (&named, target_only) {
            (None, false) => produced(&r.key),
            _ => None,
        };
        let gated = match &produced {
            Some((q, _)) => self.approval_of(q).await,
            None => None,
        };
        // [approve-steps] an auto step's queue: its messages are the server's - a client's would be a
        // function's call nobody's step made
        if let Some((q, _)) = self::produced(&r.key) && self.auto_of(&q).await.is_some() {
            return Err(Status::permission_denied(tr!("approve.not_here", key = String::from_utf8_lossy(&r.key))));
        }
        if named.is_none() && gated.is_none() {
            if target_only {
                // a key of the namespace that names neither: nothing is kept there by hand
                return match reaches(&r.key, &[]) {
                    true => Err(Status::permission_denied(tr!("approve.not_here", key = String::from_utf8_lossy(&r.key)))),
                    false => Ok(None),
                };
            }
            // any other key of a gated queue - its registry, a delivery's - is the server's to put:
            // a client's put there would be a message nobody approved
            return match queue_of(&r.key) {
                Some(q) if self.approval_of(&q).await.is_some() => Err(Status::permission_denied(tr!("approve.not_here", key = String::from_utf8_lossy(&r.key)))),
                _ => Ok(None),
            };
        }
        if let Some(ch) = self.approve_route(meta).await? {
            return KvClient::new(ch).put(self.peer_call(r.clone(), XFWD, Some(meta)).await).await.map(Some);
        }
        let (who, acl) = self.approver(meta).await?;
        let _one = ONE.lock().await;
        match (named, produced) {
            // the queue's definition: root's to say
            (Some(Target::Definition(queue)), _) => {
                if !who.root {
                    return Err(Status::permission_denied(tr!("auth.not_root", user = who.name)));
                }
                // the server's own queues - the sequences' - are gated by nobody
                if crate::sys::reserved_queue(format!("/q/{queue}/p/x").as_bytes()) {
                    return Err(Status::invalid_argument(tr!("approve.bad_def", err = format!("{queue} is a queue of the server's own"))));
                }
                let d = Definition::parse(&r.value).map_err(|e| Status::invalid_argument(tr!("approve.bad_def", err = e)))?;
                let bad = |e: String| Status::invalid_argument(tr!("approve.bad_def", err = e));
                // [approve-steps] an auto step's queue is the server's to put: another queue, gated by
                // nobody, no queue of the server's own, and serving one queue's steps only
                for a in d.steps.iter().filter_map(|s| s.auto.as_deref()) {
                    if a == queue || crate::sys::reserved_queue(format!("/q/{a}/p/x").as_bytes()) || self.approval_of(a).await.is_some() {
                        return Err(bad(format!("auto {a}: the queue of the step's function is neither this queue, nor a gated one, nor one of the server's own")));
                    }
                    if let Some(other) = self.auto_of(a).await && other != queue {
                        return Err(bad(format!("auto {a}: it serves the steps of queue {other}")));
                    }
                }
                // nor is a queue gated that serves another's auto step
                if let Some(other) = self.auto_of(&queue).await {
                    return Err(bad(format!("{queue} serves an auto step of queue {other}: its messages are the server's")));
                }
                // a definition changes only while no message waits: a waiting one is at a step of it
                let old = self.approval_of(&queue).await;
                if old.as_ref().is_some_and(|o| *o != d) {
                    let n = self.waiting(&queue).await;
                    if n > 0 {
                        return Err(Status::failed_precondition(tr!("approve.still_waiting", n = n, queue = queue)));
                    }
                }
                // its steps first, then the record a node before steps reads, then the auto queues'
                // marks: a node reading between sees the queue gated, never open
                self.sys_write(&steps_rec(&queue), (!d.steps.is_empty()).then(|| serde_json::to_string(&d.steps).unwrap_or_default())).await?;
                self.sys_write(&def_rec(&queue), Some(serde_json::to_string(&def_record(&d)).unwrap_or_default())).await?;
                for s in old.iter().flat_map(|o| o.steps.iter()).filter_map(|s| s.auto.as_deref()) {
                    if !d.steps.iter().any(|n| n.auto.as_deref() == Some(s)) {
                        self.sys_write(&auto_rec(s), None).await?;
                    }
                }
                for a in d.steps.iter().filter_map(|s| s.auto.as_deref()) {
                    self.sys_write(&auto_rec(a), Some(queue.clone())).await?;
                }
                let text = serde_json::to_string(&d).unwrap_or_default();
                self.put_kv(PutRequest { key: r.key.clone(), value: text.into_bytes(), ..Default::default() }, &None).await?;
            }
            // a vote on a waiting message
            (Some(Target::Message(queue, key)), _) => {
                let none = || Status::not_found(tr!("approve.none", key = key.clone(), queue = queue.clone()));
                let d = self.approval_of(&queue).await.ok_or_else(none)?;
                let rec = msg_rec(&queue, &key);
                let mut p: Pending = self.sys.get(&rec).await.and_then(|t| serde_json::from_str(&t).ok()).ok_or_else(none)?;
                // [approve-steps] a vote that names a step counts only there
                let (value, named, id) = self::named(&r.value);
                let action = Action::parse(&value)
                    .ok_or_else(|| Status::invalid_argument(tr!("approve.bad_action", value = String::from_utf8_lossy(&r.value).chars().take(40).collect::<String>())))?;
                let at = d.step_at(&p);
                if let Some(step) = named && step != at.name {
                    return Err(Status::failed_precondition(tr!("approve.other_step", step = step, now = at.name)));
                }
                // and one that names its message counts on that message only
                if let Some(id) = id && id != p.id {
                    return Err(Status::failed_precondition(tr!("approve.other_message", key = key, queue = queue)));
                }
                // its voters are judged on the step's resource: the queue's unless the step names another
                let resource = at.resource.clone().unwrap_or_else(|| queue.clone());
                if !acl.allowed(&who.subject, &d.alias, &resource, action.name()) {
                    return Err(Status::permission_denied(tr!("approve.denied", user = who.name, action = action.name(), queue = queue)));
                }
                match step_vote(&mut p, &d, &who.name, &action) {
                    Err(Refused::Vetoed(by)) => return Err(Status::failed_precondition(tr!("approve.vetoed", user = by))),
                    Err(Refused::NotVetoed) => return Err(Status::failed_precondition(tr!("approve.not_vetoed"))),
                    Ok(Outcome::Released) => {
                        // into the queue first, its record after: a leader lost between the two
                        // leaves a message that is released again at its next approval - at least
                        // once, as a queue's messages are
                        let message = PutRequest { key: crate::sys::unhex(&p.key).unwrap_or_default(),
                            value: crate::sys::unhex(&p.value).unwrap_or_default(), ..Default::default() };
                        let mut message = Request::new(message);
                        message.extensions_mut().insert(crate::kv::InProcess);
                        self.put_impl(message).await?;
                        self.sys_write(&rec, None).await?;
                        let _ = self.kv_delete(state_key(&queue, &key)).await;
                    }
                    Ok(o) => {
                        self.sys_write(&rec, Some(serde_json::to_string(&p).unwrap_or_default())).await?;
                        self.approve_show(&queue, &key, &d, &p).await?;
                        // [approve-steps] a step opened - the next one, or the same again once a veto
                        // was lifted: an auto step's function is asked
                        if matches!(o, Outcome::Next(_) | Outcome::Lifted) {
                            self.approve_auto(&queue, &key, &d, &p).await;
                        }
                    }
                }
            }
            // a message put to a gated queue: it waits
            (None, Some((queue, key))) => {
                let Some(d) = gated else { return Ok(None) };
                self.approve_hold(&queue, &key, &r.key, &r.value, &who.name, &d).await?;
            }
            (None, None) => return Ok(None),
        }
        Ok(Some(self.approve_ok()))
    }

    /// [approve] A delete that is the approvals' own - of one key: a waiting message withdrawn (its
    /// producer's, or `root`'s), or a queue's definition taken away (`root`'s, while no message of
    /// the queue waits). `None`: no delete of theirs.
    pub(crate) async fn approve_delete(&self, meta: &MetadataMap, r: &DeleteRangeRequest) -> Result<Option<Response<DeleteRangeResponse>>, Status> {
        if meta.get(crate::etcdpb::XPEER).is_some() && !has(meta, XFWD) {
            return Ok(None);
        }
        let Some(named) = target(&r.key).filter(|_| r.range_end.is_empty()) else {
            // a range that reaches into the namespace would take the states and leave their records -
            // while there are any: a node that gates nothing deletes as it always did
            return match reaches(&r.key, &r.range_end) && self.approvals_held().await {
                true => Err(Status::permission_denied(tr!("approve.not_here", key = String::from_utf8_lossy(&r.key)))),
                false => Ok(None),
            };
        };
        if let Some(ch) = self.approve_route(meta).await? {
            return KvClient::new(ch).delete_range(self.peer_call(r.clone(), XFWD, Some(meta)).await).await.map(Some);
        }
        let (who, _) = self.approver(meta).await?;
        let _one = ONE.lock().await;
        let deleted = match named {
            Target::Definition(queue) => {
                if !who.root {
                    return Err(Status::permission_denied(tr!("auth.not_root", user = who.name)));
                }
                let n = self.waiting(&queue).await;
                if n > 0 {
                    return Err(Status::failed_precondition(tr!("approve.still_waiting", n = n, queue = queue)));
                }
                let old = self.approval_of(&queue).await;
                // the record a node before steps reads first: the queue is open once it is gone
                self.sys_write(&def_rec(&queue), None).await?;
                self.sys_write(&steps_rec(&queue), None).await?;
                for a in old.iter().flat_map(|o| o.steps.iter()).filter_map(|s| s.auto.as_deref()) {
                    self.sys_write(&auto_rec(a), None).await?;
                }
                old.is_some()
            }
            Target::Message(queue, key) => {
                let rec = msg_rec(&queue, &key);
                let Some(p) = self.sys.get(&rec).await.and_then(|t| serde_json::from_str::<Pending>(&t).ok()) else {
                    return Err(Status::not_found(tr!("approve.none", key = key, queue = queue)));
                };
                if !who.root && p.by != who.name {
                    return Err(Status::permission_denied(tr!("approve.not_yours")));
                }
                self.sys_write(&rec, None).await?;
                true
            }
        };
        let _ = self.kv_delete(r.key.clone()).await;
        Ok(Some(Response::new(DeleteRangeResponse { header: Some(self.response_header()), deleted: deleted as i64, prev_kvs: vec![] })))
    }
}

impl EtcdNode {
    /// [approve] A message to a gated queue held for its approvals, put by `by`: its record, the
    /// state its key shows, an auto step's function asked. Under `ONE`.
    async fn approve_hold(&self, queue: &str, key: &str, msg_key: &[u8], value: &[u8], by: &str, d: &Definition) -> Result<(), Status> {
        let rec = msg_rec(queue, key);
        if self.sys.get(&rec).await.is_some() {
            return Err(Status::already_exists(tr!("approve.waits", key = key, queue = queue)));
        }
        let p = Pending { key: crate::sys::hex(msg_key), value: crate::sys::hex(value), by: by.to_string(),
            id: uuid::Uuid::new_v4().simple().to_string(), ..Default::default() };
        self.sys_write(&rec, Some(serde_json::to_string(&p).unwrap_or_default())).await?;
        self.approve_show(queue, key, d, &p).await?;
        self.approve_auto(queue, key, d, &p).await;
        Ok(())
    }

    /// [approve] Whether `queue` is gated on this node: a definition holds a message put there
    pub async fn is_gated(&self, queue: &str) -> bool {
        self.approval_of(queue).await.is_some()
    }

    /// [approve] The embedder's own message to a gated queue (`/q/<queue>/p/<key>`), put as `by`:
    /// it waits for its approvals as a client's does - its state at `/approval/<queue>/<key>`, an
    /// auto step's function asked - and goes into the queue once approved. On the leader only:
    /// `Ok(false)` on another node, and when the queue is not gated - nothing put, since a message
    /// put to an open queue goes out unapproved. A message of that key already waiting:
    /// `already_exists`.
    pub async fn embed_put_gated(&self, key: &[u8], value: &[u8], by: &str) -> Result<bool, Status> {
        let Some((queue, k)) = produced(key) else {
            return Err(Status::invalid_argument(tr!("approve.not_here", key = String::from_utf8_lossy(key))));
        };
        if self.route_to_leader(false).await?.is_some() {
            return Ok(false);
        }
        let Some(d) = self.approval_of(&queue).await else { return Ok(false) };
        let _one = ONE.lock().await;
        self.approve_hold(&queue, &k, key, value, by, &d).await?;
        Ok(true)
    }

    /// [approve-steps] The step a waiting message is at is an auto step: its message goes to the
    /// step's queue, for the rppd function there. After the record is written: a leader lost between
    /// the two leaves the step to the people who vote on it (or to an override and a veto lifted,
    /// which ask the function again). A put that fails is logged; the vote stays counted.
    async fn approve_auto(&self, queue: &str, key: &str, d: &Definition, p: &Pending) {
        let at = d.step_at(p);
        let Some(auto) = at.auto.as_deref() else { return };
        // a queue gated since (the definition refuses it; a mark lost) would hand the call on unapproved
        if self.approval_of(auto).await.is_some() {
            slog::warn!(self.log, "{}{}", crate::LP, tr!("approve.auto_failed", queue = queue, key = key, step = at.name, auto = auto, err = "gated"));
            return;
        }
        let message = PutRequest { key: auto_key(auto, queue, key, &at.name), value: auto_message(queue, key, &at.name, p).into_bytes(), ..Default::default() };
        let mut message = Request::new(message);
        message.extensions_mut().insert(crate::kv::InProcess);
        if let Err(e) = self.put_impl(message).await {
            slog::warn!(self.log, "{}{}", crate::LP, tr!("approve.auto_failed", queue = queue, key = key, step = at.name, auto = auto, err = e.message()));
        }
    }

    /// how many messages of a queue wait
    async fn waiting(&self, queue: &str) -> usize {
        let waits = format!("{MSG_REC}{queue}/");
        self.sys.live().await.iter().filter(|(k, _)| k.starts_with(&waits)).count()
    }

    /// whether this node holds anything of the approvals': a definition, a waiting message
    async fn approvals_held(&self) -> bool {
        self.sys.live().await.iter().any(|(k, _)| k.starts_with(DEF_REC) || k.starts_with(MSG_REC))
    }

    /// [approve] No transaction of a client's writes the approvals' keys or into a gated queue: a
    /// definition, a vote and a message that waits are each a put of its own. `writes`: the key
    /// ranges the transaction puts or deletes (`txn_access`); what it only reads is not asked
    pub(crate) async fn approve_txn(&self, meta: &MetadataMap, writes: &[(Vec<u8>, Vec<u8>)]) -> Result<(), Status> {
        if meta.get(crate::etcdpb::XPEER).is_some() && !has(meta, XFWD) {
            return Ok(());
        }
        for (k, end) in writes {
            let gated = match queue_of(k) {
                Some(q) => self.approval_of(&q).await.is_some() || self.auto_of(&q).await.is_some(),
                None => false,
            };
            if gated || (reaches(k, end) && (end.is_empty() || self.approvals_held().await)) {
                return Err(Status::permission_denied(tr!("approve.not_here", key = String::from_utf8_lossy(k))));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "approve_test.rs"]
mod tests;

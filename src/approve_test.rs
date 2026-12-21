// Copyright (c) 2024 Vladimir Krinitsyn (DBinvent.com)
use super::*;

fn waiting() -> Pending {
    Pending { key: crate::sys::hex(b"/q/pay/p/k1"), value: crate::sys::hex(b"pay 100"), by: "pat".into(), ..Default::default() }
}

/// [approve] an approval counts once an account; the one that completes the count releases
#[test]
fn approvals_are_counted_by_account() {
    let mut p = waiting();
    assert_eq!(vote(&mut p, 2, "ann", &Action::Approve), Ok(Outcome::Counted(1, 2)));
    assert_eq!(vote(&mut p, 2, "ann", &Action::Approve), Ok(Outcome::Already(1, 2)), "the same account again: counted once");
    assert_eq!(vote(&mut p, 2, "bob", &Action::Approve), Ok(Outcome::Released));
    assert_eq!(p.approved.iter().cloned().collect::<Vec<_>>(), vec!["ann", "bob"]);
    // one approval is enough where one is asked; a need of 0 is read as 1, never as none
    assert_eq!(vote(&mut waiting(), 1, "ann", &Action::Approve), Ok(Outcome::Released));
    assert_eq!(vote(&mut waiting(), 0, "ann", &Action::Approve), Ok(Outcome::Released));
    // a count already complete - a release that did not go through - releases at the next approval
    let mut full = waiting();
    full.approved = ["ann".to_string(), "bob".to_string()].into_iter().collect();
    assert_eq!(vote(&mut full, 2, "ann", &Action::Approve), Ok(Outcome::Released));
}

/// [approve] a veto blocks every approval and drops the ones collected; an override lifts it and
/// the voting starts again; to approve is not to disapprove - there is no such vote
#[test]
fn a_veto_drops_the_voting_and_an_override_lifts_it() {
    let mut p = waiting();
    vote(&mut p, 3, "ann", &Action::Approve).unwrap();
    vote(&mut p, 3, "bob", &Action::Approve).unwrap();
    assert_eq!(vote(&mut p, 3, "vic", &Action::Veto), Ok(Outcome::Vetoed));
    assert!(p.approved.is_empty() && p.vetoed_by.as_deref() == Some("vic"), "the approvals collected are dropped");
    assert_eq!(vote(&mut p, 3, "cat", &Action::Approve), Err(Refused::Vetoed("vic".into())));
    assert!(p.approved.is_empty(), "a refused approval is not kept for later");
    // another veto over it names the later account
    assert_eq!(vote(&mut p, 3, "wes", &Action::Veto), Ok(Outcome::Vetoed));
    assert_eq!(vote(&mut p, 3, "ovi", &Action::Override), Ok(Outcome::Lifted));
    assert_eq!(p.vetoed_by, None);
    assert_eq!(vote(&mut p, 3, "ann", &Action::Approve), Ok(Outcome::Counted(1, 3)), "from none again");
    assert_eq!(vote(&mut p, 3, "ovi", &Action::Override), Err(Refused::NotVetoed));
    assert_eq!(Action::parse(b"disapprove"), None);
    assert_eq!(Action::parse(b"withdraw"), None);
}

/// [approve] a recommendation and a comment are kept and count for nothing - under a veto too
#[test]
fn recommendations_and_comments_are_kept() {
    let mut p = waiting();
    assert_eq!(vote(&mut p, 1, "rae", &Action::Recommend), Ok(Outcome::Noted));
    assert_eq!(vote(&mut p, 1, "rae", &Action::Recommend), Ok(Outcome::Noted));
    assert_eq!(vote(&mut p, 1, "cam", &Action::Comment("looks right".into())), Ok(Outcome::Noted));
    assert!(p.approved.is_empty(), "neither is an approval");
    assert_eq!((p.recommended.len(), p.comments.clone()), (1, vec![("cam".to_string(), "looks right".to_string())]));
    vote(&mut p, 1, "vic", &Action::Veto).unwrap();
    assert_eq!(vote(&mut p, 1, "cam", &Action::Comment("why?".into())), Ok(Outcome::Noted));
    assert_eq!(p.recommended.len(), 1, "a veto drops the approvals, not what was said");
    // the oldest comment goes for the newest past the limit
    for i in 0..MAX_COMMENTS + 5 {
        vote(&mut p, 1, "cam", &Action::Comment(format!("c{i}"))).unwrap();
    }
    assert_eq!((p.comments.len(), p.comments.last().unwrap().1.clone()), (MAX_COMMENTS, format!("c{}", MAX_COMMENTS + 4)));
}

/// [approve] a vote's value: the action's word in any case, alone - and a comment's text
#[test]
fn a_votes_value() {
    assert_eq!(Action::parse(b"approve"), Some(Action::Approve));
    assert_eq!(Action::parse(b"  VETO \n"), Some(Action::Veto));
    assert_eq!(Action::parse(b"Override"), Some(Action::Override));
    assert_eq!(Action::parse(b"recommend"), Some(Action::Recommend));
    assert_eq!(Action::parse(b"comment  the amount is twice the order's "), Some(Action::Comment("the amount is twice the order's".into())));
    for bad in [&b""[..], b"comment", b"comment   ", b"approve all", b"veto this", b"view", b"ok", b"approve\0"] {
        assert_eq!(Action::parse(bad), None, "{:?}", String::from_utf8_lossy(bad));
    }
    assert_eq!(Action::parse(format!("comment {}", "x".repeat(MAX_COMMENT + 50)).as_bytes()).map(|a| match a {
        Action::Comment(t) => t.len(),
        _ => 0,
    }), Some(MAX_COMMENT), "a comment is cut at the limit");
    assert_eq!([Action::Approve, Action::Veto, Action::Override, Action::Recommend, Action::Comment("x".into())].map(|a| a.name()),
        ["approve", "veto", "override", "recommend", "comment"], "the names of signon's approval scale");
}

/// [approve] a definition: how many approve, and the labac kind the queue is a resource of
#[test]
fn a_definition_is_read_and_checked() {
    assert_eq!(Definition::parse(br#"{"need": 2}"#), Ok(Definition { need: 2, alias: "queue".into(), steps: vec![] }));
    assert_eq!(Definition::parse(br#"{"need": 1, "alias": "payments"}"#), Ok(Definition { need: 1, alias: "payments".into(), steps: vec![] }));
    for (bad, why) in [(&br#"{"need": 0}"#[..], "need is 1 or more"), (br#"{"need": 2, "alias": "a b"}"#, "alias is a plain name"),
                       (br#"{"need": 2, "alias": ""}"#, "alias is a plain name"), (br#"{}"#, "need"), (br#"{"need": -1}"#, "invalid"),
                       (br#"{"need": 2, "ned": 3}"#, "unknown field"), (b"2", "invalid type"), (b"", "EOF")] {
        let e = Definition::parse(bad).unwrap_err();
        assert!(e.contains(why), "{}: {e}", String::from_utf8_lossy(bad));
    }
}

/// [approve] the keys: a definition's, a waiting message's state, and a producer's put by its queue
#[test]
fn the_keys() {
    assert_eq!(target(b"/approval/pay"), Some(Target::Definition("pay".into())));
    assert_eq!(target(b"/approval/pay/k1"), Some(Target::Message("pay".into(), "k1".into())));
    for none in [&b"/approval/"[..], b"/approval", b"/approval//k", b"/approval/pay/", b"/approval/pay/k/more", b"/approvals/pay", b"/q/pay/p/k1", b"/approval/pa y"] {
        assert_eq!(target(none), None, "{}", String::from_utf8_lossy(none));
    }
    assert_eq!(produced(b"/q/pay/p/k1"), Some(("pay".into(), "k1".into())));
    assert_eq!(produced(b"/queue/pay/producer/k1"), Some(("pay".into(), "k1".into())));
    assert_eq!(produced(b"/q/pay/p/k1/more"), Some(("pay".into(), "k1".into())), "the key is its first segment, as the queue takes it");
    for none in [&b"/q/pay"[..], b"/q/pay/c/7", b"/q/pay/p/", b"/q//p/k", b"/queue/pay/p/k", b"/q/pay/producer/k", b"/x/pay/p/k", b"/q/pay/17/k"] {
        assert_eq!(produced(none), None, "{}", String::from_utf8_lossy(none));
    }
    assert_eq!(state_key("pay", "k1"), b"/approval/pay/k1".to_vec());
    assert_eq!(target(&state_key("pay", "k1")), Some(Target::Message("pay".into(), "k1".into())));
    assert_eq!((def_rec("pay"), msg_rec("pay", "k1")), ("apv/def/pay".to_string(), format!("apv/msg/pay/{}", crate::sys::hex(b"k1"))));
}

/// [approve] the state a waiting message's key shows: the count, the votes and the message
#[test]
fn the_state_a_key_shows() {
    let mut p = waiting();
    vote(&mut p, 2, "ann", &Action::Approve).unwrap();
    vote(&mut p, 2, "cam", &Action::Comment("ok".into())).unwrap();
    let s: serde_json::Value = serde_json::from_str(&state("pay", &Definition { need: 2, alias: "queue".into(), steps: vec![] }, &p)).unwrap();
    assert_eq!(s, serde_json::json!({ "queue": "pay", "need": 2, "by": "pat", "approved": ["ann"], "recommended": [],
        "comments": [{ "by": "cam", "text": "ok" }], "vetoed_by": null, "value": "pay 100" }));
    // a waiting message is a record that reads back as it was written
    assert_eq!(serde_json::from_str::<Pending>(&serde_json::to_string(&p).unwrap()).unwrap(), p);
}

/// [approve] a key's queue, and a range that reaches into the approvals' namespace
#[test]
fn a_keys_queue_and_a_range_into_the_namespace() {
    assert_eq!(queue_of(b"/q/pay/p/k1").as_deref(), Some("pay"));
    assert_eq!(queue_of(b"/queue/pay/1700000000/k1").as_deref(), Some("pay"));
    assert_eq!(queue_of(b"/q/pay").as_deref(), Some("pay"));
    assert_eq!(queue_of(b"/q/pay/c/7").as_deref(), Some("pay"));
    for none in [&b"/q/"[..], b"/q//p/k", b"/x/pay/p/k", b"/approval/pay", b"q/pay"] {
        assert_eq!(queue_of(none), None, "{}", String::from_utf8_lossy(none));
    }
    // one key
    assert!(reaches(b"/approval/pay", b"") && reaches(b"/approval/pay/k", b"") && reaches(b"/approval/", b""));
    assert!(!reaches(b"/approvals", b"") && !reaches(b"/q/pay/p/k", b"") && !reaches(b"/approval", b""));
    // a range: every key from one on, a prefix, one that ends before or starts after
    assert!(reaches(b"/", &[0]) && reaches(b"", &[0]) && reaches(b"/approval/", b"/approval0"));
    assert!(reaches(b"/a", b"/b") && reaches(b"/approval/pay/", b"/approval/pay0"));
    assert!(!reaches(b"/b", &[0]) && !reaches(b"/a", b"/approval/") && !reaches(b"/approval0", b"/b") && !reaches(b"/q/", b"/q0"));
}

fn steps_def() -> Definition {
    Definition::parse(br#"{"steps": [{"name": "manager", "need": 1}, {"name": "finance", "need": 2, "resource": "pay-fin", "auto": "pay-check"}]}"#).unwrap()
}

/// [approve-steps] a definition: `need` alone is one step; steps are named once, each needs 1 or
/// more, and a definition has one or the other
#[test]
fn a_definition_with_steps() {
    let one = Definition::parse(br#"{"need": 2}"#).unwrap();
    assert_eq!(one.all_steps(), vec![Step { name: ONE_STEP.into(), need: 2, resource: None, auto: None }]);
    let d = steps_def();
    assert_eq!((d.need, d.alias.as_str(), d.all_steps().len()), (0, ALIAS, 2));
    assert_eq!(d.steps[1].auto.as_deref(), Some("pay-check"));
    // as the system record keeps it and reads it back: no need 0 written
    let text = serde_json::to_string(&d).unwrap();
    assert!(!text.contains("\"need\":0"), "{text}");
    assert_eq!(serde_json::from_str::<Definition>(&text).unwrap(), d);
    for bad in [
        &br#"{"need": 1, "steps": [{"name": "a", "need": 1}]}"#[..],
        br#"{"steps": [{"name": "a", "need": 1}, {"name": "a", "need": 1}]}"#,
        br#"{"steps": [{"name": "a", "need": 0}]}"#,
        br#"{"steps": [{"name": "a/b", "need": 1}]}"#,
        br#"{"steps": [{"name": "a", "need": 1, "auto": "x/y"}]}"#,
        br#"{"steps": [{"name": "a", "need": 1, "resource": ""}]}"#,
        br#"{"steps": [{"name": "a", "need": 1, "when": "x"}]}"#,
        br#"{"steps": []}"#,
    ] {
        assert!(Definition::parse(bad).is_err(), "{}", String::from_utf8_lossy(bad));
    }
    let many = format!(r#"{{"steps": [{}]}}"#, (0..=MAX_STEPS).map(|i| format!(r#"{{"name": "s{i}", "need": 1}}"#)).collect::<Vec<_>>().join(","));
    assert!(Definition::parse(many.as_bytes()).is_err());
}

/// [approve-steps] the steps in order: a step's count complete opens the next one with a count of
/// its own; the last one releases; a veto at a step drops that step's approvals only
#[test]
fn steps_are_voted_in_order() {
    let d = steps_def();
    let mut p = waiting();
    assert_eq!(d.step_at(&p).name, "manager");
    assert_eq!(step_vote(&mut p, &d, "mia", &Action::Approve), Ok(Outcome::Next("finance".into())));
    assert_eq!((p.step, d.step_at(&p).name.as_str(), p.approved.len()), (1, "finance", 0));
    assert_eq!(p.passed, vec![("manager".to_string(), ["mia".to_string()].into_iter().collect())]);
    assert_eq!(step_vote(&mut p, &d, "fred", &Action::Approve), Ok(Outcome::Counted(1, 2)));
    assert_eq!(step_vote(&mut p, &d, "vic", &Action::Veto), Ok(Outcome::Vetoed));
    assert_eq!((p.step, p.approved.len(), p.passed.len()), (1, 0, 1), "a veto stays at its step");
    assert_eq!(step_vote(&mut p, &d, "ovi", &Action::Override), Ok(Outcome::Lifted));
    assert_eq!(step_vote(&mut p, &d, "fred", &Action::Approve), Ok(Outcome::Counted(1, 2)));
    assert_eq!(step_vote(&mut p, &d, "fn", &Action::Approve), Ok(Outcome::Released));
    // one step: as vote() always did
    let one = Definition::parse(br#"{"need": 1}"#).unwrap();
    assert_eq!(step_vote(&mut waiting(), &one, "ann", &Action::Approve), Ok(Outcome::Released));
    // an index past the steps (a definition changed under it) is the last step
    let mut past = waiting();
    past.step = 9;
    assert_eq!(d.step_at(&past).name, "finance");
}

/// [approve-steps] a vote that names its step; a comment's text is never read for one
#[test]
fn a_vote_names_its_step() {
    assert_eq!(named_step(b"approve @finance"), (b"approve".to_vec(), Some("finance".into())));
    assert_eq!(named_step(b"  veto   @manager "), (b"veto".to_vec(), Some("manager".into())));
    assert_eq!(named_step(b"approve"), (b"approve".to_vec(), None));
    assert_eq!(named_step(b"comment ask @bob"), (b"comment ask @bob".to_vec(), None));
    assert_eq!(named_step(b"approve @"), (b"approve @".to_vec(), None), "no name: no step");
    assert_eq!(named_step(b"approve @a/b"), (b"approve @a/b".to_vec(), None));
    assert_eq!(Action::parse(&named_step(b"approve @finance").0), Some(Action::Approve));
}

/// [approve-steps] what an auto step's function gets, and the state of a message with steps
#[test]
fn an_auto_step_s_message_and_the_state() {
    let d = steps_def();
    let mut p = waiting();
    step_vote(&mut p, &d, "mia", &Action::Approve).unwrap();
    assert_eq!(auto_key("pay-check", "pay", "k1", "finance"), format!("/q/pay-check/p/{}", crate::sys::hex(b"pay/k1/finance")).into_bytes());
    // names may hold ':' and '.': two messages never meet on one key
    assert_ne!(auto_key("c", "pay:a", "b", "s"), auto_key("c", "pay", "a:b", "s"));
    let m: serde_json::Value = serde_json::from_str(&auto_message("pay", "k1", "finance", &p)).unwrap();
    assert_eq!(m, serde_json::json!({ "queue": "pay", "key": "k1", "step": "finance", "by": "pat", "value": "pay 100", "id": "",
        "vote_key": "/approval/pay/k1", "approve": "approve @finance" }));
    // a message with its id: the function's vote names it
    p.id = "m1".into();
    let m: serde_json::Value = serde_json::from_str(&auto_message("pay", "k1", "finance", &p)).unwrap();
    assert_eq!(m["approve"].as_str(), Some("approve @finance #m1"));
    assert_eq!(named(m["approve"].as_str().unwrap().as_bytes()), (b"approve".to_vec(), Some("finance".into()), Some("m1".into())));
    let s: serde_json::Value = serde_json::from_str(&state("pay", &d, &p)).unwrap();
    assert_eq!((s["step"].as_str(), s["need"].as_u64(), s["approved"].as_array().map(Vec::len)), (Some("finance"), Some(2), Some(0)));
    assert_eq!(s["steps"], serde_json::json!([{ "name": "manager", "need": 1, "auto": null }, { "name": "finance", "need": 2, "auto": "pay-check" }]));
    assert_eq!(s["passed"], serde_json::json!([{ "step": "manager", "approved": ["mia"] }]));
    // a record from before steps reads as at the first step, nothing passed
    let old: Pending = serde_json::from_str(r#"{"key":"00","value":"00","by":"pat"}"#).unwrap();
    assert_eq!((old.step, old.passed.len()), (0, 0));
    let old_def: Definition = serde_json::from_str(r#"{"need":2,"alias":"queue"}"#).unwrap();
    assert_eq!(old_def.all_steps()[0].need, 2);
}

/// [approve-steps] a vote names its message and its step, in either order; a definition's record
/// for a node before steps: every step's count added up, no steps
#[test]
fn a_vote_names_its_message_and_the_old_record() {
    assert_eq!(named(b"approve #m1 @finance"), (b"approve".to_vec(), Some("finance".into()), Some("m1".into())));
    assert_eq!(named(b"approve #m1"), (b"approve".to_vec(), None, Some("m1".into())));
    assert_eq!(named(b"approve @a @b"), (b"approve @a".to_vec(), Some("b".into()), None), "one step at most");
    assert_eq!(named(b"comment #m1 @x"), (b"comment #m1 @x".to_vec(), None, None));
    assert_eq!(named(b"approve"), (b"approve".to_vec(), None, None));
    let r = def_record(&steps_def());
    assert_eq!((r.need, r.steps.len(), r.alias.as_str()), (3, 0, ALIAS));
    // as 0.25 read a definition: need and alias, nothing else - this record parses there
    assert_eq!(serde_json::to_value(&r).unwrap(), serde_json::json!({ "need": 3, "alias": "queue" }));
    let one = Definition::parse(br#"{"need": 2}"#).unwrap();
    assert_eq!(def_record(&one), one);
}

/// [approve] The embedder's own message to a gated queue waits as a client's does - its record and
/// the state its key shows, by the name the embedder gives; one to an open queue is not put
#[tokio::test]
async fn an_embedders_message_to_a_gated_queue_waits() {
    let n = crate::queue::node_tests::node("44444444-4444-5444-8444-444444444442").await;
    let key = b"/q/cell-join.a_t/p/cccccccc-cccc-4ccc-8ccc-cccccccccccc";
    assert!(!n.is_gated("cell-join.a_t").await);
    assert_eq!(n.embed_put_gated(key, b"{}", "ytserv").await.unwrap(), false, "an open queue: nothing put");
    assert!(n.embed_put_gated(b"/x", b"{}", "ytserv").await.is_err(), "no producer's key");
    let d = Definition::parse(br#"{"need": 1}"#).unwrap();
    n.sys_write(&def_rec("cell-join.a_t"), Some(serde_json::to_string(&def_record(&d)).unwrap())).await.unwrap();
    assert!(n.is_gated("cell-join.a_t").await);
    assert_eq!(n.embed_put_gated(key, b"{\"db\":\"a_t\"}", "ytserv").await.unwrap(), true);
    let rec = msg_rec("cell-join.a_t", "cccccccc-cccc-4ccc-8ccc-cccccccccccc");
    let p: Pending = serde_json::from_str(&n.sys.get(&rec).await.expect("held")).unwrap();
    assert_eq!((p.by.as_str(), crate::sys::unhex(&p.value).unwrap()), ("ytserv", b"{\"db\":\"a_t\"}".to_vec()));
    assert!(n.kv_get(&state_key("cell-join.a_t", "cccccccc-cccc-4ccc-8ccc-cccccccccccc")).await.is_some(), "its state shown");
    let e = n.embed_put_gated(key, b"{}", "ytserv").await.unwrap_err();
    assert_eq!(e.code(), tonic::Code::AlreadyExists, "one waits already");
}

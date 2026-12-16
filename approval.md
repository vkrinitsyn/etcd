# Approvals of a queue's messages

Feature `approvals` (with `auth`: signon's accounts, and its labac for who may approve).

A queue that has an approval definition is gated. A message put to it is held - no consumer
gets it - until enough different accounts approved it. The votes are collected on a key, the
message's state, and once the count is reached the message goes into the queue for processing,
as any other message. The producer and the consumers of the queue do nothing new.

```
 producer -- put /q/pay/p/k1 --> held on the leader          /approval/pay/k1   (the state)
 ann      -- put /approval/pay/k1 = approve --> 1 of 2       {"need":2,"approved":["ann@.."],..}
 bob      -- put /approval/pay/k1 = approve --> 2 of 2  -->  into /q/pay, to its consumer
```

## The keys

| key | who | what |
|---|---|---|
| `/approval/{queue}` | `root` | the queue's definition: put `{"need": 2}` to gate the queue, delete to open it (refused while a message waits) |
| `/q/{queue}/p/{key}` | a producer, as before | a message: on a gated queue it waits |
| `/approval/{queue}/{key}` | read: anyone with read on the key | the waiting message's state, an ordinary key - get it, watch it |
| `/approval/{queue}/{key}` | put: by level | a vote: the value is the action |
| `/approval/{queue}/{key}` | delete: the producer, `root` | the waiting message withdrawn |

`/q/` and `/queue/` are the two spellings of a queue's keys, as everywhere.

## The definition

```json
{"need": 2, "alias": "queue"}
```

- `need`: how many different accounts approve before the message goes on. 1 or more.
- `alias`: the labac resource kind the queue is a resource of - `queue` unless said. In signon
  the queue is the resource of that kind whose id is the queue's name, and an ACL entry gives a
  group its level there; an entry on resource `*` gives it on every queue.

## Steps

Every step predefined, voted in order; some steps approved automatically by an rppd function -
the business logic.

```json
{"steps": [
  {"name": "manager", "need": 1},
  {"name": "finance", "need": 2, "resource": "pay-finance", "auto": "pay-check"}
]}
```

- A message waits at the first step. The approval that completes a step's count opens the next
  one, with a count of its own; the last step's releases the message into the queue.
- `name`: a plain name, once in the definition. A vote may name the step it is meant for -
  `approve @finance` - and is refused (`ETCD-E228`) when the message is at another step.
- `need`: how many different accounts approve at this step, 1 or more.
- `resource`: the labac resource the step's voters are judged on, of the definition's `alias`
  kind - the queue's name unless said. So the manager's group and the finance group each have
  their level on their own resource.
- `auto`: a queue an rppd function consumes. When the step opens - and again when a veto at it
  is lifted - the leader puts the waiting message there, on `/q/{auto}/p/<hex of queue/key/step>`:

  ```json
  {"queue": "pay", "key": "k1", "step": "finance", "by": "pat@example.com", "value": "pay 100",
   "id": "6f1c..", "vote_key": "/approval/pay/k1", "approve": "approve @finance #6f1c.."}
  ```

  The function checks its conditions (an amount under a limit, a known sender). When they hold it
  puts `approve` (the `approve` field's value) on `vote_key` as its own account, which needs
  approve (4) on the step's resource; when they do not, it does nothing and the step is the
  people's to vote. People with the level may approve an auto step as well.
- A vote may name its message too, `#<id>` (the `id` a waiting message gets when it is put): a
  late answer for a message already gone does not count on a later one put on the same key
  (`ETCD-E230`). The function's `approve` field names both.
- An auto queue's messages are the server's: a client's put of one is refused, `root`'s too, so
  no call reaches the function that no step made. An auto queue is not gated, and serves the
  steps of one queue.
- A definition changes only while no message of the queue waits (`ETCD-E225`), as it is deleted.
- One account may approve at more than one step of a message, when its level is on each step's
  resource: labac alone decides who votes at a step. Where steps need different people, each
  step's resource is a department's - its id an attribute in labac - and a person has a level in
  their own department only. A service account (an auto step's function) may hold every
  department's id: it acts as its code says.
- `{"need": 2}` is one step, as before; a definition has `need` or `steps`, not both. 32 steps
  at most. The auto queue is neither the queue itself nor one of the server's own.
- A veto blocks the message at the step it is at and drops that step's approvals; the steps
  passed stay passed. An override lifts it, and that step is voted again.

The state shows the step and the ones passed:

```json
{"queue": "pay", "need": 2, "step": "finance", "approved": [],
 "steps": [{"name": "manager", "need": 1, "auto": null}, {"name": "finance", "need": 2, "auto": "pay-check"}],
 "passed": [{"step": "manager", "approved": ["ann@example.com"]}], ...}
```

An rppd function on the auto queue (its `schema_table` the queue, `/q/pay-check`), in CPython.
A vote is an account's, and the `ETCD` rppd binds is not signed in: the function signs in as its
own account, its password from the cluster's secret store:

```python
import json, etcd3
m = json.loads(VALUE.decode() if isinstance(VALUE, bytes) else VALUE)
if float(m["value"].split()[-1]) <= 500:          # the business logic: its conditions
    c = etcd3.client("localhost", 2379, user="pay-check@example.com", password=SECRET.get("pay_check_password"))
    c.put(m["vote_key"], m["approve"])
```

## Who may what

By signon's approval scale: a level gives its action and every one below it.

| level | action | a vote's value | what it does |
|---|---|---|---|
| 1 | view | | (reading the state is the key's read permission) |
| 2 | comment | `comment <text>` | kept on the state |
| 3 | recommend | `recommend` | kept on the state, counts for nothing |
| 4 | approve | `approve` | counts once an account; the one that completes the count releases the message |
| 5 | veto | `veto` | blocks every approval and drops the ones collected |
| 6 | override | `override` | lifts a veto: the voting starts again |

- An approval is not taken back: there is no vote that disapproves. To approve is not to veto,
  and to veto is not to override.
- The account is the token's, so authentication is on. Its groups are the ones of its labac
  subject - made when it signs in through an identity provider - and its signon roles: an
  account that only ever signed in to etcd is judged by its roles.
- A vote needs no key permission: labac decides it. Putting a message needs write on the queue's
  producer key, as on any queue.

In signon, for the queue `pay` and the role `approvers`:

```rust
labac::put_resource(&pool, &Resource { kind: "queue".into(), id: "pay".into(), ..Default::default() }).await?;
labac::add_entry(&pool, &Entry { kind: "queue".into(), resource: "pay".into(), group: "approvers".into(), level: 4,
    ..Default::default() }).await?;
```

## The state

```json
{"queue": "pay", "need": 2, "by": "pat@example.com", "approved": ["ann@example.com"],
 "recommended": [], "comments": [{"by": "rae@example.com", "text": "matches the order"}],
 "vetoed_by": null, "value": "pay 100"}
```

It is deleted when the message goes into the queue, and when it is withdrawn.

## What to know

- **One node decides**, the leader, as for leases and locks: a put on another node is sent on
  to it with the account's token. A definition and a waiting message with its votes are kept as
  the leader's records - on a majority of the nodes, or in the embedder's store - so a change
  of leader loses none of them.
- **At least once.** The message goes into the queue first and its record after: a leader lost
  between the two leaves the message waiting with its count complete, and its next approval
  releases it again. A consumer's work is safe to run twice, as for any queue.
- **No way around the count**: a transaction that touches these keys or a gated queue, a put on
  another key of a gated queue, and a range delete over `/approval/` are refused - for `root`
  too. The queues of the server's own (`etcds-seq`) are gated by nobody.
- A message key waits once: a second put of the same key is refused until the first went on or
  was withdrawn. There is no limit on how many messages wait.
- **An auto step's message is put after the vote's record.** A leader lost between the two leaves
  the step to the people who vote on it; a veto lifted asks the function again.
- **A node before 0.26.0** reads a definition with steps as one step whose count is every step's
  count added up: the queue stays gated there, by the larger count, never open. Steps themselves
  need every node on 0.26.0.

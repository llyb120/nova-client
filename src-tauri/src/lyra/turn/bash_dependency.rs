//! Scheduling metadata and completed job bindings for explicit native shell
//! dependencies. Private handles never enter prompts, rollouts or a future batch.
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
};

type Steer = Arc<Mutex<VecDeque<Value>>>;
const STALE: &str = "用户在前置命令执行期间补充了要求；本项未执行，请根据新要求决定。";

#[derive(Clone, Copy, Default)]
struct Node {
    hold: bool,
    handle: bool,
    follows: bool,
}

// The handle is allocated from the real shell-job sequence, but the completed
// receipt is private to this batch. It is never advertised as a running job.
#[derive(Clone)]
pub(super) struct CompletedJob {
    id: u64,
    session: String,
    receipt: Arc<Value>,
}

// The authorized poll's effective source. A terminal from the real registry
// gets that exact job id; an already verified private terminal keeps its
// original immutable receipt throughout the whole dependency graph.
pub(super) enum PollOrigin {
    Registry(u64),
    Completed(CompletedJob),
}

impl PollOrigin {
    pub(super) fn registry_id(&self) -> Option<u64> {
        match self {
            Self::Registry(id) => Some(*id),
            Self::Completed(_) => None,
        }
    }

    pub(super) fn terminal(&self) -> Option<CompletedJob> {
        match self {
            Self::Completed(job) => Some(job.clone()),
            Self::Registry(_) => None,
        }
    }
}

struct JobLedger {
    // A source appears only after its actual native receipt has settled.
    sources: Vec<Option<u64>>,
    terminals: HashMap<u64, CompletedJob>,
}

// An optional, private proof slot for the sole terminal contract in this
// batch. It is never part of a canonical receipt, model prompt or job ledger.
type TerminalProof = Arc<Mutex<Option<crate::lyra::tools::ToolOutcome>>>;

struct TerminalContract {
    index: usize,
    active: AtomicBool,
    proof: TerminalProof,
}

pub(super) struct Plan {
    nodes: Vec<Node>,
    ledger: Mutex<JobLedger>,
    terminal_proof: Option<TerminalContract>,
    peer: Vec<Arc<super::multiline::PeerYield>>,
}

fn handle_source(value: &Value) -> Option<usize> {
    value.as_str().and_then(super::parse_step_ref_expr)
        .and_then(|(index, path)| super::json_path_segments(path).eq(["jobId"]).then_some(index))
}

fn references_handle(args: &Value, producer: usize) -> bool {
    handle_source(&args["job_id"]) == Some(producer)
        || args["_bind"].as_object().is_some_and(|map| map.iter().any(|(key, value)|
            super::json_path_segments(key).eq(["job_id"]) && handle_source(value) == Some(producer)))
}

// A poll that consumes this producer's actual handle must first see its receipt.
// Other explicit predecessors of the same poll are ordinary completion dependencies.
pub(super) fn effective_handle_source(consumer: &str, args: &Value) -> Option<usize> {
    if consumer != "bash_poll" {
        return None;
    }
    // _bind writes after interpolation, in map order. Use the runtime's path
    // semantics for both the written field and the referenced receipt field.
    let target = args["_bind"]
        .as_object()
        .and_then(|m| m.iter().rev().find(|(key, _)| super::json_path_segments(key).eq(["job_id"])))
        .map(|(_, value)| value)
        .unwrap_or(&args["job_id"]);
    // A numeric ID refers to a previously available job, not to an as-yet unassigned
    // handle in this batch. Its presence must not weaken an explicit predecessor.
    handle_source(target)
}

pub(super) fn may_consume_handle(consumer: &str, args: &Value, producer: usize) -> bool {
    effective_handle_source(consumer, args) == Some(producer)
}

pub(super) fn satisfied(receipt: Option<&Value>, consumer: &str, effective: &Value) -> bool {
    let Some(details) = receipt.and_then(|r| r.get("details")) else {
        return false;
    };
    if let Some(job) = details.get("jobId") {
        // Use host metadata, not a guessed job ID, stdout JSON or an unrelated completed job.
        return consumer == "bash_poll"
            && job
                .as_u64()
                .is_some_and(|id| id != 0 && effective["job_id"].as_u64() == Some(id));
    }
    details["exitCode"].as_i64() == Some(0)
}

pub(super) fn completion_satisfied(receipt: Option<&Value>) -> bool {
    receipt.and_then(|r| r.get("details")).is_some_and(|details|
        details["jobId"].is_null() && details["exitCode"].as_i64() == Some(0))
}

impl Plan {
    pub(super) fn new(
        calls: &[(String, String, Value)],
        deps: &[Result<Vec<usize>, String>],
        tools: &[super::Tool],
    ) -> Self {
        let mut nodes = vec![Node::default(); calls.len()];
        for (i, ds) in deps.iter().enumerate() {
            let Ok(ds) = ds else { continue };
            if ds.is_empty() || !tools.iter().any(|t| t.name == calls[i].1) {
                continue;
            }
            for &d in ds {
                let shell = matches!(calls[d].1.as_str(), "bash" | "bash_poll");
                let follows = shell || nodes[d].follows;
                nodes[i].follows |= follows;
                // Poll consumes a handle, not the eventual output of that handle.
                // Preserve every evaluated binding (even an overwritten one).
                if calls[i].1 == "bash_poll" && shell && references_handle(&calls[i].2, d) {
                    nodes[d].handle = true;
                }
                if may_consume_handle(&calls[i].1, &calls[i].2, d) {
                    continue;
                }
                if (calls[d].1 == "bash" && calls[d].2["detach"] != true)
                    || calls[d].1 == "bash_poll" {
                    nodes[d].hold = true;
                }
            }
        }
        // A completion dependency on a poll is a completion dependency on its
        // actual producer. Walk the finite, earlier-index DAG backward once,
        // not by a fixed number of hops. A pure handle/status chain never
        // adds a wait; an explicitly detached producer keeps its semantics.
        for i in (0..calls.len()).rev() {
            if !nodes[i].hold || calls[i].1 != "bash_poll" || !tools.iter().any(|tool| tool.name == calls[i].1) { continue; }
            let Ok(ds) = &deps[i] else { continue; };
            for &d in ds {
                if may_consume_handle(&calls[i].1, &calls[i].2, d)
                    && ((calls[d].1 == "bash" && calls[d].2["detach"] != true)
                        || calls[d].1 == "bash_poll") {
                    nodes[d].hold = true;
                }
            }
        }
        Self { nodes, ledger: Mutex::new(JobLedger {
            sources: vec![None; calls.len()],
            terminals: HashMap::new(),
        }), terminal_proof: None, peer: (0..calls.len()).map(|_| Arc::new(super::multiline::PeerYield::default())).collect() }
    }

    // Resource order is not a fabricated success edge. Retain real child
    // terminal ownership for known repeated-command order unless steered.
    pub(super) fn hold_for_resource_order(&mut self,index:usize){self.nodes[index].hold=true;}

    pub(super) fn enable_peer_yield(&self,index:usize){if !self.node(index).hold{self.peer[index].enable();}}
    pub(super) fn observe_peer(&self,index:usize){if !self.node(index).hold{self.peer[index].observe();}}

    pub(super) fn hold_terminal_contract(&mut self) {
        debug_assert_eq!(self.nodes.len(), 1);
        self.prepare_terminal_contract(0);
        self.activate_terminal_contract(0);
    }

    // For a closed read batch, the declaration alone is not sufficient:
    // arm the existing wait/stale policy only once every real read settles.
    pub(super) fn prepare_terminal_contract(&mut self, index: usize) {
        debug_assert!(index < self.nodes.len() && self.terminal_proof.is_none());
        self.terminal_proof = Some(TerminalContract {
            index, active: AtomicBool::new(false),
            proof: Arc::new(Mutex::new(None)),
        });
    }

    pub(super) fn activate_terminal_contract(&self, index: usize) {
        if let Some(slot) = self.terminal_proof.as_ref().filter(|s| s.index == index) {
            slot.active.store(true, Ordering::SeqCst);
        }
    }

    fn active_terminal(&self, index: usize) -> Option<&TerminalContract> {
        self.terminal_proof.as_ref().filter(|slot|
            slot.index == index && slot.active.load(Ordering::SeqCst))
    }

    fn node(&self, index: usize) -> Node {
        let mut node = self.nodes[index];
        if self.active_terminal(index).is_some() {
            node.hold = true;
            node.follows = true;
        }
        node
    }

    // None: legacy scheduling (including prepared but not activated);
    // Some(None): held, but no authentic terminal proof.
    pub(super) fn take_terminal_proof(&self) -> Option<Option<crate::lyra::tools::ToolOutcome>> {
        self.terminal_proof.as_ref().filter(|slot| slot.active.load(Ordering::SeqCst))
            .map(|slot| slot.proof.lock().unwrap().take())
    }

    // Record the already-drained, authoritative native receipt; no extra
    // process, watchdog, public job record or synthetic completion is created.
    pub(super) fn remember(&self, i: usize, session: &str, receipt: &Value, origin: Option<PollOrigin>) {
        let name = receipt["toolName"].as_str();
        let Some(is_error) = receipt["isError"].as_bool() else { return; };
        let details = &receipt["details"];
        let mut ledger = self.ledger.lock().unwrap();

        if let Some(id) = details["jobId"].as_u64().filter(|id| *id > 0) {
            // Only the actual live native receipt can establish this alias.
            let authentic = match (&origin, name) {
                (None, Some("bash")) => true,
                (Some(PollOrigin::Registry(polled)), Some("bash_poll")) => *polled == id,
                _ => false,
            };
            if authentic && !is_error { ledger.sources[i] = Some(id); }
            return;
        }
        let Some(code) = details["exitCode"].as_i64() else { return; };
        if is_error != (code != 0) { return; }
        let recorded = |id| CompletedJob { id, session: session.to_owned(), receipt: Arc::new(receipt.clone()) };
        let job = match (name, origin) {
            (Some("bash"), None) if code == 0 && self.nodes[i].handle =>
                recorded(crate::lyra::tools::next_bash_job_id()),
            // Every authenticated native registry terminal may complete an
            // earlier public numeric status alias, not just symbolic consumers.
            (Some("bash_poll"), Some(PollOrigin::Registry(id))) if id > 0 => recorded(id),
            (Some("bash_poll"), Some(PollOrigin::Completed(job))) if job.session == session => job,
            _ => return,
        };
        ledger.sources[i] = Some(job.id);
        // One real source per job, even if several previously running aliases
        // later observe its terminal state. Retain failures as failures too.
        ledger.terminals.entry(job.id).or_insert(job);
    }

    // Only a declared same-batch poll receives the authoritative handle of
    // its predecessor; any untrusted stdout value is separate from that host
    // metadata. Ordinary messages and future batches acquire no new field.
    pub(super) fn bindings(&self, name: &str, args: &Value, deps: &Result<Vec<usize>, String>) -> Vec<(usize, u64)> {
        if name != "bash_poll" { return Vec::new(); }
        let Ok(deps) = deps else { return Vec::new(); };
        let ledger = self.ledger.lock().unwrap();
        deps.iter().filter_map(|&d| {
            if !references_handle(args, d) { return None; }
            ledger.sources[d].map(|id| (d, id))
        }).collect()
    }

    // Authoritative current terminal receipts of *declared* same-job
    // predecessors, not a reinterpretation of an older running snapshot.
    pub(super) fn terminal_receipts(&self, deps: &Result<Vec<usize>, String>) -> Vec<(usize, Arc<Value>)> {
        let Ok(deps)=deps else { return Vec::new(); };
        let ledger=self.ledger.lock().unwrap();
        deps.iter().filter_map(|&i| {
            let job=ledger.terminals.get(&ledger.sources[i]?)?;
            Some((i, job.receipt.clone()))
        }).collect()
    }

    pub(super) fn terminal_poll(&self, name: &str, args: &Value, deps: &Result<Vec<usize>, String>, effective: &Value) -> Option<CompletedJob> {
        let id = effective["job_id"].as_u64()?;
        let source = effective_handle_source(name, args)?;
        let deps = deps.as_ref().ok()?;
        let ledger = self.ledger.lock().unwrap();
        if !deps.contains(&source) || ledger.sources.get(source).copied().flatten() != Some(id) {
            return None;
        }
        ledger.terminals.get(&id).cloned()
    }

    pub(super) fn poll_origin(&self, name: &str, args: &Value, deps: &Result<Vec<usize>, String>, effective: &Value) -> Option<PollOrigin> {
        if name != "bash_poll" { return None; }
        let id = effective["job_id"].as_u64().filter(|id| *id > 0)?;
        Some(self.terminal_poll(name, args, deps, effective).map(PollOrigin::Completed).unwrap_or(PollOrigin::Registry(id)))
    }

    pub(super) fn stale(&self, i: usize, steer: &Steer) -> Option<&'static str> {
        (self.node(i).follows && !steer.lock().unwrap().is_empty()).then_some(STALE)
    }

    pub(super) async fn scope<F: Future>(&self, i: usize, steer: &Steer, terminal: Option<CompletedJob>, run: F) -> F::Output {
        let node = self.node(i);
        let peer = (!node.hold && self.peer[i].enabled()).then(|| self.peer[i].clone());
        if node.hold || node.follows || terminal.is_some() || peer.is_some() {
            // Keep the original single task-local future. Nesting another
            // TaskLocalFuture around the large native dispatcher multiplies
            // its debug stack state (and can overflow native worker stacks).
            // Peer-only nodes carry no held dependency or terminal proof.
            let proof = self.active_terminal(i).map(|slot| slot.proof.clone());
            CURRENT.scope((node, steer.clone(), terminal, proof, peer), run).await
        } else {
            run.await
        }
    }
}

tokio::task_local! {
    static CURRENT: (Node, Steer, Option<CompletedJob>, Option<TerminalProof>, Option<Arc<super::multiline::PeerYield>>);
}

pub(in crate::lyra) async fn wait_for_peer_yield(started: tokio::time::Instant) {
    let peer = CURRENT.try_with(|(_, _, _, _, peer)| peer.clone()).ok().flatten();
    if let Some(peer) = peer {
        peer.wait(started).await;
    } else {
        std::future::pending::<()>().await;
    }
}

pub(in crate::lyra) fn await_exit() -> bool {
    CURRENT.try_with(|(n, _, _, _, _)| n.hold).unwrap_or(false)
}

pub(in crate::lyra) fn yield_for_steer() -> bool {
    CURRENT
        .try_with(|(n, q, _, _, _)| n.hold && !q.lock().unwrap().is_empty())
        .unwrap_or(false)
}

pub(super) fn stale_after_permission() -> Option<&'static str> {
    CURRENT
        .try_with(|(n, q, _, _, _)| n.follows && !q.lock().unwrap().is_empty())
        .unwrap_or(false)
        .then_some(STALE)
}

pub(in crate::lyra) fn terminal_contract() -> bool {
    CURRENT.try_with(|(_, _, _, proof, _)| proof.is_some()).unwrap_or(false)
}

// Only the authorized native execute/govern path can publish the actual
// bounded, drained output after it has safely preserved its normal receipt.
pub(in crate::lyra) fn record_terminal_proof(outcome: crate::lyra::tools::ToolOutcome) {
    let _ = CURRENT.try_with(|(_, _, _, proof, _)| {
        if let Some(slot) = proof { *slot.lock().unwrap() = Some(outcome); }
    });
}

// Invoked only inside the authorized native bash_poll tool entrypoint.
pub(in crate::lyra) fn completed_poll(session: &str, id: u64) -> Option<crate::lyra::tools::ToolOutcome> {
    CURRENT.try_with(|(_, _, terminal, _, _)| {
        let job = terminal.as_ref()?;
        if job.id != id || job.session != session { return None; }
        Some(crate::lyra::tools::ToolOutcome {
            content: job.receipt["content"].as_array()?.clone(),
            details: job.receipt.get("details").cloned(),
            is_error: job.receipt["isError"].as_bool()?,
        })
    }).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyra::turn::{resolve_chained_call, tool_dependencies, ChainedCallGate};
    use serde_json::json;
    use std::sync::atomic::AtomicBool;

    #[tokio::test]
    async fn hold_is_scoped_to_declared_producer_and_steering_invalidates_its_branch_only() {
        let raw = [
            ("bash", json!({"command":"check"})),
            ("read", json!({"path":"independent"})),
            ("write", json!({"_after":[1]})),
            ("read", json!({"_after":[3]})),
        ];
        let calls: Vec<_> = raw
            .into_iter()
            .enumerate()
            .map(|(i, (n, a))| (i.to_string(), n.to_string(), a))
            .collect();
        let deps: Vec<_> = calls
            .iter()
            .enumerate()
            .map(|(i, c)| tool_dependencies(&c.2, i))
            .collect();
        let tools = crate::lyra::tools::tool_set(false, false, false);
        let plan = Plan::new(&calls, &deps, &tools);
        let q = Steer::default();
        let (a, b) = tokio::join!(
            plan.scope(0, &q, None, async {
                tokio::task::yield_now().await;
                await_exit()
            }),
            plan.scope(1, &q, None, async {
                tokio::task::yield_now().await;
                await_exit()
            })
        );
        assert!(a && !b);
        q.lock()
            .unwrap()
            .push_back(json!({"content":"new instruction"}));
        assert!(plan.stale(1, &q).is_none());
        assert!(plan.stale(2, &q).is_some() && plan.stale(3, &q).is_some());
        assert!(plan.scope(0, &q, None, async { yield_for_steer() }).await);
        assert!(
            plan.scope(2, &q, None, async { stale_after_permission().is_some() })
                .await
        );
        assert!(!await_exit() && !yield_for_steer() && stale_after_permission().is_none());
    }

    #[test]
    fn only_the_same_running_job_can_supply_a_poll_handle() {
        let job = json!({"details":{"jobId":8,"running":true}});
        assert!(satisfied(Some(&job), "bash_poll", &json!({"job_id":8})));
        assert!(!satisfied(Some(&job), "bash_poll", &json!({"job_id":7})));
        assert!(!satisfied(Some(&job), "write", &json!({"job_id":8})));
        assert!(!satisfied(None, "bash_poll", &json!({"job_id":8})));
        assert!(!may_consume_handle(
            "bash_poll",
            &json!({"job_id":8,"_after":[1]}),
            0
        ));
        assert!(may_consume_handle(
            "bash_poll",
            &json!({"_bind":{"job_id":"$2.jobId"}}),
            1
        ));
        assert!(!may_consume_handle(
            "bash_poll",
            &json!({"job_id":"$2.jobId"}),
            0
        ));
    }

    #[test]
    fn poll_handle_uses_the_same_binding_paths_and_application_order_as_execution() {
        let results = [Some(json!({"details":{"jobId":11}})), Some(json!({"details":{"jobId":22}}))];
        for args in [
            json!({"job_id":"${1//.jobId/}"}),
            json!({"job_id":77,"_bind":{"/job_id":"$1.jobId"}}),
            json!({"_bind":{" .job_id// ":"$2//jobId"}}),
            json!({"job_id":"$2.jobId","_bind":{"/job_id":"$1.jobId","job_id.":"$2.jobId"}}),
            json!({"job_id":"$1.jobId","_bind":{"job_id.":"$2.jobId","/job_id":"$1.jobId"}}),
        ] {
            let resolved = super::super::interpolate_step_bindings(&args, &results, 2).unwrap();
            for (idx, id) in [(0, 11), (1, 22)] {
                assert_eq!(may_consume_handle("bash_poll", &args, idx), resolved["job_id"] == id, "{args}");
            }
        }
    }

    #[tokio::test]
    async fn completed_handles_are_private_to_the_declared_polls_and_do_not_replay() {
        use crate::lyra::turn::{interpolate_step_bindings_with_completed, resolve_chained_call_with_completed};
        let raw = [
            ("bash", json!({"command":"check"})),
            ("bash_poll", json!({"_after":[1],"_bind":{"/job_id":"$1//jobId"}})),
            ("write", json!({"_after":[1]})),
            ("bash_poll", json!({"_after":[1],"job_id":"$1.jobId"})),
        ];
        let calls: Vec<_> = raw.into_iter().enumerate()
            .map(|(i,(n,a))| (i.to_string(),n.to_string(),a)).collect();
        let deps: Vec<_> = calls.iter().enumerate().map(|(i,c)| tool_dependencies(&c.2,i)).collect();
        let tools = crate::lyra::tools::tool_set(false, false, false);
        let plan = Plan::new(&calls,&deps,&tools);
        let q = Steer::default();
        let receipt = json!({"toolName":"bash","isError":false,"content":[{"type":"text","text":"{\"jobId\":999}"}],
            "details":{"exitCode":0,"executionStartedAt":12,"executionEndedAt":25}});
        let mut results = vec![Some(receipt.clone()),None,None,None];
        plan.remember(0,"session-a",&receipt,None);
        let binds = plan.bindings("bash_poll",&calls[1].2,&deps[1]);
        assert_eq!(binds.len(),1);
        let id = binds[0].1;
        assert!(id>0);
        let effective = interpolate_step_bindings_with_completed(&calls[1].2,&results,1,false,&binds).unwrap();
        assert_eq!(effective["job_id"],id);
        assert_eq!(results[0].as_ref().unwrap(),&receipt);
        assert!(receipt["details"]["jobId"].is_null());
        for i in [1,3] {
            let binds=plan.bindings("bash_poll",&calls[i].2,&deps[i]);
            // Both explicit polls read the same actual terminal receipt.
            let effective=interpolate_step_bindings_with_completed(&calls[i].2,&results,i,false,&binds).unwrap();
            let terminal=plan.terminal_poll("bash_poll",&calls[i].2,&deps[i],&effective);
            assert!(terminal.is_some());
            let outcome=plan.scope(i,&q,terminal,async {
                assert!(completed_poll("session-b",id).is_none() && completed_poll("session-a",id+1).is_none());
                completed_poll("session-a",id).unwrap()
            }).await;
            assert!(!outcome.is_error);
            assert_eq!(outcome.details,Some(receipt["details"].clone()));
            assert_eq!(outcome.content,receipt["content"].as_array().unwrap().clone());
        }
        assert!(completed_poll("session-a",id).is_none());
        assert!(plan.terminal_poll("bash_poll",&json!({"job_id":id}),&deps[1],&json!({"job_id":id})).is_none());
        assert!(plan.terminal_poll("bash_poll",&calls[1].2,&Ok(vec![]),&json!({"job_id":id})).is_none());
        assert!(Plan::new(&calls,&deps,&tools).bindings("bash_poll",&calls[1].2,&deps[1]).is_empty());
        assert!(matches!(resolve_chained_call_with_completed(1,&calls,&deps,&results,&AtomicBool::new(false),false,&[]),ChainedCallGate::HardBlocked(_)),
            "a completed producer's stdout must not invent a job handle");
        results[0]=Some(json!({"toolName":"bash","isError":true,"details":{"exitCode":7}}));
        let failed=Plan::new(&calls,&deps,&tools);
        failed.remember(0,"session-a",results[0].as_ref().unwrap(),None);
        assert!(failed.bindings("bash_poll",&calls[1].2,&deps[1]).is_empty());
    }

    #[tokio::test]
    async fn terminal_provenance_and_completion_follow_the_entire_explicit_graph() {
        use crate::lyra::turn::{interpolate_step_bindings_with_completed, resolve_chained_call_with_completed};
        let tools=crate::lyra::tools::tool_set(false, false, false);
        // A native producer, or a real numeric poll of a previously available
        // job, can be the origin; every hop inherits the same immutable source.
        for registry in [false,true] {
            let n=16;
            let mut calls=vec![("0".into(),if registry{"bash_poll".into()}else{"bash".into()},
                if registry{json!({"job_id":41})}else{json!({"command":"check"})})];
            for i in 1..=n {
                calls.push((i.to_string(),"bash_poll".into(),json!({"_after":[i],"_bind":{"/job_id":format!("${{{i}//.jobId/}}")}})));
            }
            calls.push(("effect".into(),"write".into(),json!({"_after":[n+1]})));
            let deps: Vec<_>=calls.iter().enumerate().map(|(i,c)|tool_dependencies(&c.2,i)).collect();
            let plan=Plan::new(&calls,&deps,&tools);
            let status_only=Plan::new(&calls[..n+1],&deps[..n+1],&tools);
            assert!(plan.nodes[0].hold && !status_only.nodes[0].hold);
            if !registry {
                let mut detached=calls.clone();detached[0].2["detach"]=json!(true);
                assert!(!Plan::new(&detached,&deps,&tools).nodes[0].hold);
            }
            let receipt=json!({"toolName":calls[0].1,"isError":false,"details":{"exitCode":0,"executionStartedAt":1,"executionEndedAt":12},
                "content":[{"type":"text","text":"{\"jobId\":999999}"}]});
            plan.remember(0,"s",&receipt,registry.then_some(PollOrigin::Registry(41)));
            let source=plan.ledger.lock().unwrap().terminals.values().next().cloned().unwrap();
            if registry {assert_eq!(source.id,41);}
            let mut results=vec![None;calls.len()]; results[0]=Some(receipt.clone());
            let q=Steer::default();
            let stop=AtomicBool::new(false);
            for i in 1..=n {
                let binds=plan.bindings("bash_poll",&calls[i].2,&deps[i]);
                assert_eq!(binds,vec![(i-1,source.id)]);
                let args=interpolate_step_bindings_with_completed(&calls[i].2,&results,i,false,&binds).unwrap();
                assert!(matches!(resolve_chained_call_with_completed(i,&calls,&deps,&results,&stop,false,&binds),ChainedCallGate::Ready(_)));
                let origin=plan.poll_origin("bash_poll",&calls[i].2,&deps[i],&args);
                let terminal=origin.as_ref().and_then(PollOrigin::terminal);
                let out=plan.scope(i,&q,terminal,async {
                    assert!(completed_poll("another-session",source.id).is_none());
                    completed_poll("s",source.id).unwrap()
                }).await;
                let polled=json!({"toolName":"bash_poll","isError":out.is_error,"content":out.content,"details":out.details});
                assert!(polled["details"]["jobId"].is_null());
                assert_eq!(polled["details"],receipt["details"]);
                plan.remember(i,"s",&polled,origin);
                if i<n {
                    let ledger=plan.ledger.lock().unwrap();
                    assert_eq!(ledger.sources[i],Some(source.id));
                    let inherited=ledger.terminals.get(&source.id).unwrap();
                    assert_eq!(inherited.id,source.id);
                    assert!(Arc::ptr_eq(&inherited.receipt,&source.receipt));
                }
                results[i]=Some(polled);
            }
            assert!(matches!(resolve_chained_call_with_completed(n+1,&calls,&deps,&results,&stop,false,&[]),ChainedCallGate::Ready(_)));
            assert!(completed_poll("s",source.id).is_none());
            // No declared predecessor -> no private access and no trusting
            // the printed number in a shell's actual terminal output.
            let unlinked=vec![calls[0].clone(), ("unlinked".into(),"bash_poll".into(),json!({"job_id":"$1.jobId"}))];
            assert!(matches!(resolve_chained_call_with_completed(1,&unlinked,&[Ok(vec![]),Ok(vec![])],&results[..2],&stop,false,&[]),
                ChainedCallGate::HardBlocked(_)));
        }
    }

    #[tokio::test]
    async fn terminal_state_is_shared_by_all_authentic_aliases_but_not_numeric_guesses() {
        let raw=[
            ("bash",json!({"detach":true})),
            ("bash_poll",json!({"_after":[1],"job_id":"$1.jobId"})),
            ("bash",json!({})),
            ("bash_poll",json!({"_after":[1,3],"job_id":"$1.jobId"})),
            ("bash_poll",json!({"_after":[2,3],"job_id":"$2.jobId"})),
            ("bash_poll",json!({"_after":[3],"job_id":17})),
            ("write",json!({"_after":[1,4],"content":"exit=${1.exitCode}","_when":{"from":1,"exitCode":0}})),
            ("write",json!({"_after":[1],"content":"ordinary proof"})),
        ];
        let calls:Vec<_>=raw.into_iter().enumerate().map(|(i,(n,a))|(i.to_string(),n.to_string(),a)).collect();
        let deps:Vec<_>=calls.iter().enumerate().map(|(i,c)|tool_dependencies(&c.2,i)).collect();
        let tools=crate::lyra::tools::tool_set(false,false,false);
        for code in [0,7] {
            let plan=Plan::new(&calls,&deps,&tools);
            let q=Steer::default();
            let running=json!({"details":{"jobId":17,"running":true},"isError":false});
            let mut real=running.clone(); real["toolName"]=json!("bash");
            plan.remember(0,"s",&real,None);
            real["toolName"]=json!("bash_poll");
            plan.remember(1,"s",&real,Some(PollOrigin::Registry(17)));
            let effective=json!({"job_id":17});
            assert!(plan.terminal_poll("bash_poll",&calls[4].2,&deps[4],&effective).is_none());
            let terminal=json!({"toolName":"bash_poll","isError":code!=0,"details":{"exitCode":code,"executionStartedAt":1,"executionEndedAt":2},
                "content":[{"type":"text","text":"{\"exitCode\":999,\"jobId\":444}"}]});
            plan.remember(3,"s",&terminal,Some(PollOrigin::Registry(17)));
            assert_eq!(plan.bindings("bash_poll",&calls[4].2,&deps[4]),vec![(1,17)]);
            let found=plan.terminal_poll("bash_poll",&calls[4].2,&deps[4],&effective).unwrap();
            assert!(plan.terminal_poll("bash_poll",&calls[5].2,&deps[5],&effective).is_none());
            let actual=plan.scope(4,&q,Some(found),async {
                assert!(completed_poll("unrelated",17).is_none());
                completed_poll("s",17).unwrap()
            }).await;
            assert_eq!(actual.details,Some(terminal["details"].clone()));
            assert_eq!(actual.is_error,code!=0);
            assert!(completed_poll("s",17).is_none());
            use crate::lyra::turn::resolve_chained_call_with_evidence;
            let mut initial=running.clone();initial["toolName"]=json!("bash");
            let results=vec![Some(initial.clone()),Some(real.clone()),Some(json!({"isError":false,"details":{"exitCode":0}})),
                Some(terminal.clone()),None,None,None,None];
            let confirmed=plan.terminal_receipts(&deps[6]);
            let result=resolve_chained_call_with_evidence(6,&calls,&deps,&results,&AtomicBool::new(false),true,&[],&confirmed);
            if code==0 {
                let ChainedCallGate::Ready(args)=result else {panic!("old running snapshot misblocked true terminal")};
                assert_eq!(args["content"],"exit=0");
                assert!(matches!(resolve_chained_call_with_evidence(7,&calls,&deps,&results,&AtomicBool::new(false),false,&[],&plan.terminal_receipts(&deps[7])),ChainedCallGate::Ready(_)));
            } else {
                assert!(!matches!(result,ChainedCallGate::Ready(_)));
                assert!(!matches!(resolve_chained_call_with_evidence(7,&calls,&deps,&results,&AtomicBool::new(false),false,&[],&plan.terminal_receipts(&deps[7])),ChainedCallGate::Ready(_)));
            }
            // A different Plan or the old snapshot by itself cannot prove exit.
            assert!(!matches!(resolve_chained_call_with_evidence(7,&calls,&deps,&results,&AtomicBool::new(false),false,&[],&[]),ChainedCallGate::Ready(_)));
            assert_eq!(results[0],Some(initial));
        }
    }

    #[test]
    fn numeric_status_can_query_the_same_real_public_job_but_not_release_effects() {
        let raw = [
            ("bash_poll", json!({"job_id":17})),
            ("bash_poll", json!({"job_id":17,"_after":[1]})),
            ("write", json!({"_after":[1]})),
            ("bash_poll", json!({"job_id":18,"_after":[1]})),
        ];
        let calls: Vec<_> = raw.into_iter().enumerate().map(|(i,(n,a))|(i.to_string(),n.to_string(),a)).collect();
        let deps: Vec<_> = calls.iter().enumerate().map(|(i,c)|tool_dependencies(&c.2,i)).collect();
        let results = [Some(json!({"toolName":"bash_poll","isError":false,"details":{"jobId":17,"running":true}})),None,None,None];
        let stop=AtomicBool::new(false);
        assert!(matches!(resolve_chained_call(1,&calls,&deps,&results,&stop),ChainedCallGate::Ready(_)));
        assert!(matches!(resolve_chained_call(2,&calls,&deps,&results,&stop),ChainedCallGate::HardBlocked(_)));
        assert!(matches!(resolve_chained_call(3,&calls,&deps,&results,&stop),ChainedCallGate::HardBlocked(_)));
    }

    #[test]
    fn public_numeric_terminal_proves_earlier_status_alias_for_ordinary_dependencies() {
        use crate::lyra::turn::resolve_chained_call_with_evidence;
        let raw = [
            ("bash_poll", json!({"job_id":17})),
            ("bash", json!({"command":"narrow independent check"})),
            ("bash_poll", json!({"job_id":17,"_after":[1,2]})),
            ("write", json!({"_after":[1,3]})),
            ("write", json!({"_after":[1]})),
        ];
        let calls:Vec<_>=raw.into_iter().enumerate().map(|(i,(n,a))|(i.to_string(),n.to_string(),a)).collect();
        let deps:Vec<_>=calls.iter().enumerate().map(|(i,c)|tool_dependencies(&c.2,i)).collect();
        let tools=crate::lyra::tools::tool_set(false,false,false);
        for code in [0,7] {
            let plan=Plan::new(&calls,&deps,&tools);
            assert!(plan.nodes.iter().all(|n| !n.handle));
            let running=json!({"toolName":"bash_poll","isError":false,"details":{"jobId":17,"running":true}});
            let short=json!({"toolName":"bash","isError":false,"details":{"exitCode":0}});
            let terminal=json!({"toolName":"bash_poll","isError":code!=0,"details":{"exitCode":code},
                "content":[{"type":"text","text":"{\"exitCode\":999}"}]});
            let mut results=vec![Some(running.clone()),Some(short),None,None,None];
            plan.remember(0,"same-session",&running,Some(PollOrigin::Registry(17)));
            let before=plan.terminal_receipts(&deps[4]);
            assert!(before.is_empty());
            let stop=AtomicBool::new(false);
            assert!(matches!(resolve_chained_call_with_evidence(4,&calls,&deps,&results,&stop,false,&[],&before),ChainedCallGate::HardBlocked(_)));
            plan.remember(2,"same-session",&terminal,Some(PollOrigin::Registry(17)));
            results[2]=Some(terminal.clone());
            let confirmed=plan.terminal_receipts(&deps[3]);
            assert_eq!(confirmed.len(),2);
            assert!(confirmed.iter().all(|(_,r)| r.as_ref()==&terminal));
            assert_eq!(matches!(resolve_chained_call_with_evidence(3,&calls,&deps,&results,&stop,false,&[],&confirmed),ChainedCallGate::Ready(_)),code==0);
            assert!(plan.terminal_poll("bash_poll",&calls[2].2,&deps[2],&json!({"job_id":17})).is_none());
            assert!(Plan::new(&calls,&deps,&tools).terminal_receipts(&deps[3]).is_empty());
            assert_eq!(results[0],Some(running));
        }
    }

    #[test]
    fn pending_or_missing_exit_never_releases_a_dependent_effect() {
        let raw = [("bash", json!({})), ("write", json!({"_after":[1]}))];
        let calls: Vec<_> = raw
            .into_iter()
            .enumerate()
            .map(|(i, (n, a))| (i.to_string(), n.to_string(), a))
            .collect();
        let mut ds = vec![Ok(vec![]), Ok(vec![0])];
        let cancelled = AtomicBool::new(false);
        let gate = |d: Value| {
            let r = json!({"isError":false,"details":d,"content":[{"type":"text","text":"exitCode:0"}]});
            resolve_chained_call(1, &calls, &ds, &[Some(r), None], &cancelled)
        };
        for d in [
            json!({}),
            json!({"jobId":4}),
            json!({"jobId":4,"exitCode":0}),
            json!({"exitCode":7}),
        ] {
            assert!(matches!(gate(d), ChainedCallGate::HardBlocked(_)));
        }
        assert!(matches!(
            gate(json!({"exitCode":0})),
            ChainedCallGate::Ready(_)
        ));
        ds[1] = Ok(vec![]);
        assert!(matches!(
            resolve_chained_call(1, &calls, &ds, &[None, None], &cancelled),
            ChainedCallGate::Ready(_)
        ));
    }
}

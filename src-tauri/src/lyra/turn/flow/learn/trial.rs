use super::*;

/// Per-run transcript. Keep only hashes of the data observed by each lane.
/// Every call on replay must be a previously observed read of a path explicitly
/// named in this request. A script is never itself a grant of authority.
pub(in crate::lyra::turn::flow) struct Trial {
    pub(super) program: Program,
    pub(super) steps: Vec<String>,
    pub(super) reused: usize,
    previous: Option<Program>,
    files: Vec<String>,
    seen: BTreeSet<String>,
    receipts: BTreeMap<u64, Vec<String>>,
    eligible: bool,
    pending: BTreeMap<String, String>,
    known: BTreeMap<String, Value>,
    context: String,
}

fn category(value: &Value) -> bool {
    match value {
        Value::Bool(_) => true,
        Value::Number(n) => n.as_i64().is_some_and(|i| (-999..=999).contains(&i)),
        Value::String(s) => !s.is_empty() && s.len() <= 32 && !sensitive(s)
            && s.chars().all(|c| c.is_alphabetic() || matches!(c, '_' | '-')),
        _ => false,
    }
}

impl Trial {
    pub(super) fn new(task: &Task, code: &str, items: &Value, passive: bool, previous: Option<Program>) -> Self {
        let bind_files = items == &json!(task.files);
        let eligible = passive && !task.files.is_empty() && (bind_files || items == &json!([null]))
            && !sensitive(code) && !code.contains("://") && code.len() <= 16384
            && (!bind_files || !task.files.iter().any(|f| code.contains(f.as_str())));
        Self {
            program: Program { code: code.to_owned(), bind_files, ..Default::default() },
            previous, eligible, files: task.files.clone(), steps: vec![], reused: 0,
            seen: Default::default(), receipts: Default::default(),
            pending: Default::default(), known: Default::default(), context: String::new(),
        }
    }

    pub(in crate::lyra::turn::flow) fn track(&self) -> bool { self.eligible || self.automatic() }

    pub(in crate::lyra::turn::flow) fn automatic(&self) -> bool { self.previous.is_some() }

    fn permit(&self, s: &Session, name: &str, args: &Value, lane: u64) -> Option<String> {
        if name != "read" || !self.eligible { return None; }
        let path = args["path"].as_str()?;
        if !self.files.iter().any(|f| f == path)
            || args.as_object()?.iter().any(|(k, v)| k != "path"
                && !(matches!(k.as_str(), "limit" | "offset") && v.is_u64()))
        { return None; }
        let root = std::fs::canonicalize(&s.cwd).ok()?;
        let resolved = crate::lyra::read::resolve_read_path(&s.cwd, path).ok()?;
        let actual = std::fs::canonicalize(resolved).ok()?;
        if !actual.starts_with(&root) || actual != root.join(path) || !actual.is_file() { return None; }
        let mut signature = args.clone();
        if self.program.bind_files {
            if self.files.get(lane as usize)?.as_str() != path { return None; }
            signature["path"] = json!("$item");
        }
        Some(hash(&signature.to_string()))
    }

    pub(in crate::lyra::turn::flow) fn observe(
        &mut self, s: &Session, name: &str, args: &Value, lane: Option<u64>,
    ) -> Result<(), String> {
        if self.steps.len() < 16 && !self.steps.last().is_some_and(|n| n == name) {
            self.steps.push(name.to_owned());
        }
        let permit = lane.and_then(|i| self.permit(s, name, args, i));
        if let Some(signature) = permit {
            if self.previous.as_ref().is_none_or(|p| p.permits.contains(&signature)) {
                self.program.permits.insert(signature);
                self.seen.insert(args["path"].as_str().unwrap().to_owned());
                return Ok(());
            }
        }
        self.eligible = false;
        if self.automatic() { return Err("Learn 的目标、权限或读取范围已变化，停止复用".into()); }
        Ok(())
    }

    pub(in crate::lyra::turn::flow) fn receipt(&mut self, lane: Option<u64>, text: &str, ok: bool) {
        self.eligible &= ok && !text.trim().is_empty();
        if self.eligible {
            self.receipts.entry(lane.unwrap_or_default()).or_default().push(hash(text));
        }
    }

    pub(super) fn complete(&self) -> bool {
        self.eligible && !self.receipts.is_empty() && self.pending.is_empty()
            && self.files.iter().all(|f| self.seen.contains(f))
            && self.previous.as_ref().is_none_or(|p| p.permits == self.program.permits)
    }

    pub(super) fn fingerprint(&self, answer: &str) -> String {
        hash(&json!([self.receipts, answer]).to_string())
    }

    fn proof(&self, round: usize, key: &str, group: &Value, proof: &Value) -> Option<String> {
        let members = proof.as_array()?;
        if !self.eligible || members.is_empty() || group["count"].as_u64()? != members.len() as u64 {
            return None;
        }
        let mut lanes = Vec::new();
        for member in members {
            let i = member[0].as_u64()?;
            let evidence = member[1].as_str()?;
            if matches!(evidence, "" | "null" | "{}" | "[]") || sensitive(evidence) { return None; }
            let file = if self.program.bind_files { self.files.get(i as usize)? } else { &self.files[0] };
            lanes.push((file, self.receipts.get(&i)?));
        }
        Some(hash(&json!([round, key, proof, lanes, self.context]).to_string()))
    }

    /// Remove private evidence before either the UI or the provider sees it.
    /// Merge unchanged groups back into the same VM only when all answers exist.
    pub(in crate::lyra::turn::flow) fn decide(&mut self, out: &mut Value, round: usize)
        -> Result<Option<BTreeMap<String, Value>>, String>
    {
        let groups = out["groups"].as_array_mut().ok_or("Flow 问题格式错误")?;
        if groups.is_empty() || groups.len() > 64 { return Err("Flow 提问超限".into()); }
        let mut blocked = 0;
        let mut seen = BTreeSet::new();
        for mut group in std::mem::take(groups) {
            let proof = group.as_object_mut().and_then(|o| o.remove("proof"));
            let key = group["key"].as_str().ok_or("Flow 缺少问题 key")?;
            if !seen.insert(key.to_owned()) { return Err("Flow 问题重复".into()); }
            if let Some(id) = proof.and_then(|p| self.proof(round, key, &group, &p)) {
                if let Some(choice) = self.previous.as_ref().and_then(|p| p.rules.get(&id)).filter(|v| category(v)) {
                    self.program.rules.insert(id, choice.clone());
                    self.known.insert(key.to_owned(), choice.clone());
                    self.reused += 1;
                    continue;
                }
                self.pending.insert(key.to_owned(), id);
            }
            blocked += group["count"].as_u64().filter(|&n| n <= MAX_CALLS as u64).ok_or("Flow 分组错误")?;
            groups.push(group);
        }
        if groups.is_empty() {
            let answers = std::mem::take(&mut self.known);
            self.context = hash(&json!([self.context, answers]).to_string());
            return Ok(Some(answers));
        }
        out["blocked"] = json!(blocked);
        out["reused"] = json!(self.reused);
        Ok(None)
    }

    pub(in crate::lyra::turn::flow) fn resume(&mut self, frame: &mut Value) {
        let answers = frame["answers"].as_object_mut().expect("validated by prepare");
        for (key, id) in std::mem::take(&mut self.pending) {
            if let Some(choice) = answers.get(&key).filter(|v| category(v)) {
                self.program.rules.insert(id, choice.clone());
            }
        }
        answers.extend(std::mem::take(&mut self.known));
        // Normalize key order so a provider's object insertion order is immaterial.
        let ordered: BTreeMap<_, _> = answers.iter().collect();
        self.context = hash(&json!([self.context, ordered]).to_string());
    }
}

pub(super) fn render(out: &Value) -> Option<String> {
    let mut lines = Vec::new();
    for row in out["results"].as_array()? {
        let v = &row["value"];
        if row.get("error").is_some() || v.is_null() || v == false || payload_is_soft_failure(v)
            || v.get("error").is_some() || v.as_str().is_some_and(|s| s.trim().is_empty())
        { return None; }
        lines.push(v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string()));
    }
    Some(lines.join("\n"))
}

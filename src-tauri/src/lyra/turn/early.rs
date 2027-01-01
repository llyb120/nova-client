//! Formal native tool prefetch, enforcing the same permissions,
//! ordering constraints, dependency rules and cancellation semantics.
use super::*;

pub(super) fn starter(
    s: &Session,
    spec_http: reqwest::Client,
    enabled: bool,
) -> impl FnMut(String, String, Value, &mut SpeculativePool) + Send + 'static {
    // Only copy the declared required-field names (not the full tool
    // definitions, and never modify the wire/cache prefix).
    let allowed_tools: HashMap<&'static str, Vec<String>> = s.tools.iter().map(|t| (
        t.name,
        t.parameters.get("required").and_then(Value::as_array)
            .into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect(),
    )).collect();
    let confirmation_enabled = !matches!(&s.confirm_policy, ConfirmPolicy::Off);
    let spec_cwd = s.cwd.clone();
    let spec_shell = s.shell.clone();
    let spec_archive = s.archive_dir.clone();
    let spec_session_id = s.session_id.clone();
    let spec_summarizer = s.summarizer.clone();
    let spec_parent_cancel = s.cancelled.clone();
    let spec_ctf = s.ctf_enabled;
    let spec_root=advisor_gate::selected_root(s);
    let attachment_paths=advisor_gate::attachment_read_paths(s);
    let protected_workspace=!matches!(&spec_root,Ok(None));
    let spec_owner = spec_archive
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let spec_browser_headless = crate::browser::is_headless_for(&spec_owner);
    let mut speculative_open = enabled;
    let mut barrier_seen = false;
    let mut streamed_calls: Vec<(String, String, Value)> = Vec::new();

    move |id: String,
          name: String,
          arguments: Value,
          speculative: &mut SpeculativePool| {
        if !speculative_open || id.is_empty() || spec_parent_cancel.load(Ordering::SeqCst) || spec_root.is_err() {
            return;
        }
        let required = allowed_tools.get(name.as_str()).into_iter().flatten().map(String::as_str);
        if !native_arguments_ready(&name, &arguments, required)
            || (confirmation_enabled && crate::lyra::tools::detect_high_risk_action(&name, &arguments).is_some())
        {
            // An incomplete earlier slot is not a safe ordering boundary.
            // Leave the entire uncertain suffix to the final native dispatcher.
            speculative_open = false;
            return;
        }
        if spec_ctf {
            if tool_barrier(&name) {
                barrier_seen = true;
            }
            let current_tuple = (id.clone(), name.clone(), arguments.clone());
            let conflicts_with_prior = barrier_seen
                || streamed_calls.iter().any(|prior| {
                    tools_conflict_for_workspace(
                        &spec_cwd,
                        prior,
                        &current_tuple,
                        spec_browser_headless,
                        protected_workspace,
                    )
                });
            streamed_calls.push(current_tuple);
            let authorized = allowed_tools.contains_key(name.as_str())
                && (matches!(name.as_str(), "read" | "polaris")
                    || screen_tool(&name)
                    || spec_shell.is_some());
            if conflicts_with_prior
                || !authorized
                || (name=="read" && plan_read::selector(&arguments))
                || !is_speculative_readonly_for(&name, &arguments, true)
            {
                return;
            }
            if speculative.runs.len() >= MAX_CONCURRENT_TOOLS || speculative.runs.contains_key(&id)
            {
                return;
            }
        } else {
            let authorized = allowed_tools.contains_key(name.as_str())
                && (name == "read" || screen_tool(&name) || spec_shell.is_some());
            if !authorized || !is_speculative_readonly(&name, &arguments) {
                speculative_open = false;
                return;
            }
            if speculative.runs.len() >= 4 || speculative.runs.contains_key(&id) {
                return;
            }
        }
        // A selected attachment is immutable user material rather than an
        // ambient file path. Use the final exact-source dispatcher, not prefetch.
        if name=="read"&&arguments["path"].as_str().is_some_and(|path|
            attachment_paths.iter().any(|p|crate::lyra::attachments::same_attachment_path(p,path))){return;}
        // A protected workspace may prefetch exact native reads through
        // the same held root. Other potentially ambient observations defer
        // to the actual admitted dispatcher; ordinary sessions are unchanged.
        let scoped_read=match &spec_root{
            Ok(Some(root)) if name=="read"=>Some(root.clone()),
            Ok(Some(_))|Err(_)=>return,
            Ok(None)=>None,
        };
        speculative.identities.insert(id.clone(), (name.clone(), arguments.clone()));
        let call_cancel = Arc::new(AtomicBool::new(false));
        let run_cancel = call_cancel.clone();
        let cwd = spec_cwd.clone();
        let shell = spec_shell.clone();
        let archive_dir = spec_archive.clone();
        let session_id = spec_session_id.clone();
        let summarizer = spec_summarizer.clone();
        let client = spec_http.clone();
        let id_clone = id.clone();
        let scoped_identity = scoped_read.as_ref().map(|root|root.identity());
        let work = async move {
            let started = std::time::Instant::now();
            let mut clean_args = arguments;
            if let Some(obj) = clean_args.as_object_mut() {
                obj.remove("_after");
                obj.remove("_when");
                obj.remove("_bind");
                if spec_ctf {
                    obj.remove("_final_if");
                }
                obj.remove("_hostApprovedConfirmed");
            }
            let (outcome,read_proof) = if let Some(root)=scoped_read{
                let raw=advisor_gate::scoped_read_args(root,&clean_args,spec_ctf).await;
                (crate::lyra::tools::govern(raw,&name,&id_clone,archive_dir.as_deref()),None)
            }else if spec_ctf && name == "polaris" {
                let raw = match crate::lyra::polaris_agent::run(
                    &cwd,
                    &clean_args,
                    &summarizer,
                    &client,
                    &run_cancel,
                )
                .await
                {
                    Ok(text) => text_outcome(text, false),
                    Err(error) => text_outcome(error, true),
                };
                (crate::lyra::tools::govern(raw, &name, &id_clone, archive_dir.as_deref()),None)
            } else {
                let exec_fut = execute(
                    &cwd,
                    &name,
                    &clean_args,
                    shell.as_ref(),
                    archive_dir.as_deref(),
                    &id_clone,
                    Some(&run_cancel),
                    &session_id,
                    None,
                );
                if spec_ctf {
                    crate::lyra::read::capture_ctf_json(name=="read" && crate::lyra::read::ctf_json_source_candidate(&clean_args),
                        crate::lyra::tools::CTF_REFLEXIVE_SLICE.scope((),exec_fut)).await
                } else {
                    (exec_fut.await,None)
                }
            };
            (outcome, started.elapsed().as_millis() as u64, read_proof)
        };
        let handle = tokio::spawn(work);
        speculative.runs.insert(
            id,
            SpeculativeRun {
                handle,
                cancel: call_cancel,
                scoped_identity,
                cwd: spec_cwd.clone(),
            },
        );
    }
}

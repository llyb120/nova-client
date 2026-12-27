//! Shared native tool prefetch. Both stream paths enforce the same permissions,
//! ordering constraints, dependency rules and cancellation semantics.
use super::*;

pub(super) fn starter(
    s: &Session,
    spec_http: reqwest::Client,
    enabled: bool,
    meter: Option<overlap::Meter>,
) -> impl FnMut(String, String, Value, &mut SpeculativePool, &mut predict::Paths) + Send + 'static {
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
          speculative: &mut SpeculativePool,
          paths: &mut predict::Paths| {
        if !speculative_open || id.is_empty() || spec_parent_cancel.load(Ordering::SeqCst) {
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
                    tools_conflict_with_headless(
                        &spec_cwd,
                        prior,
                        &current_tuple,
                        spec_browser_headless,
                    )
                });
            streamed_calls.push(current_tuple);
            let authorized = allowed_tools.contains_key(name.as_str())
                && (matches!(name.as_str(), "read" | "polaris")
                    || screen_tool(&name)
                    || spec_shell.is_some());
            if conflicts_with_prior
                || !authorized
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
        let predicted = if name == "read" {
            paths.take(&arguments)
        } else {
            None
        };
        // Metering is optional; binding work to its exact call is not.
        speculative.identities.insert(id.clone(), (name.clone(), arguments.clone()));
        let tracker = meter.clone();
        let call_cancel = Arc::new(AtomicBool::new(false));
        let run_cancel = call_cancel.clone();
        let cwd = spec_cwd.clone();
        let shell = spec_shell.clone();
        let archive_dir = spec_archive.clone();
        let session_id = spec_session_id.clone();
        let summarizer = spec_summarizer.clone();
        let client = spec_http.clone();
        let id_clone = id.clone();
        let work = async move {
            let started = std::time::Instant::now();
            let _work = tracker.as_ref().map(|m| m.work());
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
            if let Some(task) = predicted {
                if let Some(outcome) = predict::reuse(task, &cwd, &clean_args, spec_ctf).await {
                    if let Some(m) = tracker.as_ref() {
                        m.hit();
                    }
                    return (
                        crate::lyra::tools::govern(
                            outcome,
                            &name,
                            &id_clone,
                            archive_dir.as_deref(),
                        ),
                        started.elapsed().as_millis() as u64,
                    );
                }
            }
            let outcome = if spec_ctf && name == "polaris" {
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
                crate::lyra::tools::govern(raw, &name, &id_clone, archive_dir.as_deref())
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
                    crate::lyra::tools::CTF_REFLEXIVE_SLICE
                        .scope((), exec_fut)
                        .await
                } else {
                    exec_fut.await
                }
            };
            (outcome, started.elapsed().as_millis() as u64)
        };
        let handle = if meter.is_some() {
            overlap::spawn_metered(work)
        } else {
            tokio::spawn(work)
        };
        speculative.runs.insert(
            id,
            SpeculativeRun {
                handle,
                cancel: call_cancel,
                scoped: false,
            },
        );
    }
}

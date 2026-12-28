
#[cfg(test)]
mod advisor_stack_size_diagnostic {
    use super::*;
    fn measure<F: std::future::Future>(name: &str, _type_only: impl FnOnce() -> F) {
        eprintln!("ADVISOR_STACK_SIZE {name} {}", std::mem::size_of::<F>());
    }
    #[test]
    fn stack_diagnostic_advisor_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = super::super::tests::test_session(String::new(), dir.path().into());
        let args = Value::Null;
        measure("execute_bound_advisor_return", || execute_bound_advisor(
            "fixture", 0, "fixture", AdvisorRole::Planner, String::new(),
            Arc::new(std::sync::atomic::AtomicBool::new(false)), None));
        measure("perform", || perform(&s, AdvisorRole::Planner, None, None));
        measure("manual", || manual(&s, AdvisorRole::Planner, &args, None));
        let mut event = |_: TurnEvent| {};
        let ss = &mut s;
        let sink: Sink<'_> = &mut event;
        measure("auto", move || auto(ss, AdvisorRole::Planner, sink));
    }
    #[tokio::test]
    async fn stack_diagnostic_bound_adapter_entry() {
        // Empty prompt is rejected before GLOBAL_APP or network access. This
        // does exercise the real newly isolated adapter future on the normal
        // test thread, not only its type size.
        eprintln!("ADVISOR_STACK_CHECKPOINT before_empty_bound_adapter");
        let result = execute_bound_advisor("fixture", 0, "fixture", AdvisorRole::Planner,
            String::new(), Arc::new(std::sync::atomic::AtomicBool::new(false)), None).await;
        assert_eq!(result.err().as_deref(), Some("规划/验证请求不能为空"));
        eprintln!("ADVISOR_STACK_CHECKPOINT after_empty_bound_adapter");
    }
}


#[cfg(test)]
mod advisor_stack_size_diagnostic {
    use super::*;
    fn measure<F: Future>(name: &str, _type_only: impl FnOnce() -> F) {
        // Closure is never called: measure the compiler's actual future type,
        // not a manufactured surrogate or runtime memory sample.
        eprintln!("ADVISOR_STACK_SIZE {name} {}", std::mem::size_of::<F>());
    }
    #[test]
    fn stack_diagnostic_turn_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = tests::test_session(String::new(), dir.path().into());
        let args = Value::Null;
        measure("call_tool", || call_tool(&s, "fixture", "read", &args, None, &[]));
        let mut pool = SpeculativePool::default();
        let mut event = |_: TurnEvent| {};
        let ss = &mut s;
        let pp = &mut pool;
        let sink: Sink<'_> = &mut event;
        measure("run_tools_with_speculative", move || run_tools_with_speculative(ss, &[], pp, sink, false));
    }
    #[test]
    fn stack_diagnostic_inner_constructor() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = tests::test_session(String::new(), dir.path().into());
        let mut event = |_: TurnEvent| {};
        eprintln!("ADVISOR_STACK_CHECKPOINT before_run_turn_inner_constructor");
        // No poll, no tools, no network, no larger thread stack. If actual
        // construction fails, the final emitted checkpoint is retained.
        let fut = run_turn_inner(&mut s, None, &mut event);
        eprintln!("ADVISOR_STACK_SIZE run_turn_inner_state {}", std::mem::size_of_val(fut.as_ref().get_ref()));
        drop(fut);
        eprintln!("ADVISOR_STACK_CHECKPOINT after_run_turn_inner_drop");
    }
}

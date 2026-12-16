//! One isolated QuickJS heap per Flow. No module loader, I/O or host functions.
//! Rust validates the untrusted JSON mailbox on every exchange.
use rquickjs::{CatchResultExt, Context, Runtime};
use serde_json::Value;
use std::sync::{atomic::{AtomicBool, Ordering}, Arc};
use std::time::{Duration, Instant};

pub(super) struct Engine {
    ctx: Context,
    rt: Runtime,
}

impl Engine {
    fn new() -> Result<Self, String> {
        let rt = Runtime::new().map_err(|e| e.to_string())?;
        rt.set_memory_limit(32 * 1024 * 1024);
        rt.set_max_stack_size(256 * 1024);
        let ctx = Context::full(&rt).map_err(|e| e.to_string())?;
        ctx.with(|ctx| ctx.eval::<(), _>(include_str!("runtime.js")))
            .map_err(|e| format!("Flow runtime: {e}"))?;
        Ok(Self { ctx, rt })
    }

    // The context moves between blocking workers only at a quiescent boundary.
    // No JS values, references or locks cross an await point.
    pub(super) async fn step(
        slot: &mut Option<Self>,
        input: Value,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Value, String> {
        let current = slot.take();
        let (engine, output) = tokio::task::spawn_blocking(move || {
            let vm = match current {
                Some(engine) => engine,
                None => Self::new()?,
            };
            let until = Instant::now() + Duration::from_secs(2);
            let stop = cancelled.clone();
            vm.rt.set_interrupt_handler(Some(Box::new(move || {
                stop.load(Ordering::Relaxed) || Instant::now() >= until
            })));
            let raw = input.to_string();
            if raw.len() > 2 * 1024 * 1024 {
                return Err("Flow 输入过大，请缩小读取范围".to_owned());
            }
            vm.ctx.with(|ctx| {
                ctx.globals().set("__frame", raw)
                    .and_then(|_| ctx.eval::<(), _>("__novaFlow.push(__frame);"))
                    .catch(&ctx)
                    .map_err(|e| format!("Flow 脚本或参数无效: {e}").chars().take(512).collect::<String>())
            })?;
            loop {
                if Instant::now() >= until || cancelled.load(Ordering::Relaxed) {
                    return Err("Flow 脚本超时或已取消".to_owned());
                }
                if !vm.rt.execute_pending_job().map_err(|_| "Flow 异步任务失败".to_owned())? {
                    break;
                }
            }
            let out = vm.ctx.with(|ctx| {
                ctx.eval::<String, _>("__novaFlow.pull()").catch(&ctx)
                    .map_err(|e| format!("Flow 未正确结束: {e}").chars().take(512).collect::<String>())
            })?;
            if out.len() > 1024 * 1024 {
                return Err("Flow 输出超过 1 MiB，请在脚本中汇总".to_owned());
            }
            let output: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
            Ok((vm, output))
        }).await.map_err(|e| e.to_string())??;
        *slot = Some(engine);
        Ok(output)
    }
}

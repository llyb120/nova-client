//! Lyra — Rust 原生自研 agent，实现 pi 系 agent 的核心机制：
//! 基础工具（read/bash/edit/write + polaris 直连 nova_tools_native + 可选 ctf_flow 编译态事务流）、
//! Codex 式 turn 循环（模型输出结束后派发、同轮独立工具并发、退避重试、多 agent）、
//! Reasonix 式上下文投影（jsonl 规范历史只追加，折叠摘要 + 索引 + recall）、
//! 缓存优化（稳定/动态系统提示分段、prompt_cache_key、service_tier、长缓存保持）、
//! provider 兼容 OpenAI Completions 与 Responses。
//!
//! 沿用原配置（~/.nova/alkaid/config.jsonc）与会话数据目录；不走 Node bridge。
//! 主运行时与借用额度运行时都直接在应用进程内以 tokio 任务运行（spawn_prompt /
//! run_oneshot），事件与控制行走 mpsc 通道；借用额度只切换数据根（不同凭证），无需进程
//! 隔离。`nova lyra` 子命令保留作命令行调试入口，stdio JSONL 协议与 alkaid-bridge
//! 完全兼容，两种载体的事件流完全一致。

pub(crate) mod agy_acp_provider;
mod attachments;
mod builtin_skill;
pub(crate) mod bridge;
pub(crate) mod config;
pub(crate) mod backend_migration;
mod codebuddy_provider;
pub(crate) mod context;
pub(crate) mod ctf_flow;
pub(crate) mod memory;
pub(crate) mod memory_dream;
mod scene;
mod edit;
mod local_auth;
pub(crate) mod mcp;
pub(crate) mod history;
pub(crate) mod polaris_agent;
pub(crate) mod presets;
pub(crate) mod prompt;
pub(crate) mod provider;
pub(crate) mod raw_provider;
pub(crate) mod protocol_text;
pub(crate) mod read;
pub(crate) mod rollout;
pub(crate) mod route;
pub(crate) mod runtime;
pub(crate) mod session;
mod stage;
mod tokens;
pub(crate) mod tools;
pub(crate) mod turn;

pub use bridge::{run_oneshot, spawn_prompt, InProcessSession};
pub use config::set_nova_root;

/// 若 argv 命中 `lyra` 子命令则执行 stdio bridge 协议并返回 true（调用方随后直接退出）。
/// 进程内运行时不会走这里；该入口保留作命令行调试。
pub fn maybe_run() -> bool {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("lyra") {
        return false;
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(4)
        .build()
        .expect("lyra runtime");
    let code = runtime.block_on(bridge::run());
    std::process::exit(code);
}

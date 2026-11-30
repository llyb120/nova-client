//! Google Antigravity CLI（`agy acp`）后端。
//!
//! 架构分层：
//! - `core/`：纯 Rust ACP 协议核心（零 `tauri` 依赖），可在无 GTK/WebKit 环境下独立编译与单测。
//! - `sidecar`：纯 Rust stdio MCP 桥与每会话回环 IPC（零 `tauri` 依赖）。
//! - `bridge`：主进程工具派发与 sidecar 早期入口胶水。
//! - `runtime`：薄 Tauri 胶水层，负责 `SessionPool`、`ThreadStore` 落盘与 `EV_*` 事件发射。

pub mod accounts;
pub mod bridge;
pub mod core;
#[cfg(windows)]
pub mod monitor_bypass;
#[cfg(windows)]
mod proxy;
pub mod runtime;
pub mod sidecar;
pub mod unlock;

pub use accounts::{
    AntigravityAccountsExportResult, AntigravityAccountsImportResult, AntigravityAccountsSnapshot,
};
pub use core::quota::AntigravityQuotaSnapshot;
pub use runtime::AntigravityRuntime;

// agy 的后台更新器会另起一个不受 Nova 隐藏窗口标志控制的版本检查进程。
#[cfg(windows)]
pub(crate) const DISABLE_AUTO_UPDATE_ENV: &str = "AGY_CLI_DISABLE_AUTO_UPDATE";

fn supports_file_token_storage(version: &str) -> bool {
    let parts: Vec<_> = version.trim().split('.').collect();
    let [major, minor, patch] = parts.as_slice() else { return false };
    match (major.parse::<u64>(), minor.parse::<u64>(), patch.parse::<u64>()) {
        (Ok(major), Ok(minor), Ok(patch)) => (major, minor, patch) >= (1, 5, 18),
        _ => false,
    }
}

pub(crate) fn require_agy_file_token_support(program: &std::path::Path, on_failure: &str) -> Result<(), String> {
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let version = command.arg("--version").output().map_err(|_| "无法验证反重力 CLI 版本")?;
    if version.status.success() && supports_file_token_storage(&String::from_utf8_lossy(&version.stdout)) {
        Ok(())
    } else {
        Err(format!("反重力终端账号隔离需要 agy 1.5.18 或更高版本，{on_failure}。"))
    }
}

#[cfg(test)]
mod version_tests {
    use super::supports_file_token_storage;

    #[test]
    fn file_token_storage_minimum_version() {
        for version in ["1.5.18\r\n", "1.5.20", "1.10.0", "2.0.0"] {
            assert!(supports_file_token_storage(version), "{version}");
        }
        for version in ["1.5.9", "1.5.17", "1.4.100", "", "1.6", "1.5.18-rc1", "2.0.0.0"] {
            assert!(!supports_file_token_storage(version), "{version}");
        }
    }
}

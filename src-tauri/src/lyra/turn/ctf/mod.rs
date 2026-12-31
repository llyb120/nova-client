//! CTF-only evidence handling. Tool dispatch stays in the native turn loop.
pub(super) mod continuation;
mod guide;
pub(in crate::lyra) mod powershell;
mod projection;
mod search;
mod source;

pub(super) use guide::Guide;
pub(super) use projection::EvidenceView;

use super::Session;
use crate::lyra::history::text_content;
use serde_json::Value;
use sha2::{Digest, Sha256};

type Call = (String, String, Value);

fn hash(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}

fn sensitive(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        ".env",
        ".pem",
        ".key",
        ".pfx",
        "secret",
        "credential",
        "password",
        "apikey",
        "api_key",
        "api-key",
        "token",
        "authorization",
        "bearer ",
        "cookie",
        "id_rsa",
        "id_ed25519",
        "-----begin",
        "密码",
        "密钥",
        "令牌",
        "验证码",
        "私钥",
    ]
    .iter()
    .any(|w| lower.contains(w))
}

// A display-oriented trim loses trailing spaces on the last match. Bind
// source anchors against the original text on both sides of an auto-read.
fn evidence_text(content: &Value) -> String {
    if let Some([part]) = content.as_array().map(Vec::as_slice) {
        if part["type"] == "text" {
            if let Some(raw) = part["text"].as_str() {
                return raw.to_owned();
            }
        }
    }
    text_content(content)
}

// Only completed native reads, searches and commands can teach CTF.
fn tool_succeeded(name: &str, result: &Value) -> bool {
    let details = &result["details"];
    result["isError"] == false
        && !super::payload_is_soft_failure(details)
        && (name != "bash" || details["exitCode"] == 0)
}

#[cfg(test)]
mod tests;

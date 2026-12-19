// Only linked by the optional Chromium integration fixture, not by Nova.
use serde_json::json;
use std::io::{BufRead, Write};
fn main() {
    let tmp = tempfile::tempdir().unwrap();
    for row in std::io::stdin().lock().lines().map_while(Result::ok) {
        let result = (|| -> anyhow::Result<_> {
            let mut db = nova_bot_store::open(tmp.path())?;
            nova_bot_store::execute(&mut db, serde_json::from_str(&row)?)
        })();
        println!(
            "{}",
            match result {
                Ok(v) => json!({"ok":v}),
                Err(e) => json!({"error":e.to_string()}),
            }
        );
        std::io::stdout().flush().unwrap();
    }
}

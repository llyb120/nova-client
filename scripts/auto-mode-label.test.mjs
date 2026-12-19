import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const source = (path) => readFileSync(new URL(`../${path}`, import.meta.url), "utf8");

test("thread list preserves the persisted auto-mode marker", () => {
  const meta = source("src-tauri/src/threads.rs").match(/pub struct ThreadMeta \{[\s\S]*?\n\}/)?.[0];
  assert.ok(meta, "ThreadMeta must exist");
  assert.match(meta, /#\[serde\(default, skip_serializing_if = "Option::is_none"\)\]\s*pub auto_scene: Option<String>/);
  const projection = source("src-tauri/src/lib.rs").match(/fn thread_metas\([\s\S]*?\n\}/)?.[0];
  assert.match(projection, /auto_scene:\s*t\.auto_scene\.clone\(\)/);
});

test("retired automatic entry and model replay stay absent while manual and browser controls remain", () => {
  for (const file of ["ChatView", "Sidebar", "HomeView", "shinjuku/Shinjuku"]) {
    assert.doesNotMatch(source(`src/components/${file}.tsx`), /auto-mode-badge|setAutoMode|aria-label="自动模式"/);
  }
  const home = source("src/components/HomeView.tsx");
  assert.match(home, /<ModelPicker/);
  assert.match(home, /<BrowserSwitchGlyph/);
  assert.doesNotMatch(source("src/store.ts"), /autoFailover|setAutoMode/);
  assert.doesNotMatch(source("src/components/SettingsModal.tsx"), /编码模型/);
});

import { createMemo, createSignal, Show } from "solid-js";
import { openBotIdsForUpdate } from "../bots/runtime";
import { applyStagedUpdate, state } from "../store";
import type { UpdateProgressPhase } from "../types";
import { UpdateReleaseNotesView } from "./UpdateReleaseNotesView";

function fmtSize(bytes?: number | null): string {
  if (bytes == null || !Number.isFinite(bytes) || bytes < 0) return "";
  if (bytes >= 1048576) return `${(bytes / 1048576).toFixed(1)} MB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(bytes >= 102400 ? 0 : 1)} KB`;
  return `${Math.round(bytes)} B`;
}

const PHASE_LABEL: Record<UpdateProgressPhase, string> = {
  downloading: "下载更新",
  extracting: "解压安装包",
  patching: "应用增量补丁",
  verifying: "校验文件完整性",
  ready: "准备就绪",
  error: "更新失败",
  staged: "准备就绪",
  applying: "替换文件",
  restarting: "即将重启",
};

const INDETERMINATE_PHASES = new Set<UpdateProgressPhase>([
  "extracting",
  "patching",
  "verifying",
]);

/** 更新弹窗（由左上角角标点击打开）：已静默下载好 → 立即重启更新 */
export function UpdateModal(props: { show: boolean; onClose: () => void }) {
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");

  const info = () => state.update;
  const progress = () => state.updateProgress;

  const deltaInfo = createMemo(() => {
    const u = info();
    // 若后端已自动回退到完整包下载，不再展示增量节省信息
    if (progress()?.isDelta === false) return null;
    if (
      !u?.isDelta ||
      u.deltaSize == null ||
      u.fullSize == null ||
      u.deltaSize <= 0 ||
      u.fullSize <= u.deltaSize
    ) {
      return null;
    }
    const savedPercent = Math.min(
      99,
      Math.round(((u.fullSize - u.deltaSize) / u.fullSize) * 100),
    );
    return {
      deltaText: fmtSize(u.deltaSize),
      fullText: fmtSize(u.fullSize),
      savedPercent,
    };
  });

  const effectiveSize = createMemo(() => {
    const u = info();
    if (!u) return null;
    const bytes = progress()?.isDelta === false ? (u.fullSize ?? u.size) : (u.size ?? u.fullSize);
    return bytes != null && bytes > 0 ? bytes : null;
  });

  const barState = createMemo<{
    percent: number;
    indeterminate: boolean;
    isDelta: boolean | undefined;
    reset: boolean;
  }>((prev) => {
    const p = progress();
    if (!p) {
      return { percent: 0, indeterminate: true, isDelta: undefined, reset: true };
    }
    if (INDETERMINATE_PHASES.has(p.phase)) {
      return { percent: 100, indeterminate: true, isDelta: p.isDelta, reset: true };
    }
    if (p.phase === "ready" || p.phase === "staged") {
      return { percent: 100, indeterminate: false, isDelta: p.isDelta, reset: false };
    }
    if (p.phase === "error") {
      return { percent: prev?.percent ?? 0, indeterminate: false, isDelta: p.isDelta, reset: false };
    }
    if (!p.total || p.total <= 0) {
      return { percent: 100, indeterminate: true, isDelta: p.isDelta, reset: true };
    }
    const pct = Math.max(0, Math.min(100, Math.round((p.downloaded / p.total) * 100)));
    const reset =
      !prev ||
      prev.indeterminate ||
      pct === 0 ||
      pct < prev.percent ||
      (prev.isDelta === true && p.isDelta === false);
    return { percent: pct, indeterminate: false, isDelta: p.isDelta, reset };
  });

  const progressLabel = createMemo(() => {
    const p = progress();
    const phase = p?.phase ?? "downloading";
    if (phase === "downloading" && p?.isDelta === true) {
      return "下载增量补丁";
    }
    return PHASE_LABEL[phase] ?? PHASE_LABEL.downloading;
  });

  const downloadBytesText = createMemo(() => {
    const p = progress();
    if (!p || p.phase !== "downloading") return "";
    if (p.total && p.total > 0) {
      return `${fmtSize(p.downloaded)} / ${fmtSize(p.total)}`;
    }
    return p.downloaded > 0 ? fmtSize(p.downloaded) : "";
  });

  const displayError = createMemo(() => {
    if (error()) return error();
    const p = progress();
    if (p?.phase === "error" && !info()?.staged) {
      return p.message?.trim() || "更新失败";
    }
    return "";
  });

  const modalTitle = createMemo(() => {
    if (busy()) return "正在更新版本";
    if (state.updateStaging) {
      const p = progress();
      switch (p?.phase) {
        case "downloading":
          return p.isDelta === true ? "正在下载增量补丁" : "正在下载新版本";
        case "extracting":
          return "正在解压安装包";
        case "patching":
          return "正在应用增量补丁";
        case "verifying":
          return "正在校验新版本";
        case "ready":
        case "staged":
          return "新版本已就绪";
        case "error":
          return "更新失败";
        default:
          return "正在下载新版本";
      }
    }
    if (displayError() && !info()?.staged) return "更新失败";
    return "新版本已就绪";
  });

  const applyLabel = () => {
    const phase = progress()?.phase;
    if (phase === "applying" || phase === "restarting") {
      return PHASE_LABEL[phase];
    }
    return PHASE_LABEL.applying;
  };

  const start = async () => {
    setBusy(true);
    setError("");
    try {
      await applyStagedUpdate(openBotIdsForUpdate());
      // 成功路径不会走到这里（后端直接重启进程）
    } catch (e) {
      setError(String(e));
      setBusy(false);
    }
  };

  const dismiss = () => {
    if (busy()) return;
    setError("");
    props.onClose();
  };

  return (
    <Show when={props.show}>
      <div class="modal-backdrop" onClick={(e) => e.target === e.currentTarget && dismiss()}>
        <div class="modal update-modal">
          <div class="modal-head">
            <span>{modalTitle()}</span>
          </div>
          <div class="modal-body">
            <Show when={info()}>
              {(u) => (
                <>
                  <p class="update-line">
                    v{u().current} → <b>v{u().latest}</b>
                    <Show
                      when={deltaInfo()}
                      fallback={
                        <Show when={effectiveSize()}>
                          {(size) => <span class="update-size">（{fmtSize(size())}）</span>}
                        </Show>
                      }
                    >
                      <span
                        class="update-delta-badge"
                        style={{
                          display: "inline-block",
                          "margin-left": "8px",
                          padding: "1px 6px",
                          "border-radius": "999px",
                          "font-size": "11px",
                          "font-weight": "500",
                          "vertical-align": "middle",
                          color: "var(--accent)",
                          background: "color-mix(in srgb, var(--accent) 14%, transparent)",
                          border: "1px solid color-mix(in srgb, var(--accent) 32%, transparent)",
                        }}
                      >
                        增量更新
                      </span>
                    </Show>
                  </p>
                  <Show when={deltaInfo()}>
                    {(delta) => (
                      <p
                        class="update-delta-info"
                        style={{
                          margin: "-2px 0 10px",
                          "font-size": "12px",
                          color: "var(--text-dim)",
                        }}
                      >
                        增量补丁 {delta().deltaText}
                        <span class="update-size">
                          （完整包 {delta().fullText}
                          {delta().savedPercent > 0 ? `，节省 ${delta().savedPercent}%` : ""}）
                        </span>
                      </p>
                    )}
                  </Show>
                  <Show when={u().hasUpdate}>
                    <UpdateReleaseNotesView notes={u().releaseNotes} />
                  </Show>
                </>
              )}
            </Show>
            <Show when={state.updateStaging}>
              <div class="update-progress">
                <div
                  class="update-bar"
                  role="progressbar"
                  aria-valuemin={0}
                  aria-valuemax={100}
                  aria-valuenow={barState().indeterminate ? undefined : barState().percent}
                  aria-valuetext={progressLabel()}
                >
                  <div
                    class="update-bar-fill"
                    style={{
                      width: `${barState().percent}%`,
                      background:
                        progress()?.phase === "error"
                          ? "var(--red)"
                          : barState().indeterminate
                            ? "repeating-linear-gradient(-45deg, var(--accent) 0 10px, color-mix(in srgb, var(--accent) 52%, transparent) 10px 20px)"
                            : undefined,
                      animation: barState().indeterminate
                        ? "pulse 1.2s ease-in-out infinite"
                        : undefined,
                      transition:
                        barState().reset || barState().indeterminate ? "none" : undefined,
                    }}
                  />
                </div>
                <div class="update-progress-text">
                  <Show when={barState().indeterminate}>
                    <span class="spinner small" aria-hidden="true" />
                  </Show>
                  <span>
                    {progressLabel()}
                    <Show when={!barState().indeterminate && progress()?.phase !== "error"}>
                      {" "}
                      {barState().percent}%
                    </Show>
                    <Show when={barState().indeterminate}>…</Show>
                  </span>
                  <Show when={downloadBytesText()}>
                    {(bytes) => <span class="update-size">{bytes()}</span>}
                  </Show>
                </div>
                <Show when={progress()?.message && progress()?.phase !== "error"}>
                  <p class="field-hint" style={{ margin: "6px 0 0" }}>
                    {progress()!.message}
                  </p>
                </Show>
              </div>
            </Show>
            <Show when={!state.updateStaging && info()?.staged && !busy() && !displayError()}>
              <p class="field-hint">已在后台下载完成。点「立即更新」将替换并重启应用，进行中的任务会被打断。</p>
            </Show>
            <Show when={busy()}>
              <div class="update-progress">
                <div class="update-progress-text">
                  <span class="spinner small" aria-hidden="true" />
                  <span>{applyLabel()}…</span>
                </div>
              </div>
            </Show>
            <Show when={displayError()}>
              <p class="update-error">{displayError()}</p>
            </Show>
          </div>
          <div class="modal-foot">
            <button class="btn secondary" disabled={busy()} onClick={dismiss}>
              稍后
            </button>
            <button
              class="btn primary"
              disabled={busy() || state.updateStaging || !info()?.staged}
              onClick={() => void start()}
            >
              {busy() ? "更新中…" : displayError() ? "重试" : "立即更新"}
            </button>
          </div>
        </div>
      </div>
    </Show>
  );
}

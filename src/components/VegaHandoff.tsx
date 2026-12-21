import { createMemo, createSignal, For, Show } from "solid-js";
import { Portal } from "@solidjs/web";
import { open, confirm, message as notify } from "@tauri-apps/plugin-dialog";
import { api } from "../ipc";
import { openThread, refreshThreads } from "../store";
import {
  localDesktop,
  refreshVega,
  vegaAvailable,
  vegaCatalog,
  type VegaTask,
  type VegaTarget,
} from "../vegaAvailability";
import { IconDownload, IconSend, IconX } from "./icons";
import "./VegaHandoff.css";

type Job = {
  id: string;
  state: string;
  source?: string;
  stage?: string;
  thread?: string;
  taskId?: string;
  result?: string;
  error?: string;
  payload?: { repo?: string; branch?: string; ref?: string; sha?: string; criteria: string };
  preview?: Receipt;
};
type GitContext = { repo?: string; branch?: string; ref?: string; sha?: string };
type Options = { model?: string; links: Job[]; git?: GitContext };
type Task = { taskId: string; title: string; status: string };
type Receipt = Task & {
  repo?: string;
  branch?: string;
  ref?: string;
  sha?: string;
  prompt?: string;
  conclusion: string;
  proof?: string;
  evidence?: unknown[];
  remaining?: string[];
  unverified?: string[];
  revision?: string;
};
type Draft = {
  stage: string;
  model: string;
  criteria: string;
};

const action = api.vega;
const statusText: Record<string, string> = {
  done: "已完成",
  completed: "已完成",
  waiting: "待处理",
  stopped: "已停止",
  running: "进行中",
  approval: "待批准",
  failed: "失败",
  queued: "排队中",
  pending: "等待中",
  cancelled: "已取消",
  sealed: "已封存",
};
const reasons: Record<string, string> = {
  not_manageable: "当前账号没有操作权限",
  task_running: "任务正在运行，可预览或带回当前进展",
};

function repoLabel(url?: string) {
  if (!url) return "";
  if (/^https?:\/\//i.test(url)) {
    try {
      const u = new URL(url);
      return (u.host + u.pathname).replace(/\.git$/i, "");
    } catch {
      return url;
    }
  }
  if (/^git@[\w.-]+:[\w./-]+$/i.test(url)) {
    return url.slice(4).replace(":", "/").replace(/\.git$/i, "");
  }
  return url;
}

function branchLabel(branch?: string, ref?: string) {
  if (branch?.trim()) return branch.trim();
  if (ref?.startsWith("refs/heads/")) return ref.slice("refs/heads/".length);
  return ref?.trim() || "";
}

const errorText = (e: unknown) =>
  String(e)
    .replace(/^Error:\s*/, "")
    .slice(0, 260);

type HandoffProps = { source?: string; project?: string };
export function VegaHandoff(props: HandoffProps) {
  return (
    <Show when={localDesktop() && vegaAvailable()}>
      <HandoffPanel {...props} />
    </Show>
  );
}

function HandoffPanel(props: HandoffProps) {
  const [visible, setVisible] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");
  const [options, setOptions] = createSignal<Options>();
  const [selectedKey, setSelectedKey] = createSignal("");
  const [query, setQuery] = createSignal("");
  const [remote, setRemote] = createSignal<{
    snapshot: ReturnType<typeof vegaCatalog>;
    tasks: VegaTask[];
  }>();
  const [searching, setSearching] = createSignal(false);
  const [searched, setSearched] = createSignal(false);
  const [searchPartial, setSearchPartial] = createSignal(false);
  let searchEpoch = 0;
  const [filter, setFilter] = createSignal("all");
  const [page, setPage] = createSignal(40);
  const [loadingPreview, setLoadingPreview] = createSignal(false);
  let epoch = 0;
  let previewEpoch = 0;
  let trigger: HTMLButtonElement | undefined;
  let dialog: HTMLElement | undefined;

  const allTasks = createMemo(() => {
    const keys = new Map(vegaCatalog().tasks.map((t) => [t.key, t]));
    for (const t of remote()?.snapshot === vegaCatalog() ? remote()!.tasks : []) {
      keys.set(t.key, t);
    }
    return [...keys.values()];
  });
  const task = () => allTasks().find((t) => t.key === selectedKey());
  const target = () => vegaCatalog().targets.find((t) => t.key === selectedKey());
  const filtered = createMemo(() => {
    const q = query().trim().toLocaleLowerCase();
    return allTasks().filter(
      (t) =>
        (filter() === "all" ||
          (filter() === "done"
            ? ["done", "completed"].includes(t.status)
            : ["running", "queued", "waiting", "approval"].includes(t.status))) &&
        (!q ||
          [
            t.title,
            t.targetName,
            t.taskId,
            t.repo,
            branchLabel(t.branch, t.ref),
            t.sha,
            statusText[t.status],
            t.summary,
          ].some((x) => x?.toLocaleLowerCase().includes(q))),
    );
  });
  const targets = createMemo(() =>
    [...vegaCatalog().targets].sort(
      (a, b) =>
        Number(b.canVerify) - Number(a.canVerify) ||
        a.name.localeCompare(b.name) ||
        a.key.localeCompare(b.key),
    ),
  );
  const label = (item: VegaTarget) => {
    const kind = item.type === "group" ? "群组" : "Bot";
    const collision =
      targets().filter((t) => t.name === item.name && t.type === item.type).length > 1;
    const detail = collision
      ? ` · ${item.route.server} / ${item.route.target.slice(-6)}`
      : "";
    return `${item.name} · ${kind}${detail}${item.canVerify ? "" : "（只读）"}`;
  };

  const [receipt, setReceipt] = createSignal<Receipt>();
  const [cwd, setCwd] = createSignal("");
  const [draft, setDraft] = createSignal<Draft>();
  const [criteria, setCriteria] = createSignal("");
  const [repo, setRepo] = createSignal("");
  const [branch, setBranch] = createSignal("");
  const title = () => (props.source ? "交给 Vega" : "从 Vega 接回");

  const context = () => {
    const item = props.source ? target() : task();
    if (!item) throw Error("选择已失效，请重新选择");
    return { ...item.route, source: props.source };
  };
  const clearPreview = () => {
    ++previewEpoch;
    setLoadingPreview(false);
    setDraft(undefined);
    setReceipt(undefined);
    setCwd("");
    setError("");
  };
  function resetSearch() {
    ++searchEpoch;
    clearPreview();
    setSelectedKey("");
    setRemote(undefined);
    setSearching(false);
    setSearched(false);
    setSearchPartial(false);
    setPage(40);
  }
  async function searchOlder() {
    const q = query().trim();
    if (!q || searching()) return;
    const current = ++searchEpoch;
    const exportView = vegaCatalog();
    setSearching(true);
    setSearchPartial(false);
    try {
      const r = await action<{ tasks: VegaTask[]; partial: boolean }>("catalog_search", {
        query: q,
        status: filter(),
      });
      if (current !== searchEpoch || vegaCatalog() !== exportView) return;
      setRemote({ snapshot: exportView, tasks: r.tasks });
      setSearchPartial(r.partial);
    } catch {
      if (current === searchEpoch) setSearchPartial(true);
    } finally {
      if (current === searchEpoch) {
        setSearching(false);
        setSearched(true);
      }
    }
  }
  function close() {
    ++epoch;
    resetSearch();
    setVisible(false);
    trigger?.focus();
  }
  async function run(fn: () => Promise<void>) {
    if (busy()) return;
    const current = epoch;
    setBusy(true);
    setError("");
    try {
      await fn();
    } catch (e) {
      if (current === epoch) setError(errorText(e));
    } finally {
      if (current === epoch) setBusy(false);
    }
  }
  const start = () => {
    ++epoch;
    resetSearch();
    setQuery("");
    setFilter("all");
    setPage(40);
    setCriteria("");
    setRepo("");
    setBranch("");
    setOptions(undefined);
    setBusy(false);
    setVisible(true);
    const current = epoch;
    queueMicrotask(() =>
      dialog?.querySelector<HTMLElement>(props.source ? "select" : "input[type=search]")?.focus(),
    );
    void action<Options>("options", props.source ? { source: props.source } : {})
      .then((o) => {
        if (current !== epoch) return;
        setOptions(o);
        if (props.source) {
          setRepo(o.git?.repo || "");
          setBranch(branchLabel(o.git?.branch, o.git?.ref));
        }
      })
      .catch(() => {});
    refreshVega();
  };
  async function finish(j: Job) {
    const id = j.thread || j.stage;
    if (!id) throw Error("没有关联会话");
    await refreshThreads();
    await openThread(id);
    setBusy(false);
    close();
  }
  const organize = () =>
    run(async () => {
      const d = await action<Draft>("draft", { ...context(), criteria: criteria() });
      setDraft(d);
      setCriteria(d.criteria);
    });
  const send = () =>
    run(async () => {
      const metaLines = [
        repo().trim() ? "仓库：" + repoLabel(repo().trim()) : "",
        branch().trim() ? "分支：" + branch().trim() : "",
      ].filter(Boolean);
      const summary = [
        "将交接任务发送给 " + (target() ? label(target()!) : "已选对象") + "？",
        ...metaLines,
        "",
        criteria().trim(),
      ].join("\n");
      if (!(await confirm(summary, { title: title(), kind: "info" }))) return;
      const stage = draft()?.stage;
      setDraft(undefined);
      await finish(
        await action<Job>("verify", {
          ...context(),
          ...(stage ? { stage } : {}),
          criteria: criteria(),
          repo: repo().trim(),
          branch: branch().trim(),
        }),
      );
    });
  async function preview(item: VegaTask) {
    setSelectedKey(item.key);
    clearPreview();
    if (item.canPreview === false) return;
    const current = previewEpoch;
    setLoadingPreview(true);
    try {
      const r = await action<{ receipt: Receipt; matchedLocal?: string }>("preview", {
        ...item.route,
        taskId: item.taskId,
        localProject: props.project,
      });
      if (current !== previewEpoch || task()?.key !== item.key) return;
      setReceipt(r.receipt);
      setCwd(r.matchedLocal || props.project || "");
    } catch (e) {
      if (current === previewEpoch) setError(errorText(e));
    } finally {
      if (current === previewEpoch) setLoadingPreview(false);
    }
  }
  const take = () =>
    run(async () => {
      const r = receipt()!;
      const gitLine = [
        r.repo ? "仓库：" + repoLabel(r.repo) : "",
        branchLabel(r.branch, r.ref) ? "分支：" + branchLabel(r.branch, r.ref) : "",
      ]
        .filter(Boolean)
        .join(" · ");
      if (
        !(await confirm(
          [
            "将 Vega 任务「" + (r.title || r.taskId) + "」的交接信息带回本地新会话？",
            gitLine,
            "仅导入任务文本与上下文，不改动本地文件或 Git 状态。",
          ]
            .filter(Boolean)
            .join("\n"),
          { title: title(), kind: "info" },
        ))
      )
        return;
      await finish(await action<Job>("take", { ...context(), preview: r, cwd: cwd() }));
    });
  const retry = (job: Job) =>
    run(async () => {
      if (
        await confirm("使用原请求号继续确认，不重复派发任务。", { title: "恢复 Vega 交接" })
      ) {
        await finish(await action<Job>("retry", { id: job.id }));
      }
    });

  return (
    <>
      <button
        ref={trigger}
        type="button"
        class="vega-trigger"
        onClick={start}
        title={title()}
        aria-label={title()}
      >
        {props.source ? <IconSend size={14} /> : <IconDownload size={14} />}
        <span>{title()}</span>
      </button>
      <Show when={visible()}>
        <Portal>
          <div
            class="modal-backdrop"
            onMouseDown={(e) => {
              if (!busy() && e.target === e.currentTarget) close();
            }}
          >
            <section
              ref={dialog}
              class="modal vega-dialog"
              role="dialog"
              aria-label={title()}
              aria-modal="true"
              onKeyDown={(e) => {
                if (e.key === "Escape" && !busy()) {
                  e.preventDefault();
                  close();
                }
                if (e.key !== "Tab") return;
                const nodes = Array.from(
                  e.currentTarget.querySelectorAll<HTMLElement>(
                    "button:not(:disabled),input:not(:disabled),select:not(:disabled),textarea:not(:disabled),summary",
                  ),
                ).filter((el) => el.offsetParent !== null && !el.closest("fieldset:disabled"));
                const first = nodes[0],
                  last = nodes.at(-1);
                if (e.shiftKey && document.activeElement === first) {
                  e.preventDefault();
                  last?.focus();
                }
                if (!e.shiftKey && document.activeElement === last) {
                  e.preventDefault();
                  first?.focus();
                }
              }}
            >
              <div class="modal-head">
                <strong>{title()}</strong>
                <button class="icon-btn" aria-label="关闭" disabled={busy()} onClick={close}>
                  <IconX size={16} />
                </button>
              </div>
              <div class="modal-body">
                <For
                  each={options()
                    ?.links.filter((j) =>
                      props.source ? j.source === props.source || j.stage === props.source : j.preview,
                    )
                    .slice(0, 12)}
                >
                  {(j) => (
                    <details class="vega-note">
                      <summary>
                        {j.taskId || j.preview?.title || j.id.slice(0, 8)} ·{" "}
                        {
                          (
                            {
                              sending: "发送待确认",
                              pending: "处理中",
                              reported: "已有回执",
                              invalid: "回执无效",
                              taking: "接回待确认",
                              taken: "已接回",
                            } as Record<string, string>
                          )[j.state]
                        }
                      </summary>
                      <pre>
                        {j.error
                          ? errorText(j.error)
                          : j.result || j.payload?.criteria || j.preview?.conclusion}
                      </pre>
                      <Show when={j.state === "sending" || j.state === "taking"}>
                        <button class="btn secondary" disabled={busy()} onClick={() => retry(j)}>
                          恢复同一请求
                        </button>
                      </Show>
                      <Show when={j.state === "reported"}>
                        <button
                          class="btn secondary"
                          disabled={busy()}
                          onClick={() =>
                            run(async () => {
                              await notify("已保存到 " + (await action<string>("log", { id: j.id })));
                            })
                          }
                        >
                          下载回执日志
                        </button>
                      </Show>
                      <Show when={j.stage || j.thread}>
                        <button
                          class="btn secondary"
                          disabled={busy()}
                          onClick={() => run(() => finish(j))}
                        >
                          打开会话
                        </button>
                      </Show>
                    </details>
                  )}
                </For>
                <Show when={vegaCatalog().status !== "ready"}>
                  <p class="vega-note" role="status">
                    {vegaCatalog().status === "loading"
                      ? "正在加载 Vega…"
                      : vegaCatalog().status === "stale"
                        ? "显示上次结果，正在更新…"
                        : vegaCatalog().status === "partial"
                          ? "部分 Vega 结果不可用。重新聚焦窗口或稍后刷新。"
                          : "没有已连接的 Vega。"}
                  </p>
                </Show>
                <fieldset disabled={busy()}>
                  <Show when={props.source}>
                    <label class="field">
                      接收对象
                      <select
                        class="field-input"
                        value={selectedKey()}
                        onChange={(e) => {
                          setSelectedKey(e.currentTarget.value);
                          setError("");
                        }}
                      >
                        <option value="">选择群组或 Bot</option>
                        <For each={targets()}>
                          {(t) => <option value={t.key}>{label(t)}</option>}
                        </For>
                      </select>
                    </label>
                    <Show when={target() && !target()?.canVerify}>
                      <p class="field-hint">
                        {reasons[target()?.reasonCode || ""] || "当前账号无权向该对象派发任务"}
                      </p>
                    </Show>
                    <div class="vega-grid">
                      <label class="field">
                        仓库（可选）
                        <input
                          class="field-input"
                          value={repo()}
                          onInput={(e) => setRepo(e.currentTarget.value)}
                          placeholder="非 Git 目录可留空"
                        />
                      </label>
                      <label class="field">
                        分支（可选）
                        <input
                          class="field-input"
                          value={branch()}
                          onInput={(e) => setBranch(e.currentTarget.value)}
                          placeholder="非 Git 目录可留空"
                        />
                      </label>
                    </div>
                    <label class="field">
                      任务说明与交接内容
                      <textarea
                        class="field-input"
                        rows={5}
                        value={criteria()}
                        onInput={(e) => setCriteria(e.currentTarget.value)}
                        placeholder="写明任务目标、背景、需要确认或继续处理的事项…"
                      />
                    </label>
                    <Show when={options()?.model}>
                      <div class="vega-assist">
                        <button
                          type="button"
                          class="btn secondary"
                          disabled={busy() || !target()?.canVerify || !criteria().trim()}
                          onClick={organize}
                        >
                          用轻量模型整理（{options()?.model}）
                        </button>
                        <Show when={draft()}>
                          <span class="field-hint">已整理，可直接编辑后发送</span>
                        </Show>
                      </div>
                    </Show>
                  </Show>
                  <Show when={!props.source}>
                    <div class="vega-grid vega-filters">
                      <label class="field">
                        搜索任务
                        <input
                          class="field-input"
                          type="search"
                          maxlength={65}
                          placeholder="任务、来源、仓库、分支或编号"
                          value={query()}
                          onInput={(e) => {
                            setQuery(e.currentTarget.value);
                            resetSearch();
                          }}
                          onKeyDown={(e) => {
                            if (e.key === "Enter") void searchOlder();
                          }}
                        />
                      </label>
                      <label class="field">
                        状态
                        <select
                          class="field-input"
                          value={filter()}
                          onChange={(e) => {
                            setFilter(e.currentTarget.value);
                            resetSearch();
                          }}
                        >
                          <option value="all">全部</option>
                          <option value="done">已完成</option>
                          <option value="active">进行中 / 待处理</option>
                        </select>
                      </label>
                    </div>
                    <Show
                      when={filtered().length > 0}
                      fallback={
                        <p class="field-hint">
                          {query()
                            ? searched() && !searchPartial()
                              ? "没有匹配的任务。"
                              : "已载入任务没有匹配项。"
                            : "暂无可见任务。"}
                        </p>
                      }
                    >
                      <div class="vega-task-list" aria-label="Vega 任务">
                        <For each={filtered().slice(0, page())}>
                          {(t) => (
                            <button
                              class="vega-task"
                              type="button"
                              aria-pressed={selectedKey() === t.key ? "true" : "false"}
                              onClick={() => void preview(t)}
                            >
                              <strong>{t.title || "未命名任务"}</strong>
                              <span>{statusText[t.status] || "其他状态"}</span>
                              <small>
                                {t.targetName} · {t.source === "group" ? "群组" : "Bot"}
                                {t.repo ? ` · ${repoLabel(t.repo)}` : ""}
                                {branchLabel(t.branch, t.ref)
                                  ? ` (${branchLabel(t.branch, t.ref)})`
                                  : ""}
                              </small>
                              <small>
                                {reasons[t.reasonCode || ""] || "点击预览并接回"}
                              </small>
                            </button>
                          )}
                        </For>
                      </div>
                      <Show when={filtered().length > page()}>
                        <button
                          type="button"
                          class="btn secondary"
                          onClick={() => setPage((n) => n + 40)}
                        >
                          显示更多
                        </button>
                      </Show>
                    </Show>
                    <Show when={query().trim()}>
                      <button
                        type="button"
                        class="btn secondary"
                        disabled={searching()}
                        onClick={() => void searchOlder()}
                      >
                        {searching() ? "正在搜索 Vega…" : "在 Vega 搜索更多"}
                      </button>
                      <Show when={searchPartial()}>
                        <p role="status">无法查全 Vega 历史任务，仅显示可取回的记录。</p>
                      </Show>
                    </Show>
                    <Show when={loadingPreview()}>
                      <p role="status">正在读取交接预览…</p>
                    </Show>
                    <Show keyed when={receipt()}>
                      {(r) => (
                        <>
                          <Show when={r.repo || branchLabel(r.branch, r.ref) || r.sha}>
                            <p class="vega-note">
                              {[
                                r.repo ? `仓库：${repoLabel(r.repo)}` : "",
                                branchLabel(r.branch, r.ref)
                                  ? `分支：${branchLabel(r.branch, r.ref)}`
                                  : "",
                                r.sha ? `提交：${r.sha.slice(0, 12)}` : "",
                              ]
                                .filter(Boolean)
                                .join(" · ")}
                            </p>
                          </Show>
                          <Show when={r.conclusion}>
                            <strong>任务结论</strong>
                            <p class="vega-note">{r.conclusion}</p>
                          </Show>
                          <Show when={(r.remaining?.length || 0) + (r.unverified?.length || 0) > 0}>
                            <strong>待办与未验证项</strong>
                            <pre>{[...(r.remaining || []), ...(r.unverified || [])].join("\n")}</pre>
                          </Show>
                          <Show when={r.prompt || r.proof || r.evidence?.length}>
                            <details>
                              <summary>原始任务与执行详情</summary>
                              <pre>
                                {[
                                  r.prompt ? "原任务：\n" + r.prompt : "",
                                  r.proof ? "补充说明：\n" + r.proof : "",
                                  r.evidence?.length
                                    ? "执行证据：\n" + JSON.stringify(r.evidence, null, 2)
                                    : "",
                                ]
                                  .filter(Boolean)
                                  .join("\n\n")}
                              </pre>
                            </details>
                          </Show>
                          <p class="field-hint">
                            {cwd()
                              ? `本地工作目录：${cwd()}`
                              : "请选择要继续处理该任务的本地目录"}
                          </p>
                          <button
                            type="button"
                            class="btn secondary"
                            onClick={() =>
                              run(async () => {
                                const v = await open({ directory: true });
                                if (typeof v === "string") setCwd(v);
                              })
                            }
                          >
                            选择目录
                          </button>
                        </>
                      )}
                    </Show>
                  </Show>
                </fieldset>
                <Show when={error()}>
                  <p class="vega-error" role="alert">
                    {error()}
                  </p>
                </Show>
              </div>
              <div class="modal-foot">
                <Show when={busy()}>
                  <span role="status">处理中…</span>
                </Show>
                <button class="btn secondary" disabled={busy()} onClick={close}>
                  取消
                </button>
                <Show
                  when={props.source}
                  fallback={
                    <button
                      class="btn primary"
                      disabled={busy() || !receipt() || !cwd()}
                      onClick={take}
                    >
                      确认接回
                    </button>
                  }
                >
                  <button
                    class="btn primary"
                    disabled={busy() || !target()?.canVerify || !criteria().trim()}
                    onClick={send}
                  >
                    发送给 Vega
                  </button>
                </Show>
              </div>
            </section>
          </div>
        </Portal>
      </Show>
    </>
  );
}

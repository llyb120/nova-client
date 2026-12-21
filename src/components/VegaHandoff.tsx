import { createMemo, createSignal, For, Show } from "solid-js";
import { Portal } from "@solidjs/web";
import { open, confirm, message as notify } from "@tauri-apps/plugin-dialog";
import { api } from "../ipc";
import { openThread, refreshThreads } from "../store";
import { localDesktop, refreshVega, vegaAvailable, vegaCatalog, type VegaTask, type VegaTarget } from "../vegaAvailability";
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
  worktree?: boolean;
  payload?: { sha: string; ref: string; criteria: string };
  preview?: Receipt;
};
type Options = { model: string; links: Job[] };
type Task = { taskId: string; title: string; status: string };
type Receipt = Task & {
  repo: string;
  ref: string;
  sha: string;
  files: string[];
  bytes: number;
  digest: string;
  conclusion: string;
  proof: string;
  evidence: unknown[];
  remaining: string[];
  unverified: string[];
};
type Draft = {
  checks: string[];
  executorName?: string;
  executor?: string;
  stage: string;
  model: string;
  criteria: string;
  before: {
    head: string;
    repo: string;
    files: { path: string; status: string; allowed: boolean; diff: string }[];
  };
};
const action = api.vega;
const statusText: Record<string,string> = {done:"已完成",completed:"已完成",waiting:"待收尾",stopped:"已停止",running:"进行中",approval:"待批准",failed:"失败",queued:"排队中",pending:"等待中",cancelled:"已取消",sealed:"已接回"};
const reasons: Record<string,string> = {group_unsupported:"此群组尚无可用的验收路径",group_no_executor:"群组没有可验收此仓库的 Bot",group_ambiguous:"此群有多个可用验收 Bot，请直接选一个 Bot",workspace_unavailable:"未找到已关联的可用 Git 仓库",not_manageable:"当前账号没有操作权限",task_running:"任务仍在运行，不能接回",task_ineligible:"当前任务不可接回",approval_required:"需要在 Vega 处理待批准操作",already_taken:"已接回",no_verifier:"群组未配置匹配此仓库的验收人",ambiguous_group:"此群有多个可用验收 Bot，请直接选一个 Bot",no_repository:"未关联仓库"};
function repoLabel(url?: string) {
  if (!url) return "";
  if (/^https:\/\//i.test(url)) {
    try {const u = new URL(url);return u.host + u.pathname;} catch {return "仓库地址无效";}
  }
  if (/^git@[\w.-]+:[\w./-]+$/i.test(url)) return url.slice(4).replace(":", "/");
  return "本地仓库";
}
const errorText = (e: unknown) => {
  const txt = String(e);
  if (/ENOENT|no such file|not a git repository/i.test(txt)) return "未找到可用 Git 仓库。请核对任务关联的仓库或重新选择本地仓库。";
  return txt.replace(/^Error:\s*/, "").slice(0,260);
};


type HandoffProps = { source?: string; project?: string };
export function VegaHandoff(props: HandoffProps) {
  return <Show when={localDesktop() && vegaAvailable()}><HandoffPanel {...props} /></Show>;
}

function HandoffPanel(props: HandoffProps) {
  const [visible, setVisible] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");
  const [options, setOptions] = createSignal<Options>();
  const [selectedKey, setSelectedKey] = createSignal("");
  const [query, setQuery] = createSignal("");
  const [remote, setRemote] = createSignal<{snapshot: ReturnType<typeof vegaCatalog>; tasks: VegaTask[]}>();
  const [searching,setSearching] = createSignal(false);
  const [searched,setSearched]=createSignal(false);
  const [searchPartial,setSearchPartial]=createSignal(false);
  let searchEpoch=0;
  const [filter, setFilter] = createSignal("all");
  const [page, setPage] = createSignal(40);
  const [loadingPreview, setLoadingPreview] = createSignal(false);
  let epoch = 0;
  let previewEpoch = 0;
  let trigger: HTMLButtonElement | undefined;
  let dialog: HTMLElement | undefined;
  const allTasks = createMemo(() => {
    const keys=new Map(vegaCatalog().tasks.map(t=>[t.key,t]));
    for (const t of remote()?.snapshot === vegaCatalog() ? remote()!.tasks : []) keys.set(t.key,t);
    return [...keys.values()];
  });
  const eligible = (t?: VegaTask) => !!(t && (t.canTake || t.canPreview));
  const task = () => allTasks().find(t => t.key === selectedKey());
  const target = () => vegaCatalog().targets.find(t => t.key === selectedKey());
  const filtered = createMemo(() => {
    const q = query().trim().toLocaleLowerCase();
    return allTasks().filter(t =>
      (filter() === "all" || (filter() === "done" ? ["done","completed"].includes(t.status) : eligible(t))) &&
      (!q || [t.title,t.targetName,t.taskId,t.repo,t.ref,t.sha,statusText[t.status],t.summary].some(x => x?.toLocaleLowerCase().includes(q))));
  });
  const targets = createMemo(() => [...vegaCatalog().targets].sort((a,b) =>
    Number(b.canVerify)-Number(a.canVerify) || a.name.localeCompare(b.name) || a.key.localeCompare(b.key)));
  const label = (item: VegaTarget) => {
    const kind = item.type === "group" ? "群组" : "Bot";
    const collision = targets().filter(t => t.name === item.name && t.type === item.type).length > 1;
    const detail = collision ? ` · ${item.route.server} / ${item.route.target.slice(-6)}` : "";
    return `${item.name} · ${kind}${detail}${item.canVerify ? "" : "（不可送验）"}`;
  };
  const [receipt, setReceipt] = createSignal<Receipt>();
  const [cwd, setCwd] = createSignal("");
  const [worktree, setWorktree] = createSignal<boolean>();
  const [draft, setDraft] = createSignal<Draft>();
  const [criteria, setCriteria] = createSignal("");
  const [ref, setRef] = createSignal("");
  const [message, setMessage] = createSignal("");
  const [selected, setSelected] = createSignal<string[]>([]);
  const title = () => (props.source ? "交给 Vega 验证" : "从 Vega 接回");
  const context = () => {
    const item = props.source ? target() : task();
    if (!item) throw Error("选择已失效，请重新选择");
    return {...item.route,source:props.source};
  };
  const clearPreview = () => {
    ++previewEpoch;
    setLoadingPreview(false);
    setDraft(undefined);
    setReceipt(undefined);
    setWorktree(undefined);
    setSelected([]);
    setCwd("");
    setError("");
  };
  function resetSearch() {
    ++searchEpoch;
    clearPreview();setSelectedKey("");setRemote(undefined);setSearching(false);setSearched(false);setSearchPartial(false);setPage(40);
  }
  async function searchOlder() {
    const q=query().trim();
    if(!q || searching()) return;
    const current=++searchEpoch;
    const exportView=vegaCatalog();
    setSearching(true);
    setSearchPartial(false);
    try {
      const r=await action<{tasks:VegaTask[];partial:boolean}>("catalog_search",{query:q,status:filter()});
      if(current!==searchEpoch || vegaCatalog()!==exportView) return;
      setRemote({snapshot:exportView,tasks:r.tasks});setSearchPartial(r.partial);
    } catch {
      if(current===searchEpoch) setSearchPartial(true);
    } finally {
      if(current===searchEpoch) {setSearching(false);setSearched(true);}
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
    setMessage("");
    setOptions(undefined);
    setBusy(false);
    setVisible(true);
    const current = epoch;
    queueMicrotask(() => dialog?.querySelector<HTMLElement>(props.source ? "select" : "input[type=search]")?.focus());
    void action<Options>("options").then(o => {if(current === epoch) setOptions(o)}).catch(() => {});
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
      setRef("refs/heads/nova/verify-" + d.stage.slice(0, 12));
      setSelected([]);
    });
  const send = () =>
    run(async () => {
      const d = draft()!;
      const files = selected().length
        ? "提交整个文件（含已暂存和未暂存改动）\n" + selected().join("\n") + "\n" + message()
        : "只使用已有提交，不包含本地修改";
      if (
        !(await confirm(
          files +
            "\n\n推送并送验给 " + (target() ? label(target()!) : "已选目的地") +
            (d.executor ? "\n验收 Bot：" + (d.executorName || "已授权 Bot") + " · " + d.executor.slice(-6) : "") + "\n" +
            repoLabel(d.before.repo) +
            "\n" +
            ref() +
            "\n" +
            d.before.head +
            "\nVega 验收命令\n" +
            d.checks.join("\n") +
            "\n\n" +
            criteria(),
          { title: title(), kind: "warning" },
        ))
      )
        return;
      setDraft(undefined);
      await finish(
        await action<Job>("verify", {
          ...context(),
          stage: d.stage,
          criteria: criteria(),
          ref: ref(),
          selected: selected(),
          message: message(),
        }),
      );
    });
  async function preview(item: VegaTask) {
    setSelectedKey(item.key);
    clearPreview();
    if (!(item.canPreview ?? item.canTake)) return;
    const current = previewEpoch;
    setLoadingPreview(true);
    try {
      const r = await action<{receipt:Receipt;matchedLocal?:string}>("preview", {...item.route,taskId:item.taskId,localProject:props.project});
      if (current !== previewEpoch || task()?.key !== item.key) return;
      setReceipt(r.receipt);
      setCwd(r.matchedLocal || "");
    } catch (e) {
      if (current === previewEpoch) setError(errorText(e));
    } finally {
      if (current === previewEpoch) setLoadingPreview(false);
    }
  }
  const take = () =>
    run(async () => {
      const r = receipt()!;
      if (
        !(await confirm(
          "封存 Vega 任务 " +
            r.taskId +
            "，在" +
            (worktree() ? "新 worktree" : "所选目录（必要时分离 HEAD）") +
            "继续？\n" +
            repoLabel(r.repo) +
            "\n" +
            r.sha +
            "\n只应用已预览的补丁，不执行外部操作。",
          { title: title(), kind: "warning" },
        ))
      )
        return;
      await finish(await action<Job>("take", { ...context(), preview: r, worktree: worktree(), cwd: cwd() }));
    });
  const retry = (job: Job) =>
    run(async () => {
      if (
        await confirm(
          "使用原请求号继续确认，不重新提交或推送。\n" +
            repoLabel(job.preview?.repo) +
            "\n" +
            (job.payload?.sha || job.preview?.sha) +
            "\n" +
            (job.preview ? (job.worktree ? "新 worktree" : "当前目录") : ""),
          { title: "恢复 Vega 交接" },
        )
      ) {
        await finish(await action<Job>("retry", { id: job.id }));
      }
    });
  return (
    <>
      <button ref={trigger} type="button" class="vega-trigger" onClick={start} title={title()} aria-label={title()}>
        {props.source ? <IconSend size={14} /> : <IconDownload size={14} />}<span>{title()}</span>
      </button>
      <Show when={visible()}>
        <Portal>
          <div
            class="modal-backdrop"
            onMouseDown={(e) => {
              if (!busy() && e.target === e.currentTarget) close();
            }}
          >
            <section ref={dialog} class="modal vega-dialog" role="dialog" aria-label={title()} aria-modal="true"
              onKeyDown={e => {
                if (e.key === "Escape" && !busy()) {e.preventDefault(); close();}
                if (e.key !== "Tab") return;
                const nodes = Array.from(e.currentTarget.querySelectorAll<HTMLElement>("button:not(:disabled),input:not(:disabled),select:not(:disabled),textarea:not(:disabled),summary")).filter(el=>el.offsetParent !== null && !el.closest("fieldset:disabled"));
                const first=nodes[0], last=nodes.at(-1);
                if (e.shiftKey && document.activeElement===first) {e.preventDefault();last?.focus();}
                if (!e.shiftKey && document.activeElement===last) {e.preventDefault();first?.focus();}
              }}>
              <div class="modal-head">
                <strong>{title()}</strong>
                <button class="icon-btn" aria-label="关闭" disabled={busy()} onClick={close}>
                  <IconX size={16} />
                </button>
              </div>
              <div class="modal-body">
                <For
                  each={options()
                    ?.links.filter((j) => (props.source ? j.source === props.source || j.stage === props.source : j.preview))
                    .slice(0, 12)}
                >
                  {(j) => (
                    <details class="vega-note">
                      <summary>
                        {j.taskId || j.preview?.title || j.id.slice(0, 8)} ·{" "}
                        {
                          (
                            {
                              sending: "派单待确认",
                              pending: "验收中",
                              reported: "已有验收报告",
                              invalid: "回执无效",
                              taking: "接回待确认",
                              taken: "已接回",
                            } as Record<string, string>
                          )[j.state]
                        }
                      </summary>
                      <pre>{j.error ? errorText(j.error) : j.result || j.payload?.sha || j.preview?.sha}</pre>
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
                          下载验证日志
                        </button>
                      </Show>
                      <Show when={j.stage || j.thread}>
                        <button class="btn secondary" disabled={busy()} onClick={() => run(() => finish(j))}>
                          打开会话
                        </button>
                      </Show>
                    </details>
                  )}
                </For>
                <Show when={vegaCatalog().status !== "ready"}>
                  <p class="vega-note" role="status">
                    {vegaCatalog().status === "loading" ? "正在加载 Vega…" : vegaCatalog().status === "stale" ? "显示上次结果，正在更新…" : vegaCatalog().status === "partial" ? "部分 Vega 结果不可用。重新聚焦窗口或稍后刷新。" : "没有已连接的 Vega。"}
                  </p>
                </Show>
                <fieldset disabled={busy()}>
                  <Show when={props.source}>
                    <label class="field">
                      验收目的地
                      <select class="field-input" value={selectedKey()} onChange={e => {setSelectedKey(e.currentTarget.value);clearPreview();}}>
                        <option value="">选择群组或 Bot</option>
                        <For each={targets()}>{t => <option value={t.key}>{label(t)}</option>}</For>
                      </select>
                    </label>
                    <Show when={target()}>
                      <p class="field-hint">{target()?.canVerify ? target()?.executorName ? `验收人：${target()?.executorName}` : repoLabel(target()?.repo) : reasons[target()?.reasonCode || ""] || "当前账号无权向该目的地送验"}</p>
                    </Show>
                    <p class="vega-note">
                      轻量 Stage · {options()?.model || "请先在设置 → 场景模型选择轻量 Lyra 模型"}
                      <br />
                      只发送你确认的验收清单和版本信息。不会在本地运行验收。
                    </p>
                    <label class="field">
                      任务目标与验收条件
                      <textarea
                        class="field-input"
                        rows={5}
                        value={criteria()}
                        onInput={(e) => setCriteria(e.currentTarget.value)}
                        placeholder="预期行为、环境、不能破坏的功能…"
                      />
                    </label>
                    <Show when={draft()} keyed>
                      {(d) => (
                        <>
                          <p>
                            仓库 · {repoLabel(d.before.repo)}
                            <br />
                            {d.before.head}
                          </p>
                          <Show when={d.executor}><p>验收 Bot：{d.executorName || "已授权 Bot"} · {d.executor?.slice(-6)}</p></Show>
                          <p>Vega 验收命令</p>
                          <pre>{d.checks.join("\n")}</pre>
                          <label class="field">
                            推送目标分支
                            <input class="field-input" value={ref()} onInput={(e) => setRef(e.currentTarget.value)} />
                          </label>
                          <p>只提交勾选文件的全部本地改动。未勾选时送验当前 HEAD。</p>
                          <For each={d.before.files}>
                            {(f) => (
                              <div class="vega-file">
                                <label>
                                  <input
                                    type="checkbox"
                                    disabled={!f.allowed}
                                    checked={selected().includes(f.path)}
                                    onChange={(e) =>
                                      setSelected(
                                        e.currentTarget.checked
                                          ? [...selected(), f.path]
                                          : selected().filter((p) => p !== f.path),
                                      )
                                    }
                                  />{" "}
                                  {f.status} · {f.path}
                                </label>
                                <details>
                                  <summary>差异预览（最多 12000 字）</summary>
                                  <pre>{f.diff}</pre>
                                </details>
                              </div>
                            )}
                          </For>
                          <Show when={selected().length}>
                            <label class="field">
                              提交说明
                              <input
                                class="field-input"
                                value={message()}
                                onInput={(e) => setMessage(e.currentTarget.value)}
                              />
                            </label>
                          </Show>
                        </>
                      )}
                    </Show>
                  </Show>
                  <Show when={!props.source}>
                    <div class="vega-grid vega-filters">
                      <label class="field">搜索任务
                        <input class="field-input" type="search" maxlength={65} placeholder="任务、来源、仓库或编号" value={query()}
                          onInput={e => {setQuery(e.currentTarget.value);resetSearch();}} onKeyDown={e => {if(e.key==="Enter") void searchOlder();}} />
                      </label>
                      <label class="field">状态
                        <select class="field-input" value={filter()} onChange={e => {setFilter(e.currentTarget.value);resetSearch();}}>
                          <option value="all">全部</option><option value="ready">可接回</option><option value="done">已完成</option>
                        </select>
                      </label>
                    </div>
                    <Show when={filtered().length > 0} fallback={<p class="field-hint">{query() ? searched() && !searchPartial() ? "没有匹配的任务。" : "已载入任务没有匹配项。" : "暂无可见任务。"}</p>}>
                      <div class="vega-task-list" aria-label="Vega 任务">
                        <For each={filtered().slice(0,page())}>{t =>
                          <button class="vega-task" type="button" aria-pressed={selectedKey()===t.key?"true":"false"} onClick={() => void preview(t)}>
                            <strong>{t.title || "未命名任务"}</strong><span>{statusText[t.status] || "其他状态"}</span>
                            <small>{t.targetName} · {t.source === "group" ? "群组" : "Bot"}{t.repo ? ` · ${repoLabel(t.repo)}` : ""}</small>
                            <small>{t.canTake ? "可接回" : t.canPreview ? "可预览接回" : reasons[t.reasonCode || ""] || "仅可查看"}</small>
                          </button>
                        }</For>
                      </div>
                      <Show when={filtered().length > page()}><button type="button" class="btn secondary" onClick={() => setPage(n=>n+40)}>显示更多</button></Show>
                    </Show>
                    <Show when={query().trim()}>
                      <button type="button" class="btn secondary" disabled={searching()} onClick={() => void searchOlder()}>{searching() ? "正在搜索 Vega…" : "在 Vega 搜索更多"}</button>
                      <Show when={searchPartial()}><p role="status">无法查全 Vega 历史任务，仅显示可取回的记录。</p></Show>
                    </Show>
                    <Show when={task()}>
                      <p class="vega-note">{[repoLabel(task()?.repo),task()?.ref,task()?.sha].filter(Boolean).join(" · ")}<Show when={task()?.summary}><br />{task()?.summary}</Show></p>
                    </Show>
                    <Show when={loadingPreview()}><p role="status">正在读取交接预览…</p></Show>
                    <Show keyed when={receipt()}>
                      {(r) => (
                        <>
                          <p>
                            {repoLabel(r.repo)} · {r.ref}
                            <br />
                            {r.sha}
                          </p>
                          <p class="vega-note">{r.conclusion}</p>
                          <strong>待办与未验证项</strong>
                          <pre>{[...r.remaining, ...r.unverified].join("\n") || "未记录，请核对交付结果。"}</pre>
                          <details>
                            <summary>验证证据与交接产物 · {r.bytes} B</summary>
                            <pre>
                              {[r.proof, JSON.stringify(r.evidence, null, 2), r.files.join("\n"), r.digest].join("\n")}
                            </pre>
                          </details>
                          <p class="field-hint">{cwd() ? "已匹配本地仓库" : "未找到唯一匹配的本地仓库，请选择同一 origin 的克隆。"}{cwd() ? `：${repoLabel(r.repo)}` : ""}</p>
                          <button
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
                          <div class="vega-grid">
                            <label>
                              <input
                                type="radio"
                                name="vega-mode"
                                checked={worktree() === true}
                                onChange={() => setWorktree(true)}
                              />{" "}
                              新建独立 worktree
                            </label>
                            <label>
                              <input
                                type="radio"
                                name="vega-mode"
                                checked={worktree() === false}
                                onChange={() => setWorktree(false)}
                              />{" "}
                              使用当前工作区
                            </label>
                          </div>
                          <p class="field-hint">确认后封存原任务。当前工作区有改动时会阻止接回，不会自动切换方案。</p>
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
                      disabled={busy() || !eligible(task()) || !receipt() || worktree() === undefined || !cwd()}
                      onClick={take}
                    >
                      确认接回
                    </button>
                  }
                >
                  <button
                    class="btn primary"
                    disabled={
                      busy() ||
                      !target()?.canVerify ||
                      !options()?.model ||
                      !criteria().trim() ||
                      (!!draft() && (!ref() || (!!selected().length && !message().trim())))
                    }
                    onClick={() => (draft() ? send() : organize())}
                  >
                    {draft() ? (selected().length ? "确认提交、推送并送验" : "确认推送并送验") : "新建 Stage 并整理清单"}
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

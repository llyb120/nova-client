import { createSignal, For, Show } from "solid-js";
import { Portal } from "@solidjs/web";
import { open, confirm, message as notify } from "@tauri-apps/plugin-dialog";
import { api } from "../ipc";
import { openThread, refreshThreads } from "../store";
import { localDesktop, vegaAvailable } from "../vegaAvailability";
import { IconX } from "./icons";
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
  cwd: string;
  worktree?: boolean;
  payload?: { sha: string; ref: string; criteria: string };
  preview?: Receipt;
};
type Options = { servers: string[]; model: string; links: Job[] };
type Target = { id: string; name: string; type: string };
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
  stage: string;
  model: string;
  criteria: string;
  before: {
    head: string;
    repo: string;
    cwd: string;
    files: { path: string; status: string; allowed: boolean; diff: string }[];
  };
};
const action = api.vega;

type HandoffProps = { source?: string; project?: string };
export function VegaHandoff(props: HandoffProps) {
  return <Show when={localDesktop() && vegaAvailable()}><HandoffPanel {...props} /></Show>;
}

function HandoffPanel(props: HandoffProps) {
  const [visible, setVisible] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");
  const [options, setOptions] = createSignal<Options>();
  const [server, setServer] = createSignal("");
  const [endpoint, setEndpoint] = createSignal("");
  const [targets, setTargets] = createSignal<Target[]>([]);
  const [target, setTarget] = createSignal("");
  const [tasks, setTasks] = createSignal<Task[]>([]);
  const [cursor, setCursor] = createSignal("");
  const [receipt, setReceipt] = createSignal<Receipt>();
  const [cwd, setCwd] = createSignal("");
  const [worktree, setWorktree] = createSignal<boolean>();
  const [draft, setDraft] = createSignal<Draft>();
  const [criteria, setCriteria] = createSignal("");
  const [ref, setRef] = createSignal("");
  const [message, setMessage] = createSignal("");
  const [selected, setSelected] = createSignal<string[]>([]);
  const title = () => (props.source ? "交给 Vega 验证" : "从 Vega 接回");
  const context = () => ({ server: server(), endpoint: endpoint(), target: target(), source: props.source });
  const reset = () => {
    setTasks([]);
    setCursor("");
    setDraft(undefined);
    setReceipt(undefined);
    setWorktree(undefined);
    setSelected([]);
  };
  async function run(fn: () => Promise<void>) {
    if (busy()) return;
    setBusy(true);
    setError("");
    try {
      await fn();
    } catch (e) {
      setError(String(e));
      await action<Options>("options")
        .then((o) => setOptions(o))
        .catch(() => {});
    } finally {
      setBusy(false);
    }
  }
  async function connect(name: string) {
    reset();
    setTargets([]);
    setTarget("");
    setServer(name);
    if (!name) return;
    const r = await action<{ endpoint: string; targets: Target[] }>("targets", { server: name });
    setEndpoint(r.endpoint);
    setTargets(r.targets.filter((t) => t.type === "employee"));
  }
  async function load(id: string, more = false) {
    if (!more) reset();
    setTarget(id);
    if (!id || props.source) return;
    const r = await action<{ tasks: Task[]; cursor?: string }>("tasks", {
      ...context(),
      target: id,
      cursor: more ? cursor() : "",
    });
    setTasks((prev) => (more ? [...prev, ...r.tasks] : r.tasks));
    setCursor(r.cursor || "");
  }
  const start = () =>
    run(async () => {
      setVisible(true);
      reset();
      setServer("");
      setTarget("");
      setTargets([]);
      setCwd(props.project || "");
      setCriteria("");
      setMessage("");
      const o = await action<Options>("options");
      setOptions(o);
      if (o.servers.length === 1) await connect(o.servers[0]);
    });
  async function finish(j: Job) {
    const id = j.thread || j.stage;
    if (!id) throw Error("没有关联会话");
    await refreshThreads();
    await openThread(id);
    setVisible(false);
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
            "\n\n推送并送验\n" +
            d.before.repo +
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
  const preview = (taskId: string) =>
    run(async () => {
      setReceipt(undefined);
      setWorktree(undefined);
      setReceipt(await action<Receipt>("preview", { ...context(), taskId }));
    });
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
            cwd() +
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
            job.cwd +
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
      <button type="button" class="vega-trigger" onClick={start}>
        {title()}
      </button>
      <Show when={visible()}>
        <Portal>
          <div
            class="modal-backdrop"
            onMouseDown={(e) => {
              if (!busy() && e.target === e.currentTarget) setVisible(false);
            }}
          >
            <section class="modal vega-dialog" role="dialog" aria-label={title()} aria-modal="true">
              <div class="modal-head">
                <strong>{title()}</strong>
                <button class="icon-btn" aria-label="关闭" disabled={busy()} onClick={() => setVisible(false)}>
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
                      <pre>{j.error || j.result || j.payload?.sha || j.preview?.sha}</pre>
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
                <Show when={options() && !options()?.servers.length}>
                  <p>请先在 Nova 的 Lyra 设置中配置已授权的 Vega HTTP MCP。</p>
                </Show>
                <fieldset disabled={busy()}>
                  <div class="vega-grid">
                    <label class="field">
                      MCP 连接
                      <select
                        class="field-input"
                        value={server()}
                        onChange={(e) => {
                          const v = e.currentTarget.value;
                          void run(() => connect(v));
                        }}
                      >
                        <option value="">选择连接</option>
                        <For each={options()?.servers}>{(s) => <option value={s}>{s}</option>}</For>
                      </select>
                    </label>
                    <label class="field">
                      Vega Bot
                      <select
                        class="field-input"
                        value={target()}
                        onChange={(e) => {
                          const v = e.currentTarget.value;
                          void run(() => load(v));
                        }}
                      >
                        <option value="">选择目标</option>
                        <For each={targets()}>
                          {(t) => (
                            <option value={t.id}>
                              {t.name} · {t.id.slice(-6)}
                            </option>
                          )}
                        </For>
                      </select>
                    </label>
                  </div>
                  <Show when={props.source}>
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
                            origin · {d.before.repo}
                            <br />
                            {d.before.cwd}
                            <br />
                            {d.before.head}
                          </p>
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
                  <Show when={!props.source && target()}>
                    <label class="field">
                      可见任务
                      <select
                        class="field-input"
                        value={receipt()?.taskId || ""}
                        onChange={(e) => {
                          const id = e.currentTarget.value;
                          if (id) void preview(id);
                          else setReceipt(undefined);
                        }}
                      >
                        <option value="">选择待收尾任务</option>
                        <For each={tasks()}>
                          {(t) => (
                            <option value={t.taskId}>
                              {t.title} · {t.status} · {t.taskId.slice(-6)}
                            </option>
                          )}
                        </For>
                      </select>
                    </label>
                    <Show when={cursor()}>
                      <button class="btn secondary" onClick={() => run(() => load(target(), true))}>
                        更多任务
                      </button>
                    </Show>
                    <Show keyed when={receipt()}>
                      {(r) => (
                        <>
                          <p>
                            {r.repo} · {r.ref}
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
                          <label class="field">
                            本地仓库
                            <input class="field-input" value={cwd()} onInput={(e) => setCwd(e.currentTarget.value)} />
                          </label>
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
                <button class="btn secondary" disabled={busy()} onClick={() => setVisible(false)}>
                  取消
                </button>
                <Show
                  when={props.source}
                  fallback={
                    <button
                      class="btn primary"
                      disabled={busy() || !receipt() || worktree() === undefined || !cwd()}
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
                      !target() ||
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

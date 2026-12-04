import { createEffect, createSignal, For, onCleanup, onSettled, Show } from "solid-js";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { jianpuFocus, setFocusRouteId, setJianpuFocus } from "../knowledgeGraph";
import { openThread, setView, state } from "../store";
import "./JianpuView.css";
import { TitleBarPortal } from "./TitleBar";

type Summary = { id: string; startedAt: number; endedAt: number; steps: number; apps: string[]; state: "recorded" | "learning" | "learned"; learnThread: string | null; routes: string[] };
type Step = {
  at: number;
  kind: string;
  app: string;
  title: string;
  image?: string;
  x?: number;
  y?: number;
  toX?: number;
  toY?: number;
  text?: string;
  value?: string;
  key?: string;
  amount?: number;
  controlRole?: string;
  controlName?: string;
  automationId?: string;
};
type Detail = Summary & { stepList: Step[]; dir: string };

const STATE = { recorded: "未学习", learning: "学习中", learned: "已学习" } as const;
const KIND: Record<string, string> = { click: "点击", double_click: "双击", right_click: "右键", middle_click: "中键", drag: "拖拽", scroll: "滚动", type: "输入", key: "按键" };
const SCROLL: Record<string, string> = { up: "向上", down: "向下", left: "向左", right: "向右" };
const seconds = (ms: number) => (ms / 1000).toFixed(1) + "s";

function describe(step: Step) {
  if (step.kind === "type") return step.value && step.value !== step.text ? `「${step.text ?? ""}」 → 输入框内容「${step.value}」` : `「${step.value ?? step.text ?? ""}」`;
  if (step.kind === "key") return step.key ?? "";
  if (step.kind === "scroll") return `${SCROLL[step.key ?? ""] ?? step.key} ${step.amount ?? 0} 格`;
  if (step.kind === "drag") return `(${step.x}, ${step.y}) → (${step.toX}, ${step.toY})`;
  const anchor = step.controlName
    ? `${step.controlRole ? `${step.controlRole} ` : ""}「${step.controlName}」`
    : step.controlRole ?? "";
  const coords = step.x == null ? "" : `(${step.x}, ${step.y})`;
  return anchor && coords ? `${anchor} ${coords}` : anchor || coords;
}

/** True lazy click-screenshot loader using IntersectionObserver so long recordings do not burst
 *  N parallel `jianpu_image` IPC reads on open. Plain signals avoid App-level <Suspense> blanking. */
function Shot(props: { id: string; name: string }) {
  const [src, setSrc] = createSignal("");
  const [visible, setVisible] = createSignal(typeof IntersectionObserver === "undefined");
  let container: HTMLDivElement | undefined;

  onSettled(() => {
    if (visible() || !container || typeof IntersectionObserver === "undefined") return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setVisible(true);
          observer.disconnect();
        }
      },
      { rootMargin: "240px 0px" },
    );
    observer.observe(container);
    onCleanup(() => observer.disconnect());
  });

  createEffect(() => [visible(), props.id, props.name] as const, ([isVisible, id, name]) => {
    if (!isVisible) return;
    let active = true;
    void invoke<string>("jianpu_image", { id, name }).then(
      (value) => { if (active) setSrc(value); },
      () => { if (active) setSrc(""); },
    );
    return () => { active = false; };
  });

  return (
    <div ref={container} class="jianpu-shot-slot" style={{ "min-height": src() ? undefined : "120px" }}>
      <Show when={src()}>
        <img class="jianpu-shot" src={src()} alt={`点击截图 ${props.name}`} loading="lazy" />
      </Show>
    </div>
  );
}

export default function JianpuView() {
  // Signals keep the previous recording on screen until the next one has loaded (no Suspense flash).
  const [list, setList] = createSignal<Summary[]>([]);
  const [selected, setSelected] = createSignal("");
  const [detail, setDetail] = createSignal<Detail | null>(null);
  const refetch = () => invoke<Summary[]>("jianpu_list").then(setList, () => {});
  const reloadDetail = () => {
    const id = selected();
    if (!id) return setDetail(null);
    void invoke<Detail>("jianpu_get", { id }).then(d => { if (selected() === id) setDetail(d); }, () => setDetail(null));
  };
  void refetch();
  createEffect(selected, () => { reloadDetail(); });
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal("");
  const [recording, setRecording] = createSignal(false);

  createEffect(() => [jianpuFocus(), selected(), list()[0]?.id] as const, ([focus, current, first]) => {
    if (focus) { setSelected(focus); setJianpuFocus(""); }
    else if (!current && first) setSelected(first);
  });
  onSettled(() => {
    void invoke<{ recording: boolean }>("jianpu_status").then(s => setRecording(s.recording)).catch(() => {});
    const off = listen<{ recording: boolean }>("jianpu:changed", event => {
      setRecording(event.payload.recording);
      void refetch();
      reloadDetail();
    });
    return () => { void off.then(fn => fn()); };
  });

  const act = async (work: () => Promise<unknown>) => {
    setBusy(true); setError("");
    try { await work(); } catch (e) { setError(String(e)); }
    setBusy(false);
    void refetch(); reloadDetail();
  };
  const learn = (id: string) => act(async () => { await openThread(await invoke<string>("jianpu_learn", { id })); });
  const remove = (id: string) => {
    if (!confirm("删除这段剑谱及其截图？已存进知识图谱的路径不受影响。")) return;
    void act(async () => { await invoke("jianpu_delete", { id }); setSelected(""); });
  };
  const showRoute = (id: string) => { setFocusRouteId(id); setView("knowledge"); };

  return <main class="jianpu-page">
    <TitleBarPortal><header class="jianpu-header">
      <div><h1>剑谱</h1><p>你演示的桌面操作，交给 AI 整理成知识图谱路径；打字内容按原文保存在本机。</p></div>
      <div class="jianpu-header-actions">
        <Show when={state.settings?.knowledgeGraphEnabled}>
          <button class="btn" onClick={() => setView("knowledge")}>← 知识图谱</button>
        </Show>
        <button class={["btn", { "jianpu-rec": recording() }]} disabled={busy()} onClick={() => void act(() => invoke("jianpu_toggle"))}>
          {recording() ? "■ 停止录制" : "● 开始录制"}
        </button>
      </div>
    </header></TitleBarPortal>
    <Show when={error()}><p class="jianpu-error" role="alert">{error()}</p></Show>
    <div class="jianpu-body">
      <aside class="jianpu-list">
        <For each={list()} fallback={<p class="jianpu-empty">还没有剑谱。在任意应用里按 {state.settings?.jianpuShortcut || "Alt+R"}，或在 Butterfly 面板「星海」里点「剑谱录制」开始，演示完再按一次停止。</p>}>
          {item => <button class={["jianpu-item", { active: selected() === item.id }]} onClick={() => setSelected(item.id)}>
            <strong>{item.apps.join("、") || "未录到应用"}</strong>
            <small>{new Date(item.startedAt).toLocaleString()} · {item.steps} 步 · <span class={`jianpu-state ${item.state}`}>{STATE[item.state]}</span></small>
          </button>}
        </For>
      </aside>
      <section class="jianpu-detail">
        <Show when={detail()} fallback={<p class="jianpu-empty">选择左侧的一段剑谱查看。</p>}>{d => <>
          <div class="jianpu-actions">
            <button class="btn primary" disabled={busy() || !d().steps} onClick={() => void learn(d().id)}>{d().state === "recorded" ? "交给 AI 学习" : "重新学习"}</button>
            <Show when={d().learnThread}>{thread => <button class="btn" onClick={() => void openThread(thread())}>打开整理会话</button>}</Show>
            <button class="btn" onClick={() => void invoke("open_in_explorer", { path: d().dir })}>打开文件夹</button>
            <button class="btn danger" disabled={busy()} onClick={() => remove(d().id)}>删除</button>
          </div>
          <Show when={d().routes.length}>
            <div class="jianpu-routes"><strong>已存进图谱的路径</strong>
              <Show when={state.settings?.knowledgeGraphEnabled} fallback={<span>{d().routes.length} 条（在「设置 → 高级」打开知识图谱后可查看）</span>}>
                <For each={d().routes}>{(id, i) => <button class="btn" onClick={() => showRoute(id)}>路径 {i() + 1}</button>}</For>
              </Show>
            </div>
          </Show>
          <ol class="jianpu-steps">
            <For each={d().stepList}>{step => <li>
              <div class="jianpu-step-head"><span class="jianpu-kind">{KIND[step.kind] ?? step.kind}</span><span>{describe(step)}</span>
                <small>{seconds(step.at)} · {step.app}{step.title ? " · " + step.title : ""}</small></div>
              <Show when={step.image}>{name => <Shot id={d().id} name={name()} />}</Show>
            </li>}</For>
          </ol>
        </>}</Show>
      </section>
    </div>
  </main>;
}

import { createEffect, createMemo, createSignal, createStore, For, onSettled, Show } from "solid-js";
import { Portal } from "@solidjs/web";
import {
  advisorPicked,
  advisorSlots,
  advisorStages,
  clearNewSessionDelegateDraft,
  clearSessionDelegateConfig,
  cloneStages,
  cloneTargets,
  createBlankStage,
  createBlankTarget,
  createBuiltInDelegateTemplates,
  delegateState,
  deleteDelegatePreset,
  detectPreferredGptModel,
  getNewSessionDelegateDraft,
  getSessionDelegateConfig,
  hasStickyTargetSession,
  isPendingDelegateThreadId,
  normalizeTargetAlias,
  refreshDelegateSnapshot,
  resetDelegateTargetSession,
  saveDelegatePreset,
  setNewSessionDelegateDraft,
  setSessionDelegateConfig,
  shareAdvisorSession,
  terminalAdvisorPick,
  shortModelLabel,
  type DelegatePreset,
  type DelegateRunnerKind,
  type DelegateStage,
  type DelegateTarget,
  type DelegateTargetMode,
} from "../orchestrator";
import { acpVariants } from "../modelEfforts";
import { setShortcutCaptureActive } from "../sessionShortcuts";
import {
  ensureModelOptions,
  modelChoices,
  refreshAntigravityAccounts,
  showToast,
  state,
} from "../store";
import type { AgentKind } from "../types";
import { ModelPicker } from "./ConfigSelects";
import { IconOrchestrator, IconPlus, IconX } from "./icons";
import "./SessionDelegateBar.css";

export interface SessionDelegateBarProps {
  threadId?: string | null;
  /** 窄容器紧凑模式（如反重力 CLI 终端左侧栏） */
  compact?: boolean;
  /** 新会话草稿模式（如 HomeView）：尚未创建会话，配置暂存本地并在创建会话时自动启用 */
  draftMode?: boolean;
}

const PLANNING_STAGE_RE = /规划|方案|设计|plan/i;
const SELF_PLANNING_TARGET_ROLE_NOTE =
  "严格按主模型给出的方案与要求落地执行，不要擅自重新规划。";

function runnerToAgentKind(runner: DelegateRunnerKind): AgentKind {
  return runner === "antigravity_acp" ? "antigravity" : "lyra";
}

function agentKindToRunner(kind: AgentKind): DelegateRunnerKind {
  return kind === "antigravity" ? "antigravity_acp" : "lyra";
}

function isAutoTargetName(name: string): boolean {
  const trimmed = name.trim();
  return !trimmed || trimmed === "GPT" || trimmed === "默认模型" || /^协作者\s*\d+$/.test(trimmed);
}

export function SessionDelegateBar(props: SessionDelegateBarProps) {
  const [modalOpen, setModalOpen] = createSignal(false);
  const [draftState, setDraftState] = createStore<{
    targets: DelegateTarget[];
    stages: DelegateStage[];
  }>({
    targets: [],
    stages: [],
  });
  const [activePresetKey, setActivePresetKey] = createSignal<string>("");
  const [saving, setSaving] = createSignal(false);
  const [error, setError] = createSignal("");
  const [presetSaveOpen, setPresetSaveOpen] = createSignal(false);
  const [presetNameDraft, setPresetNameDraft] = createSignal("");
  const [savingPreset, setSavingPreset] = createSignal(false);
  const [resettingSession, setResettingSession] = createSignal(false);

  onSettled(() => {
    if (!delegateState.loaded) {
      void refreshDelegateSnapshot().catch(() => {});
    }
  });

  const isDraft = () => Boolean(props.draftMode);
  const isPendingThread = () => !isDraft() && isPendingDelegateThreadId(props.threadId);

  // 切换会话或草稿模式时自动收起配置弹窗
  createEffect(
    () => `${isDraft() ? "draft" : "session"}:${props.threadId ?? ""}`,
    () => {
      setModalOpen(false);
      setPresetSaveOpen(false);
    },
  );

  // 弹窗打开时暂停页面快捷键并绑定 Escape 关闭
  createEffect(
    () => modalOpen(),
    (open) => {
      if (!open) return;
      setShortcutCaptureActive(true);
      const onKeyDown = (e: KeyboardEvent) => {
        if (e.key === "Escape" && !saving()) {
          e.preventDefault();
          e.stopPropagation();
          setModalOpen(false);
        }
      };
      window.addEventListener("keydown", onKeyDown, true);
      return () => {
        setShortcutCaptureActive(false);
        window.removeEventListener("keydown", onKeyDown, true);
      };
    },
  );

  const config = createMemo(() =>
    isDraft() ? getNewSessionDelegateDraft() : getSessionDelegateConfig(props.threadId),
  );
  const enabled = createMemo(() => {
    const cfg = config();
    return Boolean(cfg?.enabled && cfg.targets.length > 0);
  });
  const lyraModels = createMemo(() => modelChoices("lyra"));
  const agyModels = createMemo(() => modelChoices("antigravity"));
  const agyAccounts = createMemo(() => state.antigravityAccounts?.accounts ?? []);
  const availableAgentKinds = createMemo<AgentKind[]>(() => {
    const kinds: AgentKind[] = [];
    if (state.settings?.lyraEnabled !== false) kinds.push("lyra");
    if (state.settings?.antigravityEnabled) kinds.push("antigravity");
    return kinds.length > 0 ? kinds : ["lyra"];
  });

  const builtInTemplates = createMemo(() => createBuiltInDelegateTemplates(lyraModels()));
  const savedPresets = createMemo(() => delegateState.presets);
  const advising = () => Boolean(draftState.targets[0]?.advisorRole);
  const cliMenus = createMemo(() => (state.settings?.terminalMenuItems ?? []).filter((item) => terminalAdvisorPick(item)));
  const cliFor = (target: DelegateTarget) => cliMenus().find((item) => item.id === target.terminalMenuId);
  const agyBypass = (target: DelegateTarget) => {
    const menu = cliFor(target);
    return menu?.mode === "antigravity" && menu.bypassPermissions !== false;
  };
  const advisorHint = () => {
    if (state.settings?.simpleMode) return "简易模式由中转站统一选模。请先在设置中关闭简易模式。";
    if (shareAdvisorSession(draftState.targets)) return "同一模型，规划和验证共用一段会话，保留上下文。";
    if (draftState.targets.every(advisorPicked)) return "两个角色各自续聊，验证时主模型会提供方案和测试结果。";
    return "未指定模型的阶段由主模型负责。已选角色每次都在原会话续聊。";
  };

  // 可作为「指定已有会话」目标的非终端、非分身会话（排除当前会话自身）
  const eligibleThreads = createMemo(() => {
    const currentId = isDraft() ? null : props.threadId;
    return state.threads
      .filter(
        (t) =>
          t.id !== currentId &&
          !t.terminalThread &&
          !t.subagent &&
          !t.experienceThread &&
          !t.employeeThread,
      )
      .slice()
      .sort((a, b) => b.updatedAt - a.updatedAt);
  });

  const targetDisplayLabel = (target: DelegateTarget): string => {
    if (target.terminalMenuId) return `终端 · ${cliFor(target)?.name.trim() || "菜单已移除"}`;
    if (target.mode === "existing_thread") {
      const found = state.threads.find((t) => t.id === target.targetThreadId);
      const title = found?.title?.trim() || target.name?.trim() || "已有会话";
      const short = title.length > 16 ? `${title.slice(0, 16)}…` : title;
      return `会话「${short}」`;
    }
    const choices = target.runner === "antigravity_acp" ? agyModels() : lyraModels();
    if (target.model.trim()) {
      return shortModelLabel(target.model, choices);
    }
    if (target.name.trim()) return target.name.trim();
    return target.runner === "antigravity_acp" ? "反重力默认" : "默认模型";
  };

  const primarySummary = createMemo(() => {
    const cfg = config();
    if (!cfg || cfg.targets.length === 0) return "";
    if (cfg.targets[0].advisorRole) {
      return shareAdvisorSession(cfg.targets)
        ? `规划与验证 · ${targetDisplayLabel(cfg.targets[0])}`
        : cfg.targets.map((t) => `${t.name} · ${targetDisplayLabel(t)}`).join(" / ");
    }
    const first = targetDisplayLabel(cfg.targets[0]);
    const extra = cfg.targets.length > 1 ? ` +${cfg.targets.length - 1}` : "";
    return `指挥: ${first}${extra}`;
  });

  const primaryContinuationTag = createMemo(() => {
    const first = config()?.targets[0];
    if (!first) return "";
    if (first.mode === "existing_thread") return "续聊";
    return first.reuseSession ? "续聊原会话" : "每次新开";
  });

  const canResetActiveSession = createMemo(() => {
    if (isDraft() || isPendingThread()) return false;
    const cfg = config();
    if (!cfg || !cfg.enabled) return false;
    const hasReusableModelTarget = cfg.targets.some(
      (t) => t.mode === "model" && t.reuseSession,
    );
    if (!hasReusableModelTarget) return false;
    return hasStickyTargetSession(props.threadId);
  });

  const openModal = () => {
    if (!isDraft() && (!props.threadId || isPendingThread())) return;
    void ensureModelOptions("lyra");
    if (state.settings?.antigravityEnabled) {
      void ensureModelOptions("antigravity");
      if (state.antigravityAccounts === null) {
        void refreshAntigravityAccounts();
      }
    }
    const existing = config();
    setDraftState((s) => {
      if (existing && existing.targets.length > 0) {
        s.targets = existing.targets[0].advisorRole ? advisorSlots(existing.targets) : cloneTargets(existing.targets);
        s.stages = cloneStages(existing.stages);
      } else {
        const gptModel = detectPreferredGptModel(lyraModels());
        const choices = lyraModels();
        s.targets = [
          createBlankTarget(1, {
            alias: "gpt",
            name: gptModel ? shortModelLabel(gptModel, choices) : "GPT",
            mode: "model",
            runner: "lyra",
            model: gptModel,
            reuseSession: true,
            autoConfirm: true,
          }),
        ];
        s.stages = [];
      }
    });
    setActivePresetKey("");
    setError("");
    setPresetSaveOpen(false);
    setPresetNameDraft("");
    setModalOpen(true);
  };

  const closeModal = () => {
    if (saving()) return;
    setModalOpen(false);
  };

  const applyBuiltInTemplate = (templateId: string) => {
    const tpl = builtInTemplates().find((item) => item.id === templateId);
    if (!tpl) return;
    const built = tpl.build();
    if (tpl.id === "advisors" && advising()) return;
    if (tpl.id === "advisors" || advising()) {
      // Keep the role aliases and the generated stage ownership together.
      setDraftState((s) => {
        s.targets = built.targets;
        s.stages = built.stages;
      });
      setActivePresetKey(`builtin:${tpl.id}`);
      setError("");
      return;
    }
    const templateTarget = built.targets[0];
    const hasSelfPlanningStage = built.stages.some(
      (st) => st.owner === "self" && PLANNING_STAGE_RE.test(`${st.name} ${st.note}`),
    );
    setDraftState((s) => {
      if (s.targets.length === 0) {
        s.targets = built.targets;
      } else if (templateTarget) {
        const primary = s.targets[0];
        const hasConfiguredTarget =
          primary.mode === "existing_thread" ||
          Boolean(
            primary.model.trim() ||
              primary.agyAccountId.trim() ||
              primary.targetThreadId.trim() ||
              primary.runner !== templateTarget.runner,
          );
        if (!hasConfiguredTarget && primary.mode === "model" && primary.runner === templateTarget.runner) {
          primary.model = templateTarget.model;
          if (isAutoTargetName(primary.name)) {
            primary.name = templateTarget.name;
          }
        }
        primary.roleNote = templateTarget.roleNote;
        if (hasSelfPlanningStage) {
          for (let i = 1; i < s.targets.length; i++) {
            if (s.targets[i].roleNote.includes("自主规划")) {
              s.targets[i].roleNote = SELF_PLANNING_TARGET_ROLE_NOTE;
            }
          }
        }
      }
      const primaryAlias = normalizeTargetAlias(s.targets[0]?.alias ?? "", "gpt");
      s.stages = built.stages.map((st) => ({
        ...st,
        targetAlias: st.owner === "target" ? primaryAlias : "",
      }));
    });
    setActivePresetKey(`builtin:${tpl.id}`);
    setError("");
  };

  const applySavedPreset = (preset: DelegatePreset) => {
    const targets = preset.targets[0]?.advisorRole
      ? advisorSlots(preset.targets)
      : preset.targets.length > 0 ? cloneTargets(preset.targets) : [createBlankTarget(1)];
    setDraftState((s) => {
      s.targets = targets;
      s.stages = cloneStages(preset.stages);
    });
    setActivePresetKey(`saved:${preset.id}`);
    setError("");
  };

  const handleDeletePreset = async (e: MouseEvent, preset: DelegatePreset) => {
    e.stopPropagation();
    try {
      await deleteDelegatePreset(preset.id);
      if (activePresetKey() === `saved:${preset.id}`) setActivePresetKey("");
    } catch (err) {
      setError(`删除预设失败：${err instanceof Error ? err.message : String(err)}`);
    }
  };

  const updateTarget = (targetId: string, patch: Partial<DelegateTarget>) => {
    setDraftState((s) => {
      const item = s.targets.find((t) => t.id === targetId);
      if (item) Object.assign(item, patch);
    });
    setActivePresetKey("");
    setError("");
  };

  const switchTargetMode = (target: DelegateTarget, mode: DelegateTargetMode) => {
    if (target.mode === mode) return;
    if (mode === "existing_thread") {
      updateTarget(target.id, { mode });
    } else {
      updateTarget(target.id, { mode, targetThreadId: "" });
    }
  };

  const pickTargetModel = (target: DelegateTarget, kind: AgentKind, model: string) => {
    const runner = agentKindToRunner(kind);
    if (runner === "antigravity_acp" && state.antigravityAccounts === null) {
      void refreshAntigravityAccounts();
    }
    const choices = modelChoices(kind);
    const patch: Partial<DelegateTarget> = {
      runner,
      model,
      agyAccountId: model && runner === "antigravity_acp" ? target.agyAccountId : "",
    };
    if (target.advisorRole) {
      patch.terminalMenuId = undefined;
      patch.terminalAccountId = undefined;
      patch.reasoningEffort = runner === "antigravity_acp" ? acpVariants(choices).get(model)?.[1] ?? "" : "";
    }
    if (isAutoTargetName(target.name)) {
      patch.name = model ? shortModelLabel(model, choices) : runner === "antigravity_acp" ? "反重力" : "GPT";
    }
    updateTarget(target.id, patch);
  };

  const pickExistingThread = (target: DelegateTarget, threadId: string) => {
    const found = eligibleThreads().find((t) => t.id === threadId);
    const patch: Partial<DelegateTarget> = { targetThreadId: threadId };
    if (found) {
      patch.name = found.title?.trim() || "已有会话";
    }
    updateTarget(target.id, patch);
  };

  const addTarget = () => {
    setDraftState((s) => {
      const nextIdx = s.targets.length + 1;
      s.targets.push(
        createBlankTarget(nextIdx, {
          alias: `worker-${nextIdx}`,
          name: `协作者 ${nextIdx}`,
        }),
      );
    });
    setActivePresetKey("");
    setError("");
  };

  const removeTarget = (targetId: string) => {
    if (draftState.targets.length <= 1) return;
    setDraftState((s) => {
      const idx = s.targets.findIndex((item) => item.id === targetId);
      if (idx >= 0) s.targets.splice(idx, 1);
    });
    setActivePresetKey("");
    setError("");
  };

  const addStage = () => {
    setDraftState((s) => {
      const firstAlias = normalizeTargetAlias(s.targets[0]?.alias ?? "", "gpt");
      const defaultOwner = s.stages.length === 0 ? "self" : s.stages.length % 2 === 1 ? "target" : "self";
      s.stages.push(
        createBlankStage(s.stages.length + 1, {
          owner: defaultOwner,
          targetAlias: defaultOwner === "target" ? firstAlias : "",
        }),
      );
    });
    setActivePresetKey("");
    setError("");
  };

  const updateStage = (stageId: string, patch: Partial<DelegateStage>) => {
    setDraftState((s) => {
      const item = s.stages.find((st) => st.id === stageId);
      if (item) Object.assign(item, patch);
    });
    setActivePresetKey("");
    setError("");
  };

  const toggleStageOwner = (stage: DelegateStage) => {
    const nextOwner = stage.owner === "self" ? "target" : "self";
    const isPlanningStage = PLANNING_STAGE_RE.test(`${stage.name} ${stage.note}`);
    setDraftState((s) => {
      const firstAlias = normalizeTargetAlias(s.targets[0]?.alias ?? "", "gpt");
      const targetStage = s.stages.find((item) => item.id === stage.id);
      if (targetStage) {
        targetStage.owner = nextOwner;
        targetStage.targetAlias = nextOwner === "target" ? targetStage.targetAlias || firstAlias : "";
      }
      if (nextOwner === "self" && isPlanningStage) {
        for (const t of s.targets) {
          if (t.roleNote.includes("自主规划")) {
            t.roleNote = SELF_PLANNING_TARGET_ROLE_NOTE;
          }
        }
      }
    });
    setActivePresetKey("");
    setError("");
  };

  const moveStage = (index: number, delta: -1 | 1) => {
    const dest = index + delta;
    if (dest < 0 || dest >= draftState.stages.length) return;
    setDraftState((s) => {
      if (dest < 0 || dest >= s.stages.length) return;
      const [moved] = s.stages.splice(index, 1);
      if (moved) s.stages.splice(dest, 0, moved);
    });
    setActivePresetKey("");
  };

  const removeStage = (stageId: string) => {
    setDraftState((s) => {
      const idx = s.stages.findIndex((item) => item.id === stageId);
      if (idx >= 0) s.stages.splice(idx, 1);
    });
    setActivePresetKey("");
  };

  const validateAndNormalizeDraft = (): {
    targets: DelegateTarget[];
    stages: DelegateStage[];
  } | null => {
    if (advising()) {
      if (state.settings?.simpleMode) {
        setError(advisorHint());
        return null;
      }
      const targets = cloneTargets(draftState.targets.filter(advisorPicked));
      for (const target of targets) {
        if (!target.terminalMenuId) continue;
        const item = cliFor(target);
        if (!item) {
          setError(`${target.name}的终端 CLI 已移除，请重新选择`);
          return null;
        }
        Object.assign(target, terminalAdvisorPick(item));
      }
      if (!targets.length) {
        setError("请至少为规划器或验证器选择一个模型");
        return null;
      }
      if (shareAdvisorSession(targets) && agyBypass(targets[0]) !== agyBypass(targets[1])) {
        setError("规划器和验证器共用同一个反重力 CLI 进程，请选择 Bypass 权限模式一致的终端菜单。");
        return null;
      }
      return { targets, stages: advisorStages(targets) };
    }
    const rawTargets = draftState.targets;
    if (rawTargets.length === 0) {
      setError("请至少配置 1 个指挥目标");
      return null;
    }
    const seenAliases = new Set<string>();
    const targets: DelegateTarget[] = [];
    for (let i = 0; i < rawTargets.length; i++) {
      const t = rawTargets[i];
      if (t.mode === "existing_thread") {
        const targetTid = t.targetThreadId.trim();
        if (!targetTid) {
          setError(rawTargets.length > 1 ? `第 ${i + 1} 个协作者尚未选择已有会话` : "请先选择要指挥的已有会话");
          return null;
        }
        if (!isDraft() && targetTid === props.threadId) {
          setError("不能选择当前会话自身作为指挥目标");
          return null;
        }
      }
      const fallbackAlias = i === 0 ? "gpt" : `worker-${i + 1}`;
      const alias = normalizeTargetAlias(t.alias || fallbackAlias, fallbackAlias);
      if (seenAliases.has(alias)) {
        setError(`存在重复的协作者别名「${alias}」，请区分后保存`);
        return null;
      }
      seenAliases.add(alias);
      const displayName =
        t.name.trim() ||
        (t.mode === "existing_thread"
          ? state.threads.find((item) => item.id === t.targetThreadId)?.title?.trim() || "已有会话"
          : t.model.trim()
            ? shortModelLabel(t.model, modelChoices(runnerToAgentKind(t.runner)))
            : fallbackAlias.toUpperCase());
      targets.push({
        ...t,
        alias,
        name: displayName,
        model: t.mode === "model" ? t.model.trim() : "",
        agyAccountId: t.mode === "model" && t.runner === "antigravity_acp" ? t.agyAccountId.trim() : "",
        targetThreadId: t.mode === "existing_thread" ? t.targetThreadId.trim() : "",
        roleNote: t.roleNote.trim(),
      });
    }

    const validAliases = new Set(targets.map((t) => t.alias));
    const firstAlias = targets[0].alias;
    const stages: DelegateStage[] = [];
    for (let i = 0; i < draftState.stages.length; i++) {
      const s = draftState.stages[i];
      const name = s.name.trim();
      const note = s.note.trim();
      if (!name && !note) continue;
      const resolvedAlias =
        s.owner === "target"
          ? validAliases.has(normalizeTargetAlias(s.targetAlias, ""))
            ? normalizeTargetAlias(s.targetAlias, firstAlias)
            : firstAlias
          : "";
      stages.push({
        ...s,
        name: name || `阶段 ${stages.length + 1}`,
        targetAlias: resolvedAlias,
        note,
      });
    }
    return { targets, stages };
  };

  const handleSaveEnable = async () => {
    if (saving()) return;
    const normalized = validateAndNormalizeDraft();
    if (!normalized) return;
    if (isDraft()) {
      setNewSessionDelegateDraft({
        enabled: true,
        targets: normalized.targets,
        stages: normalized.stages,
      });
      setModalOpen(false);
      return;
    }
    const tid = props.threadId;
    if (!tid || isPendingThread()) return;
    setSaving(true);
    setError("");
    try {
      await setSessionDelegateConfig({
        threadId: tid,
        enabled: true,
        targets: normalized.targets,
        stages: normalized.stages,
      });
      setModalOpen(false);
    } catch (err) {
      setError(`保存失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  const handleQuickDisable = async () => {
    const cfg = config();
    if (!cfg || saving()) return;
    if (isDraft()) {
      setNewSessionDelegateDraft({
        enabled: false,
        targets: cloneTargets(cfg.targets),
        stages: cloneStages(cfg.stages),
      });
      return;
    }
    const tid = props.threadId;
    if (!tid || isPendingThread()) return;
    setSaving(true);
    try {
      await setSessionDelegateConfig({
        threadId: tid,
        enabled: false,
        targets: cloneTargets(cfg.targets),
        stages: cloneStages(cfg.stages),
      });
    } catch (err) {
      showToast(`关闭指挥失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  const handleModalDisable = async () => {
    if (saving()) return;
    if (isDraft()) {
      clearNewSessionDelegateDraft();
      setModalOpen(false);
      return;
    }
    const tid = props.threadId;
    if (!tid || isPendingThread()) return;
    setSaving(true);
    setError("");
    try {
      await clearSessionDelegateConfig(tid);
      setModalOpen(false);
    } catch (err) {
      setError(`关闭失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setSaving(false);
    }
  };

  const handleSavePreset = async () => {
    const name = presetNameDraft().trim();
    if (!name) {
      setError("请输入预设名称");
      return;
    }
    const normalized = validateAndNormalizeDraft();
    if (!normalized) return;
    setSavingPreset(true);
    setError("");
    try {
      const saved = await saveDelegatePreset({
        id: null,
        name,
        description:
          normalized.stages.length > 0
            ? normalized.stages.map((s) => s.name).join(" → ")
            : `驱动 ${normalized.targets[0].name}`,
        targets: normalized.targets,
        stages: normalized.stages,
      });
      setActivePresetKey(`saved:${saved.id}`);
      setPresetSaveOpen(false);
      setPresetNameDraft("");
      showToast(`已保存指挥预设「${saved.name}」`);
    } catch (err) {
      setError(`保存预设失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setSavingPreset(false);
    }
  };

  const handleResetTargetSession = async (targetAlias?: string | null) => {
    const tid = props.threadId;
    if (!tid || resettingSession()) return;
    setResettingSession(true);
    try {
      await resetDelegateTargetSession(tid, targetAlias ?? null);
      showToast("已重置协作会话，下次调用将新开会话");
    } catch (err) {
      showToast(`重置协作会话失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setResettingSession(false);
    }
  };

  return (
    <Show when={isDraft() || props.threadId}>
      <div
        class={[
          "sdb-wrap",
          {
            "sdb-compact": !!props.compact,
            "sdb-enabled": enabled(),
          },
        ]}
      >
        <div class="sdb-bar">
          <Show
            when={enabled()}
            fallback={
              <button
                type="button"
                class="sdb-trigger"
                aria-label="指挥会话"
                disabled={isPendingThread()}
                title={
                  isDraft()
                    ? "为新会话配置去驱动 GPT、其他模型或已有 Nova 会话协作"
                    : "配置当前会话去驱动 GPT、其他模型或已有 Nova 会话协作"
                }
                onClick={openModal}
              >
                <IconOrchestrator size={13} class="sdb-trigger-icon" />
                <span>指挥会话</span>
              </button>
            }
          >
            <div class="sdb-active-strip">
              <button
                type="button"
                class="sdb-status-pill"
                aria-label={isDraft() ? `配置指挥会话，${primarySummary()}` : undefined}
                disabled={isPendingThread()}
                title={
                  isDraft()
                    ? `${primarySummary()} · 点击修改指挥目标与参与阶段`
                    : "点击修改当前会话的指挥目标与参与阶段"
                }
                onClick={openModal}
              >
                <span class="sdb-live-dot" aria-hidden="true" />
                <IconOrchestrator size={13} class="sdb-status-icon" />
                <span class="sdb-status-text">{primarySummary()}</span>
                <Show when={primaryContinuationTag()}>
                  <span class="sdb-status-mode">{primaryContinuationTag()}</span>
                </Show>
              </button>

              <Show when={(config()?.stages.length ?? 0) > 0}>
                <div
                  class="sdb-stages"
                  title={(config()?.stages ?? [])
                    .map(
                      (s, idx) =>
                        `${idx + 1}. ${s.name}（${s.owner === "target" ? `交给目标执行 @${s.targetAlias || "gpt"}` : "主模型亲自负责"}）${s.note ? `：${s.note}` : ""}`,
                    )
                    .join("\n")}
                >
                  <For each={config()?.stages ?? []}>
                    {(stage, idx) => (
                      <>
                        <Show when={idx() > 0}>
                          <span class="sdb-stage-arrow" aria-hidden="true">→</span>
                        </Show>
                        <span class={["sdb-stage-pill", { "is-target": stage.owner === "target" }]}>
                          {stage.name}
                        </span>
                      </>
                    )}
                  </For>
                </div>
              </Show>

              <div class="sdb-bar-actions">
                <Show when={canResetActiveSession()}>
                  <button
                    type="button"
                    class="sdb-bar-btn"
                    disabled={resettingSession()}
                    title="清除当前绑定的协作子会话，下次调用时重新开启全新会话"
                    onClick={() => void handleResetTargetSession(null)}
                  >
                    {resettingSession() ? "重置中…" : "重开新会话"}
                  </button>
                </Show>
                <button
                  type="button"
                  class="sdb-bar-btn"
                  disabled={isPendingThread()}
                  onClick={openModal}
                >
                  配置
                </button>
                <button
                  type="button"
                  class="sdb-bar-btn sdb-bar-btn-off"
                  aria-label={isDraft() ? "关闭指挥会话" : undefined}
                  disabled={saving() || isPendingThread()}
                  title={isDraft() ? "暂时关闭新会话的指挥模式" : "暂时关闭当前会话的指挥模式"}
                  onClick={() => void handleQuickDisable()}
                >
                  <Show when={isDraft()} fallback="关闭"><IconX size={14} /></Show>
                </button>
              </div>
            </div>
          </Show>
        </div>

        <Show when={modalOpen()}>
          <Portal>
            <div
              class="modal-backdrop sdb-modal-backdrop"
              role="dialog"
              aria-modal="true"
              aria-labelledby="sdb-modal-title"
              onMouseDown={(e) => {
                if (e.target === e.currentTarget) closeModal();
              }}
            >
              <div class="modal sdb-modal" onMouseDown={(e) => e.stopPropagation()}>
                <div class="modal-head sdb-modal-head">
                  <div class="sdb-head-copy">
                    <div class="sdb-head-title-row">
                      <IconOrchestrator size={16} class="sdb-head-icon" />
                      <span id="sdb-modal-title">指挥其他会话</span>
                    </div>
                    <p class="sdb-head-hint">
                      {isDraft()
                        ? "为即将创建的新会话配置指挥目标，发送首条消息后自动启用"
                        : "在当前会话直接驱动目标模型或已有会话干活，拿到结果后自动接着做"}
                    </p>
                  </div>
                  <button
                    type="button"
                    class="icon-btn"
                    aria-label="关闭"
                    onClick={closeModal}
                  >
                    <IconX size={15} />
                  </button>
                </div>

                <div class="sdb-modal-body">
                  {/* 1. 一键快捷模板 & 已保存预设 */}
                  <section class="sdb-section">
                    <div class="sdb-section-label">快捷模板</div>
                    <div class="sdb-presets">
                      <For each={builtInTemplates()}>
                        {(tpl) => (
                          <button
                            type="button"
                            class={[
                              "sdb-preset-chip",
                              { active: tpl.id === "advisors" ? advising() : activePresetKey() === `builtin:${tpl.id}` },
                            ]}
                            title={tpl.subtitle}
                            onClick={() => applyBuiltInTemplate(tpl.id)}
                          >
                            {tpl.name}
                          </button>
                        )}
                      </For>
                      <For each={savedPresets()}>
                        {(preset) => (
                          <span
                            class={[
                              "sdb-preset-chip",
                              "sdb-preset-saved",
                              { active: activePresetKey() === `saved:${preset.id}` },
                            ]}
                          >
                            <button
                              type="button"
                              class="sdb-preset-apply"
                              title={preset.description || preset.name}
                              onClick={() => applySavedPreset(preset)}
                            >
                              {preset.name}
                            </button>
                            <button
                              type="button"
                              class="sdb-preset-del"
                              aria-label={`删除预设 ${preset.name}`}
                              title="删除预设"
                              onClick={(e) => void handleDeletePreset(e, preset)}
                            >
                              ×
                            </button>
                          </span>
                        )}
                      </For>
                    </div>
                  </section>

                  {/* 2. 目标会话（指挥谁） */}
                  <section class="sdb-section">
                    <div class="sdb-section-head">
                      <span class="sdb-section-label">{advising() ? "主模型负责实现、测试和修复" : "目标会话（指挥谁）"}</span>
                    </div>

                    <div class="sdb-target-list">
                      <For each={draftState.targets}>
                        {(target, idx) => (
                          <div class="sdb-target-card">
                            <Show when={target.advisorRole}>
                              <div class="sdb-section-head">
                                <span class="sdb-section-label">{target.name}</span>
                                <Show when={target.advisorRole === "verifier" && advisorPicked(draftState.targets[0])}>
                                  <button
                                    type="button"
                                    class="sdb-mini-btn"
                                    onClick={() => {
                                      const { runner, model, agyAccountId, reasoningEffort, terminalMenuId, terminalAccountId } = draftState.targets[0];
                                      updateTarget(target.id, { runner, model, agyAccountId, reasoningEffort, terminalMenuId, terminalAccountId });
                                    }}
                                  >
                                    使用规划器模型
                                  </button>
                                </Show>
                              </div>
                            </Show>
                            <Show when={!advising() && draftState.targets.length > 1}>
                              <div class="sdb-target-multi-row">
                                <span class="sdb-target-index">#{idx() + 1}</span>
                                <input
                                  type="text"
                                  class="sdb-input sdb-alias-input"
                                  aria-label={`协作者 ${idx() + 1} 别名`}
                                  placeholder="别名（如 gpt）"
                                  value={target.alias}
                                  onInput={(e) =>
                                    updateTarget(target.id, { alias: e.currentTarget.value })
                                  }
                                />
                                <input
                                  type="text"
                                  class="sdb-input sdb-name-input"
                                  aria-label={`协作者 ${idx() + 1} 名称`}
                                  placeholder="显示名称"
                                  value={target.name}
                                  onInput={(e) =>
                                    updateTarget(target.id, { name: e.currentTarget.value })
                                  }
                                />
                                <button
                                  type="button"
                                  class="sdb-icon-mini"
                                  aria-label="移除协作者"
                                  title="移除协作者"
                                  onClick={() => removeTarget(target.id)}
                                >
                                  ×
                                </button>
                              </div>
                            </Show>

                            <Show when={!advising()}>
                              <div class="sdb-mode-seg" role="group" aria-label="目标会话类型">
                                <button
                                  type="button"
                                  class={["sdb-seg-btn", { active: target.mode === "model" }]}
                                  aria-pressed={target.mode === "model" ? "true" : "false"}
                                  onClick={() => switchTargetMode(target, "model")}
                                >
                                  按模型（新建/复用子会话）
                                </button>
                                <button
                                  type="button"
                                  class={["sdb-seg-btn", { active: target.mode === "existing_thread" }]}
                                  aria-pressed={target.mode === "existing_thread" ? "true" : "false"}
                                  onClick={() => switchTargetMode(target, "existing_thread")}
                                >
                                  指定已有会话
                                </button>
                              </div>
                            </Show>

                            <Show
                              when={target.mode === "model"}
                              fallback={
                                <div class="sdb-field-stack">
                                  <select
                                    class="sdb-select"
                                    aria-label="选择已有会话"
                                    value={target.targetThreadId}
                                    onChange={(e) =>
                                      pickExistingThread(target, e.currentTarget.value)
                                    }
                                  >
                                    <option value="">
                                      {eligibleThreads().length > 0
                                        ? "请选择要指挥的已有会话…"
                                        : "暂无可指挥的已有对话会话"}
                                    </option>
                                    <Show
                                      when={
                                        target.targetThreadId &&
                                        !eligibleThreads().some((t) => t.id === target.targetThreadId)
                                      }
                                    >
                                      <option value={target.targetThreadId}>
                                        {target.name || target.targetThreadId}（已不存在或已归档）
                                      </option>
                                    </Show>
                                    <For each={eligibleThreads()}>
                                      {(thread) => (
                                        <option value={thread.id}>
                                          {thread.title || "未命名会话"} ·{" "}
                                          {shortModelLabel(thread.model, modelChoices(thread.agentKind))}
                                        </option>
                                      )}
                                    </For>
                                  </select>
                                  <div class="sdb-reuse-hint">
                                    每次调用直接在该已有会话中续聊，保留完整上下文
                                  </div>
                                </div>
                              }
                            >
                              <div class="sdb-field-stack">
                                <div class="sdb-model-picker-wrap">
                                  <ModelPicker
                                    portal
                                    allowDefault
                                    defaultLabel={advising() ? "由主模型负责" : "跟随默认模型"}
                                    title={target.advisorRole ? `选择${target.name}模型或终端 CLI` : undefined}
                                    prefix="模型"
                                    agentKind={runnerToAgentKind(target.runner)}
                                    agentKinds={availableAgentKinds()}
                                    model={target.model}
                                    terminalMenus={target.advisorRole ? {
                                      items: cliMenus(),
                                      selectedId: target.terminalMenuId,
                                      onPick: (id) => {
                                        const item = cliMenus().find((menu) => menu.id === id);
                                        const pick = item && terminalAdvisorPick(item);
                                        if (pick) updateTarget(target.id, pick);
                                      },
                                    } : undefined}
                                    onPickModel={(kind, model) =>
                                      pickTargetModel(target, kind, model)
                                    }
                                  />
                                </div>

                                <Show when={target.runner === "antigravity_cli" && cliFor(target)}>
                                  <div class="sdb-reuse-hint">
                                    {agyBypass(target)
                                      ? "跟随终端菜单的 Bypass 设置，命令无需逐条审批。"
                                      : "终端菜单未开启 Bypass，命令可能需要审批。"}
                                  </div>
                                </Show>

                                <Show when={target.runner === "antigravity_acp" && (!advising() || target.model)}>
                                  <div class="sdb-inline-field">
                                    <span class="sdb-inline-label">反重力账号</span>
                                    <select
                                      class="sdb-select"
                                      aria-label="反重力账号"
                                      value={target.agyAccountId}
                                      onChange={(e) =>
                                        updateTarget(target.id, {
                                          agyAccountId: e.currentTarget.value,
                                        })
                                      }
                                    >
                                      <option value="">跟随当前活跃账号</option>
                                      <For each={agyAccounts()}>
                                        {(acc) => (
                                          <option value={acc.id}>
                                            {acc.label || acc.email || acc.id}
                                          </option>
                                        )}
                                      </For>
                                    </select>
                                  </div>
                                </Show>

                                <Show when={!advising()}>
                                  <div class="sdb-reuse-block">
                                    <div class="sdb-reuse-head">
                                      <span class="sdb-inline-label">多次调用</span>
                                      <Show
                                        when={
                                          !isDraft() &&
                                          target.reuseSession &&
                                          hasStickyTargetSession(props.threadId, target.alias)
                                        }
                                      >
                                        <button
                                          type="button"
                                          class="sdb-reset-session-btn"
                                          disabled={resettingSession()}
                                          title="清除当前绑定的协作子会话，下次调用时重新开启全新会话"
                                          onClick={() => void handleResetTargetSession(target.alias)}
                                        >
                                          {resettingSession() ? "重置中…" : "重开新会话"}
                                        </button>
                                      </Show>
                                    </div>
                                    <div class="sdb-mode-seg sdb-reuse-seg" role="group" aria-label="多次调用策略">
                                      <button
                                        type="button"
                                        class={["sdb-seg-btn", { active: target.reuseSession }]}
                                        aria-pressed={target.reuseSession ? "true" : "false"}
                                        onClick={() =>
                                          updateTarget(target.id, { reuseSession: true })
                                        }
                                      >
                                        续聊原会话（推荐）
                                      </button>
                                      <button
                                        type="button"
                                        class={["sdb-seg-btn", { active: !target.reuseSession }]}
                                        aria-pressed={!target.reuseSession ? "true" : "false"}
                                        onClick={() =>
                                          updateTarget(target.id, { reuseSession: false })
                                        }
                                      >
                                        每次开新会话
                                      </button>
                                    </div>
                                    <div class="sdb-reuse-hint">
                                      {target.reuseSession
                                        ? "多次调用持续在原会话接着聊，保留上下文"
                                        : "每次委派独立新建一个子会话"}
                                    </div>
                                  </div>
                                </Show>
                              </div>
                            </Show>

                            <Show when={!advising()}>
                              <input
                                type="text"
                                class="sdb-input sdb-role-input"
                                aria-label="职责说明"
                                placeholder="职责说明（可选，例如：负责按方案改代码并跑单测）"
                                value={target.roleNote}
                                onInput={(e) =>
                                  updateTarget(target.id, { roleNote: e.currentTarget.value })
                                }
                              />
                            </Show>
                          </div>
                        )}
                      </For>
                    </div>

                    <Show when={!advising()} fallback={
                      <div class="sdb-reuse-hint">
                        {advisorHint()}
                        <div>所选角色会收到本轮随消息上传的图片，共用会话只发送一次。</div>
                        <Show when={draftState.targets.some((t) => t.terminalMenuId && !agyBypass(t))}>
                          <div>CLI 需要授权时，请打开对应的终端子会话确认。</div>
                        </Show>
                      </div>
                    }>
                      <button
                        type="button"
                        class="sdb-link-btn"
                        onClick={addTarget}
                      >
                        <IconPlus size={12} />
                        <span>添加更多协作者</span>
                      </button>
                    </Show>
                  </section>

                  {/* 3. 参与阶段（可选） */}
                  <section class="sdb-section">
                    <div class="sdb-section-head">
                      <span class="sdb-section-label">{advising() ? "规划 → 实现与测试 → 验证" : "参与阶段（可选，不填则自由发挥）"}</span>
                      <div class="sdb-section-actions">
                        <Show when={!advising()}>
                          <button
                            type="button"
                            class="sdb-mini-btn"
                            onClick={addStage}
                          >
                            + 加一阶段
                          </button>
                        </Show>
                        <button
                          type="button"
                          class="sdb-mini-btn"
                          onClick={() => {
                            setPresetSaveOpen((open) => !open);
                            setError("");
                          }}
                        >
                          存为预设
                        </button>
                      </div>
                    </div>

                    <Show when={presetSaveOpen()}>
                      <div class="sdb-save-preset-row">
                        <input
                          type="text"
                          class="sdb-input"
                          aria-label="预设名称"
                          placeholder="输入预设名称（如：前端三段式）"
                          value={presetNameDraft()}
                          onInput={(e) => setPresetNameDraft(e.currentTarget.value)}
                          onKeyDown={(e) => {
                            if (e.key === "Enter") {
                              e.preventDefault();
                              void handleSavePreset();
                            }
                          }}
                        />
                        <button
                          type="button"
                          class="sdb-mini-btn primary"
                          disabled={savingPreset() || !presetNameDraft().trim()}
                          onClick={() => void handleSavePreset()}
                        >
                          {savingPreset() ? "保存中…" : "保存"}
                        </button>
                        <button
                          type="button"
                          class="sdb-mini-btn"
                          onClick={() => setPresetSaveOpen(false)}
                        >
                          取消
                        </button>
                      </div>
                    </Show>

                    <Show
                      when={!advising() && draftState.stages.length > 0}
                      fallback={
                        <Show when={!advising()}>
                          <div class="sdb-empty-stages">
                            不填阶段时，当前会话会按需自由驱动目标会话，并根据结果继续推进。
                          </div>
                        </Show>
                      }
                    >
                      <div class="sdb-stage-list">
                        <For each={draftState.stages}>
                          {(stage, idx) => (
                            <div class="sdb-stage-row">
                              <span class="sdb-stage-num">{idx() + 1}</span>
                              <input
                                type="text"
                                class="sdb-input sdb-stage-name"
                                aria-label={`阶段 ${idx() + 1} 名称`}
                                placeholder="阶段名"
                                value={stage.name}
                                onInput={(e) =>
                                  updateStage(stage.id, { name: e.currentTarget.value })
                                }
                              />
                              <button
                                type="button"
                                class={[
                                  "sdb-owner-pill",
                                  { "is-target": stage.owner === "target" },
                                ]}
                                title="点击切换该阶段由主模型亲自负责，还是交给目标执行"
                                onClick={() => toggleStageOwner(stage)}
                              >
                                {stage.owner === "target" ? "交给目标执行" : "主模型亲自负责"}
                              </button>
                              <Show when={stage.owner === "target" && draftState.targets.length > 1}>
                                <select
                                  class="sdb-select sdb-stage-target-select"
                                  aria-label={`阶段 ${idx() + 1} 目标协作者`}
                                  value={stage.targetAlias || draftState.targets[0]?.alias || ""}
                                  onChange={(e) =>
                                    updateStage(stage.id, { targetAlias: e.currentTarget.value })
                                  }
                                >
                                  <For each={draftState.targets}>
                                    {(t) => (
                                      <option value={t.alias}>@{t.alias || t.name}</option>
                                    )}
                                  </For>
                                </select>
                              </Show>
                              <input
                                type="text"
                                class="sdb-input sdb-stage-note"
                                aria-label={`阶段 ${idx() + 1} 补充说明`}
                                placeholder="补充说明（可选）"
                                value={stage.note}
                                onInput={(e) =>
                                  updateStage(stage.id, { note: e.currentTarget.value })
                                }
                              />
                              <div class="sdb-stage-ops">
                                <button
                                  type="button"
                                  class="sdb-icon-mini"
                                  aria-label="上移阶段"
                                  title="上移"
                                  disabled={idx() === 0}
                                  onClick={() => moveStage(idx(), -1)}
                                >
                                  ↑
                                </button>
                                <button
                                  type="button"
                                  class="sdb-icon-mini"
                                  aria-label="下移阶段"
                                  title="下移"
                                  disabled={idx() === draftState.stages.length - 1}
                                  onClick={() => moveStage(idx(), 1)}
                                >
                                  ↓
                                </button>
                                <button
                                  type="button"
                                  class="sdb-icon-mini danger"
                                  aria-label="删除阶段"
                                  title="删除阶段"
                                  onClick={() => removeStage(stage.id)}
                                >
                                  ×
                                </button>
                              </div>
                            </div>
                          )}
                        </For>
                      </div>
                    </Show>
                  </section>

                  <Show when={error()}>
                    <div class="sdb-error" role="alert">
                      {error()}
                    </div>
                  </Show>
                </div>

                <div class="modal-foot sdb-modal-foot">
                  <div class="sdb-foot-left">
                    <Show when={enabled()}>
                      <button
                        type="button"
                        class="btn sdb-btn-danger-ghost"
                        disabled={saving()}
                        onClick={() => void handleModalDisable()}
                      >
                        关闭指挥
                      </button>
                    </Show>
                  </div>
                  <div class="sdb-foot-right">
                    <button
                      type="button"
                      class="btn"
                      disabled={saving()}
                      onClick={closeModal}
                    >
                      取消
                    </button>
                    <button
                      type="button"
                      class="btn primary"
                      disabled={saving()}
                      onClick={() => void handleSaveEnable()}
                    >
                      {saving() ? "保存中…" : "保存并启用"}
                    </button>
                  </div>
                </div>
              </div>
            </div>
          </Portal>
        </Show>
      </div>
    </Show>
  );
}

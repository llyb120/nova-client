import { confirm } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, For, onSettled, Show, untrack } from "solid-js";
import { api } from "../ipc";
import { starlinkStatus } from "../starlink/bridge";
import { isWebStarlinkMode } from "../starlink/env";
import { showToast } from "../store";
import type {
  StorageBlockedReason,
  StorageCategory,
  StorageCategoryResult,
  StorageCategoryStats,
  StorageCleanupResult,
  StorageGroup,
  StorageGroupId,
  StorageOverview,
} from "../types";
import { IconChevron, IconFolder, IconRefresh, IconTrash } from "./icons";
import "./StoragePanel.css";
import type { SettingsTab } from "./SettingsModal";

export function formatStorageBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unitIdx = 0;
  while (value >= 1024 && unitIdx < units.length - 1) {
    value /= 1024;
    unitIdx += 1;
  }
  if (unitIdx === 0) return `${Math.round(value)} B`;
  const digits = value >= 100 ? 0 : value >= 10 ? 1 : 2;
  return `${value.toFixed(digits)} ${units[unitIdx]}`;
}

export function formatStorageShare(part: number, total: number): string {
  if (!Number.isFinite(part) || !Number.isFinite(total) || part <= 0 || total <= 0) return "0%";
  const pct = (part / total) * 100;
  if (pct < 0.1) return "<0.1%";
  return `${pct.toFixed(1)}%`;
}

export function isCategorySelectable(stat: StorageCategoryStats): boolean {
  return stat.cleanableBytes > 0 && !stat.blockedReason;
}

interface CategoryMeta {
  tier: "recommended" | "deep";
  label: string;
  irreversible?: boolean;
  badge?: string;
  describe: (stat: StorageCategoryStats) => string;
}

const CATEGORY_META: Record<StorageCategory, CategoryMeta> = {
  headlessBrowserCache: {
    tier: "recommended",
    label: "内置浏览器缓存",
    describe: () => "无头 Chromium 的网页资源、脚本编译与图形着色器缓存，保留 Cookies 与站点登录态。",
  },
  terminalLogs: {
    tier: "recommended",
    label: "终端与后端运行日志",
    describe: () => "超过 7 天且不再被活跃终端使用的诊断日志与接力临时文件。",
  },
  agyRuntimeCache: {
    tier: "recommended",
    label: "AGY 运行缓存与过期日志",
    describe: () => "各 Antigravity 账号目录下的临时缓存、崩溃转储与超过 7 天的旧日志，保留登录凭据与历史。",
  },
  staleAutomationDrivers: {
    tier: "recommended",
    label: "旧版自动化驱动",
    describe: () => "Nova 升级后遗留的旧版本 Cua 驱动程序目录，保留当前正在使用的版本。",
  },
  staleAgyPatchedBinaries: {
    tier: "recommended",
    label: "旧版 AGY 补丁缓存",
    describe: () => "Antigravity CLI 更新后失效的旧版地区限制补丁副本，保留当前版本。",
  },
  orphanSessionDerived: {
    tier: "recommended",
    label: "已失效的会话衍生缓存",
    describe: () => "已彻底删除会话遗留的孤儿上下文与工具输出归档（保留 24 小时内新建与回收站关联数据）。",
  },
  expiredScreenshots: {
    tier: "recommended",
    label: "过期自动化截图",
    describe: () => "超过 7 天的浏览器与桌面自动化临时取证截图。",
  },
  expiredCodeIndex: {
    tier: "recommended",
    label: "过期代码索引缓存",
    describe: () => "超过 7 天未访问的工作区代码结构索引，再次检索对应项目时自动重建。",
  },
  modelOptionsCache: {
    tier: "recommended",
    label: "模型列表探测缓存",
    describe: () => "各后端模型列表的本地快照，清理后按需重新拉取，不影响模型服务配置。",
  },
  agyOrphanConversations: {
    tier: "deep",
    label: "已失效的 AGY 终端历史数据",
    irreversible: true,
    badge: "不可恢复",
    describe: (stat) => {
      const countNote = stat.itemCount ? `（共 ${stat.itemCount} 个已确认无关联的历史对话）` : "";
      const protectedNote =
        stat.blockedBytes > 0 && !stat.blockedReason
          ? `；另有 ${formatStorageBytes(stat.blockedBytes)} 因索引不完整已自动保护`
          : "";
      return `不属于任何存活会话、回收站会话及其子代理链的旧终端对话与推理产物${countNote}${protectedNote}。清理后无法恢复，不影响账号登录。`;
    },
  },
  browserComponentCache: {
    tier: "deep",
    label: "浏览器组件与本地模型缓存",
    badge: "按需重下",
    describe: () => "内置 Chromium 自动下载的扩展组件包、Screen AI 与本地辅助模型，下次用到相关能力时会自动重新下载。",
  },
  activeCodeIndex: {
    tier: "deep",
    label: "近期代码索引缓存",
    badge: "按需重建",
    describe: () => "最近 7 天内建立的项目代码检索索引，清理后下次分析代码时需重新构建。",
  },
  currentAgyPatchedBinary: {
    tier: "deep",
    label: "当前 AGY 补丁程序副本",
    badge: "按需重建",
    describe: () => "当前版本 Antigravity CLI 的地区限制补丁副本，下次以该模式启动终端时会自动重新生成。",
  },
  emptySessionTrash: {
    tier: "deep",
    label: "清空会话回收站",
    irreversible: true,
    badge: "不可恢复",
    describe: (stat) =>
      stat.itemCount
        ? `永久删除回收站中的 ${stat.itemCount} 个过期会话，并同步释放其独占的会话文件、世界线快照与临时工作目录。`
        : "永久清空自动清理移入回收站的延迟删除会话及其独占关联文件。",
  },
  staleStagedUpdates: {
    tier: "deep",
    label: "历史升级暂存包",
    badge: "安全释放",
    describe: () => "系统临时目录中旧版本遗留的升级解压包，保留当前待生效的已下载更新。",
  },
};

const GROUP_LABELS: Record<StorageGroupId, { label: string; hint: string }> = {
  terminalProfiles: {
    label: "终端账号与会话",
    hint: "Antigravity / Codex 独立账号环境、终端历史对话、运行日志与补丁缓存",
  },
  browserAndAutomation: {
    label: "内置浏览器与自动化",
    hint: "无头与原生浏览器目录、站点存储、自动化驱动与下载文件",
  },
  worktrees: {
    label: "Git Worktree",
    hint: "独立分支工作目录（可能含未提交或未合并代码，仅在 Worktree 页手动移除）",
  },
  sessionsAndHistory: {
    label: "会话历史与世界线",
    hint: "权威会话数据库、历史恢复文件、展示缓存、回收站与世界线检查点（已保护）",
  },
  configSkillsAndMemory: {
    label: "配置、Skills 与项目记忆",
    hint: "全局设置、密码本、账号元数据、个人 Skills、项目记忆与代码索引",
  },
  tempAndOther: {
    label: "临时工作区与其他数据",
    hint: "系统临时目录下的 Nova 临时会话目录、升级暂存包及其他运行时文件",
  },
};

const SUBGROUP_LABELS: Record<string, string> = {
  conversationsAndBrain: "终端历史对话与推理产物（brain / conversations / sessions）",
  logsAndCache: "运行日志、崩溃报告与补丁二进制缓存",
  configAndAuth: "账号登录凭据、摘要索引与个人配置（已保护）",
  cacheAndModels: "网页缓存、着色器与可重建组件模型",
  userDataAndProfiles: "Cookies、站点登录状态与原生浏览器数据（已保护）",
  driversAndDownloads: "自动化驱动、截图与无头浏览器下载目录",
};

export function formatBlockedReason(reason: StorageBlockedReason): string {
  switch (reason) {
    case "browserInUse":
      return "浏览器正在使用";
    case "terminalInUse":
      return "终端正在运行";
    case "sessionRunning":
      return "有会话正在运行";
    case "updateInProgress":
      return "正在下载更新";
    case "indexIncomplete":
      return "索引未就绪 · 已保护";
  }
}

interface LastCleanupState {
  result: StorageCleanupResult;
  refreshFailed: boolean;
}

export default function StoragePanel(props: {
  onNavigateTab?: (tab: SettingsTab) => void;
}) {
  const [overview, setOverview] = createSignal<StorageOverview | null>(null);
  const [selected, setSelected] = createSignal<Partial<Record<StorageCategory, boolean>>>({});
  const [userTouchedSelection, setUserTouchedSelection] = createSignal(false);
  const [scanning, setScanning] = createSignal(false);
  const [cleaning, setCleaning] = createSignal(false);
  const [scanError, setScanError] = createSignal("");
  const [lastCleanup, setLastCleanup] = createSignal<LastCleanupState | null>(null);
  const [showZeroRecommended, setShowZeroRecommended] = createSignal(false);
  const [showZeroDeep, setShowZeroDeep] = createSignal(false);
  const [expandedGroups, setExpandedGroups] = createSignal<Partial<Record<StorageGroupId, boolean>>>({
    terminalProfiles: true,
  });

  let scanTicket = 0;

  const targetDeviceKey = createMemo(() => {
    const st = starlinkStatus();
    return st.active ? `remote:${st.server}:${st.targetId}` : "local";
  });

  const defaultRecommendedSelection = (data: StorageOverview) => {
    const next: Partial<Record<StorageCategory, boolean>> = {};
    for (const cat of data.categories) {
      if (CATEGORY_META[cat.id]?.tier === "recommended" && isCategorySelectable(cat)) {
        next[cat.id] = true;
      }
    }
    return next;
  };

  const reconcileSelection = (
    data: StorageOverview,
    resetToDefault: boolean,
    removedIds?: Set<StorageCategory>,
  ) => {
    if (resetToDefault) {
      setSelected(defaultRecommendedSelection(data));
      setUserTouchedSelection(false);
      return;
    }
    const prev = untrack(selected);
    const next: Partial<Record<StorageCategory, boolean>> = {};
    for (const cat of data.categories) {
      if (removedIds?.has(cat.id)) continue;
      if (prev[cat.id] && isCategorySelectable(cat)) {
        next[cat.id] = true;
      }
    }
    setSelected(next);
  };

  const load = async (isInitial = false, afterCleanRemoved?: Set<StorageCategory>) => {
    const ticket = ++scanTicket;
    setScanning(true);
    setScanError("");
    try {
      const data = await api.scanStorage();
      if (ticket !== scanTicket) return true;
      setOverview(data);
      const shouldDefault = isInitial || (!untrack(userTouchedSelection) && !afterCleanRemoved);
      reconcileSelection(data, shouldDefault, afterCleanRemoved);
      return true;
    } catch (error) {
      if (ticket !== scanTicket) return false;
      const errText = String(error);
      setScanError(errText);
      if (!afterCleanRemoved) {
        showToast(`扫描存储空间失败：${errText}`);
      }
      return false;
    } finally {
      if (ticket === scanTicket) {
        setScanning(false);
      }
    }
  };

  onSettled(() => {
    void load(true);
  });

  // 切换 Starlink 目标设备时立即丢弃旧设备统计与勾选，重新扫描当前目标机。
  let activeDevice = untrack(targetDeviceKey);
  createEffect(targetDeviceKey, (nextDevice) => {
    if (nextDevice === activeDevice) return;
    activeDevice = nextDevice;
    scanTicket += 1;
    setOverview(null);
    setSelected({});
    setUserTouchedSelection(false);
    setLastCleanup(null);
    setScanError("");
    void load(true);
  });

  const categoriesById = createMemo(() => {
    const map = new Map<StorageCategory, StorageCategoryStats>();
    for (const item of overview()?.categories ?? []) {
      map.set(item.id, item);
    }
    return map;
  });

  const tierItems = (tier: "recommended" | "deep") => {
    const list = (overview()?.categories ?? []).filter((c) => CATEGORY_META[c.id]?.tier === tier);
    return [...list].sort(
      (a, b) => b.cleanableBytes + b.blockedBytes - (a.cleanableBytes + a.blockedBytes),
    );
  };

  const recommendedItems = createMemo(() => tierItems("recommended"));
  const deepItems = createMemo(() => tierItems("deep"));

  const activeRecommendedItems = createMemo(() =>
    recommendedItems().filter((c) => c.cleanableBytes > 0 || c.blockedBytes > 0 || !!c.blockedReason),
  );
  const zeroRecommendedItems = createMemo(() =>
    recommendedItems().filter((c) => c.cleanableBytes === 0 && c.blockedBytes === 0 && !c.blockedReason),
  );

  const activeDeepItems = createMemo(() =>
    deepItems().filter((c) => c.cleanableBytes > 0 || c.blockedBytes > 0 || !!c.blockedReason),
  );
  const zeroDeepItems = createMemo(() =>
    deepItems().filter((c) => c.cleanableBytes === 0 && c.blockedBytes === 0 && !c.blockedReason),
  );

  const selectableRecommended = createMemo(() => recommendedItems().filter(isCategorySelectable));

  const allRecommendedSelected = createMemo(() => {
    const avail = selectableRecommended();
    if (avail.length === 0) return false;
    const sel = selected();
    return avail.every((c) => !!sel[c.id]);
  });

  const recommendedCleanableBytes = createMemo(() =>
    selectableRecommended().reduce((sum, c) => sum + c.cleanableBytes, 0),
  );

  const selectedCategories = createMemo(() => {
    const sel = selected();
    const map = categoriesById();
    const out: StorageCategoryStats[] = [];
    for (const [id, checked] of Object.entries(sel) as [StorageCategory, boolean | undefined][]) {
      if (!checked) continue;
      const stat = map.get(id);
      if (stat && isCategorySelectable(stat)) {
        out.push(stat);
      }
    }
    return out;
  });

  const selectedBytes = createMemo(() =>
    selectedCategories().reduce((sum, c) => sum + c.cleanableBytes, 0),
  );

  const sortedGroups = createMemo(() => {
    const groups = overview()?.groups ?? [];
    return [...groups].sort((a, b) => b.bytes - a.bytes);
  });

  const nonZeroGroups = createMemo(() => sortedGroups().filter((g) => g.bytes > 0));

  const toggleCategory = (id: StorageCategory, checked: boolean) => {
    const stat = categoriesById().get(id);
    if (!stat || !isCategorySelectable(stat)) return;
    setUserTouchedSelection(true);
    setSelected((prev) => ({ ...prev, [id]: checked }));
  };

  const toggleAllRecommended = () => {
    const avail = selectableRecommended();
    if (avail.length === 0) return;
    setUserTouchedSelection(true);
    const shouldCheck = !allRecommendedSelected();
    setSelected((prev) => {
      const next = { ...prev };
      for (const item of avail) {
        next[item.id] = shouldCheck;
      }
      return next;
    });
  };

  const toggleGroupExpand = (id: StorageGroupId) => {
    setExpandedGroups((prev) => ({ ...prev, [id]: !prev[id] }));
  };

  const openFolder = async (path: string | null | undefined) => {
    if (!path || isWebStarlinkMode()) return;
    try {
      await api.openInExplorer(path);
    } catch (error) {
      showToast(`打开目录失败：${String(error)}`);
    }
  };

  const handleCleanSelected = async () => {
    const chosen = selectedCategories();
    if (chosen.length === 0 || cleaning()) return;

    const irreversible = chosen.filter((c) => CATEGORY_META[c.id]?.irreversible);
    const estText = formatStorageBytes(selectedBytes());
    const targetPrefix = starlinkStatus().active
      ? `将在目标机「${starlinkStatus().hostName || "远端设备"}」上`
      : "将";

    if (irreversible.length > 0) {
      const details = irreversible.map((c) => {
        if (c.id === "emptySessionTrash") {
          return c.itemCount
            ? `· 永久清空会话回收站中的 ${c.itemCount} 个会话及其无引用关联数据`
            : "· 永久清空会话回收站";
        }
        if (c.id === "agyOrphanConversations") {
          return c.itemCount
            ? `· 永久删除 ${c.itemCount} 个已确认失效的 AGY 终端历史对话（约 ${formatStorageBytes(c.cleanableBytes)}）`
            : `· 永久删除已确认失效的 AGY 终端历史数据（约 ${formatStorageBytes(c.cleanableBytes)}）`;
        }
        return `· ${CATEGORY_META[c.id].label}`;
      });
      const ok = await confirm(
        `${targetPrefix}清理所选的 ${chosen.length} 项内容（预计释放约 ${estText}），其中包含以下不可撤销操作：\n\n${details.join("\n")}\n\n存活会话、账号登录凭据与个人配置不受影响。确定继续吗？`,
        {
          title: "永久删除并清理",
          kind: "warning",
          okLabel: "永久删除并清理",
          cancelLabel: "取消",
        },
      );
      if (!ok) return;
    } else {
      const ok = await confirm(
        `${targetPrefix}清理所选的 ${chosen.length} 项缓存与过期日志（预计释放约 ${estText}）。\n\n不会删除你的会话历史、账号登录凭据、个人 Skills 和配置。`,
        {
          title: "清理存储空间",
          kind: "info",
          okLabel: "开始清理",
          cancelLabel: "取消",
        },
      );
      if (!ok) return;
    }

    // 使清理前尚未返回的旧扫描请求失效，防止旧数据回写覆盖清理结果。
    scanTicket += 1;
    setScanning(false);
    setCleaning(true);
    const snapshotScannedAt = overview()?.scannedAt ?? null;
    const chosenIds = chosen.map((c) => c.id);

    try {
      const result = await api.cleanStorage(chosenIds, snapshotScannedAt);
      const cleanedSet = new Set<StorageCategory>(
        result.categories
          .filter((r) => r.removedBytes > 0 || r.removedFiles > 0)
          .map((r) => r.id),
      );
      setLastCleanup({ result, refreshFailed: false });
      showToast(
        result.removedBytes > 0
          ? `已释放约 ${formatStorageBytes(result.removedBytes)} 存储空间`
          : "清理已完成，没有需要额外移除的文件",
      );
      const refreshed = await load(false, cleanedSet);
      if (!refreshed) {
        setLastCleanup({ result, refreshFailed: true });
      }
    } catch (error) {
      showToast(`清理失败：${String(error)}`);
    } finally {
      setCleaning(false);
    }
  };

  const cleanupNotes = createMemo(() => {
    const state = lastCleanup();
    if (!state) return [];
    const notes: string[] = [];
    const { result, refreshFailed } = state;
    for (const item of result.categories) {
      const label = CATEGORY_META[item.id]?.label ?? item.id;
      if (item.blockedReason) {
        notes.push(`${label}：${formatBlockedReason(item.blockedReason)}，已跳过`);
      } else if (item.error) {
        notes.push(`${label}：${item.error}`);
      }
    }
    if (result.skippedFiles > 0) {
      notes.push(`${result.skippedFiles.toLocaleString("zh-CN")} 个文件正被占用或受链接保护，已安全跳过`);
    }
    if (result.failedFiles > 0) {
      notes.push(`${result.failedFiles.toLocaleString("zh-CN")} 个文件未能删除，请关闭相关进程后重试`);
    }
    if (refreshFailed) {
      notes.push("清理已完成，但自动刷新空间统计失败，请点击右上角「重新扫描」");
    }
    return notes;
  });

  const renderCategoryRow = (cat: StorageCategoryStats) => {
    const meta = CATEGORY_META[cat.id];
    const selectable = () => isCategorySelectable(cat) && !cleaning();
    const checked = () => !!selected()[cat.id] && isCategorySelectable(cat);
    const displayBytes = () =>
      cat.cleanableBytes > 0 ? cat.cleanableBytes : cat.blockedBytes > 0 ? cat.blockedBytes : 0;

    return (
      <label
        class={{
          "storage-row": true,
          disabled: !selectable(),
        }}
      >
        <input
          type="checkbox"
          checked={checked()}
          disabled={!selectable()}
          onChange={(e) => toggleCategory(cat.id, e.currentTarget.checked)}
        />
        <div class="storage-row-main">
          <div class="storage-row-title-line">
            <span class="storage-row-name">{meta.label}</span>
            <Show when={meta.badge}>
              <span class={{ "storage-pill": true, danger: !!meta.irreversible }}>
                {meta.badge}
              </span>
            </Show>
            <Show when={cat.blockedReason}>
              {(reason) => (
                <span class="storage-pill warn">{formatBlockedReason(reason())}</span>
              )}
            </Show>
          </div>
          <span class="storage-row-desc">{meta.describe(cat)}</span>
        </div>
        <div class="storage-row-size">
          <span
            class="storage-row-bytes"
            title={`${displayBytes().toLocaleString("zh-CN")} 字节`}
          >
            {formatStorageBytes(displayBytes())}
          </span>
          <Show when={cat.fileCount > 0}>
            <span class="storage-row-sub">{cat.fileCount.toLocaleString("zh-CN")} 个文件</span>
          </Show>
        </div>
      </label>
    );
  };

  const renderGroupItem = (group: StorageGroup) => {
    const meta = GROUP_LABELS[group.id];
    const hasBreakdown = () => (group.breakdown?.length ?? 0) > 0 && group.bytes > 0;
    const isExpanded = () => !!expandedGroups()[group.id];
    const total = () => Math.max(1, overview()?.totalBytes ?? 1);

    const worktreeSub = () => {
      if (group.id !== "worktrees" || group.worktreeCount == null) return "";
      if (group.worktreeCount === 0) return "当前没有已创建的 Worktree";
      const unlinked =
        group.unlinkedWorktreeCount != null && group.unlinkedWorktreeCount > 0
          ? ` · 其中 ${group.unlinkedWorktreeCount} 个未关联存活会话`
          : "";
      return `共 ${group.worktreeCount} 个工作区${unlinked}`;
    };

    return (
      <div class="storage-group-item">
        <div class="storage-group-row">
          <div class="storage-group-main">
            <div class="storage-group-title">
              <span class={`storage-legend-dot storage-dot-${group.id}`} aria-hidden="true" />
              <Show
                when={hasBreakdown()}
                fallback={<span class="storage-row-name">{meta.label}</span>}
              >
                <button
                  type="button"
                  class="storage-group-expand"
                  aria-expanded={isExpanded() ? "true" : "false"}
                  onClick={() => toggleGroupExpand(group.id)}
                >
                  <span>{meta.label}</span>
                  <IconChevron size={13} open={isExpanded()} />
                </button>
              </Show>
              <Show when={group.id === "sessionsAndHistory" || group.id === "configSkillsAndMemory"}>
                <span class="storage-pill safe">已保护</span>
              </Show>
            </div>
            <span class="storage-row-desc">
              {worktreeSub() ? `${worktreeSub()} — ${meta.hint}` : meta.hint}
            </span>
            <Show when={group.bytes > 0}>
              <div class="storage-group-bar-track" aria-hidden="true">
                <span
                  class={`storage-group-bar-fill storage-seg-${group.id}`}
                  style={{ width: `${Math.max(2, Math.min(100, (group.bytes / total()) * 100))}%` }}
                />
              </div>
            </Show>
          </div>
          <div class="storage-group-right">
            <Show when={group.id === "worktrees" && props.onNavigateTab}>
              <button
                type="button"
                class="btn secondary small"
                onClick={() => props.onNavigateTab?.("worktree")}
              >
                管理 Worktree →
              </button>
            </Show>
            <Show when={!isWebStarlinkMode() && group.openPath}>
              {(openPath) => (
                <button
                  type="button"
                  class="btn secondary small"
                  title={openPath()}
                  onClick={() => void openFolder(openPath())}
                >
                  <IconFolder size={13} />
                  <span>{group.id === "browserAndAutomation" ? "下载目录" : "打开目录"}</span>
                </button>
              )}
            </Show>
            <div class="storage-row-size">
              <span
                class="storage-row-bytes"
                title={`${group.bytes.toLocaleString("zh-CN")} 字节`}
              >
                {formatStorageBytes(group.bytes)}
              </span>
              <span class="storage-row-sub">
                {formatStorageShare(group.bytes, overview()?.totalBytes ?? 0)}
              </span>
            </div>
          </div>
        </div>
        <Show when={hasBreakdown() && isExpanded()}>
          <div class="storage-breakdown">
            <For each={group.breakdown ?? []}>
              {(sub) => (
                <div class="storage-breakdown-row">
                  <span>{SUBGROUP_LABELS[sub.id] ?? sub.id}</span>
                  <span title={`${sub.bytes.toLocaleString("zh-CN")} 字节`}>
                    {formatStorageBytes(sub.bytes)}
                  </span>
                </div>
              )}
            </For>
          </div>
        </Show>
      </div>
    );
  };

  return (
    <div class="storage-panel" aria-busy={scanning() || cleaning() ? "true" : undefined}>
      <div class="storage-top-bar">
        <div class="storage-top-copy">
          <p class="field-hint storage-top-hint">
            统计并清理 Nova 在本地产生的运行缓存、旧驱动、诊断日志与已失效的历史会话残留。存活会话历史、账号登录凭据、密码本、个人 Skills、配置文件及 Git Worktree 均受保护。
          </p>
          <Show when={starlinkStatus().active}>
            <span class="storage-host-badge" role="status">
              当前管理目标机：{starlinkStatus().hostName || "Starlink 远端设备"}
            </span>
          </Show>
        </div>
        <div class="storage-top-actions">
          <Show when={!isWebStarlinkMode() && overview()?.dataDirPath}>
            {(dir) => (
              <button
                type="button"
                class="btn secondary small"
                title={dir()}
                onClick={() => void openFolder(dir())}
              >
                <IconFolder size={13} />
                <span>打开数据目录</span>
              </button>
            )}
          </Show>
          <button
            type="button"
            class="btn secondary small storage-refresh-btn"
            disabled={scanning() || cleaning()}
            onClick={() => void load(false)}
          >
            <IconRefresh size={13} />
            <span>{scanning() ? "扫描中…" : scanError() ? "重试" : "重新扫描"}</span>
          </button>
        </div>
      </div>

      <Show when={lastCleanup()}>
        {(done) => {
          const hasWarn = () =>
            done().refreshFailed ||
            done().result.failedFiles > 0 ||
            done().result.categories.some((c: StorageCategoryResult) => !!c.blockedReason || !!c.error);
          return (
            <div
              class={{
                "storage-banner": true,
                ok: !hasWarn(),
                warn: hasWarn(),
              }}
              role="status"
              aria-live="polite"
            >
              <div class="storage-banner-body">
                <span class="storage-banner-title">
                  {done().result.removedBytes > 0
                    ? `已清理约 ${formatStorageBytes(done().result.removedBytes)}（移除 ${done().result.removedFiles.toLocaleString("zh-CN")} 个文件）`
                    : hasWarn()
                      ? "部分选中项暂未清理"
                      : "清理完成，当前所选项已无残留文件"}
                </span>
                <Show when={cleanupNotes().length > 0}>
                  <ul class="storage-banner-notes">
                    <For each={cleanupNotes()}>{(note) => <li>{note}</li>}</For>
                  </ul>
                </Show>
              </div>
            </div>
          );
        }}
      </Show>

      <Show when={overview()?.incomplete}>
        <div class="storage-banner warn" role="status">
          <div class="storage-banner-body">
            <span class="storage-banner-title">部分目录未能完整统计</span>
            <span>个别目录无读取权限或正在变更，对应文件已自动跳过且不会纳入清理范围。</span>
          </div>
        </div>
      </Show>

      <Show
        when={overview()}
        fallback={
          <div class="sel-empty">
            {scanning()
              ? "正在统计存储空间…"
              : scanError()
                ? `读取存储空间失败：${scanError()}`
                : "暂无存储统计数据"}
          </div>
        }
      >
        {(ov) => (
          <>
            <div class="storage-hero">
              <div class="storage-kpis">
                <div class="storage-kpi">
                  <span class="storage-kpi-label">总占用约</span>
                  <strong
                    class="storage-kpi-value"
                    title={`${ov().totalBytes.toLocaleString("zh-CN")} 字节`}
                  >
                    {formatStorageBytes(ov().totalBytes)}
                  </strong>
                  <span class="storage-kpi-sub">含数据目录与受管临时目录</span>
                </div>
                <div class="storage-kpi">
                  <span class="storage-kpi-label">推荐可释放</span>
                  <strong
                    class="storage-kpi-value"
                    title={`${recommendedCleanableBytes().toLocaleString("zh-CN")} 字节`}
                  >
                    {formatStorageBytes(recommendedCleanableBytes())}
                  </strong>
                  <span class="storage-kpi-sub">
                    {selectableRecommended().length > 0
                      ? `${selectableRecommended().length} 项安全缓存与旧日志`
                      : "常规缓存已保持整洁"}
                  </span>
                </div>
                <div class="storage-kpi accent">
                  <span class="storage-kpi-label">已选择释放</span>
                  <strong
                    class="storage-kpi-value"
                    title={`${selectedBytes().toLocaleString("zh-CN")} 字节`}
                  >
                    {formatStorageBytes(selectedBytes())}
                  </strong>
                  <span class="storage-kpi-sub">
                    {selectedCategories().length > 0
                      ? `已勾选 ${selectedCategories().length} 项`
                      : "未勾选清理项"}
                  </span>
                </div>
              </div>

              <Show when={nonZeroGroups().length > 0}>
                <div class="storage-meter-wrap">
                  <div class="storage-meter" role="img" aria-label="Nova 存储空间分布占比">
                    <For each={nonZeroGroups()}>
                      {(g) => {
                        const label = GROUP_LABELS[g.id].label;
                        const share = formatStorageShare(g.bytes, ov().totalBytes);
                        return (
                          <span
                            class={`storage-meter-seg storage-seg-${g.id}`}
                            tabindex={0}
                            style={{ width: `${(g.bytes / Math.max(1, ov().totalBytes)) * 100}%` }}
                            title={`${label}：${formatStorageBytes(g.bytes)}（${share}）`}
                            aria-label={`${label} ${formatStorageBytes(g.bytes)}，占 ${share}`}
                          />
                        );
                      }}
                    </For>
                  </div>
                  <div class="storage-legend">
                    <For each={nonZeroGroups()}>
                      {(g) => (
                        <span class="storage-legend-item">
                          <span class={`storage-legend-dot storage-dot-${g.id}`} aria-hidden="true" />
                          <span>{GROUP_LABELS[g.id].label}</span>
                          <span class="storage-legend-size">
                            {formatStorageBytes(g.bytes)} ({formatStorageShare(g.bytes, ov().totalBytes)})
                          </span>
                        </span>
                      )}
                    </For>
                  </div>
                </div>
              </Show>
            </div>

            {/* ===== 推荐清理 ===== */}
            <section class="storage-section">
              <div class="storage-section-head">
                <div class="storage-section-title-row">
                  <h4 class="storage-section-title">推荐清理</h4>
                  <span class="storage-pill safe">安全可重建</span>
                </div>
                <Show when={selectableRecommended().length > 0}>
                  <button
                    type="button"
                    class="link-btn"
                    disabled={cleaning()}
                    onClick={toggleAllRecommended}
                  >
                    {allRecommendedSelected() ? "取消推荐项" : "全选推荐项"}
                  </button>
                </Show>
              </div>
              <p class="storage-section-desc">
                清理这些内容不会删除你的会话、账号凭据和个人配置。
              </p>

              <Show
                when={activeRecommendedItems().length > 0}
                fallback={
                  <div class="storage-empty-clean">
                    当前没有可清理的常规缓存与过期日志。
                  </div>
                }
              >
                <div class="storage-list">
                  <For each={activeRecommendedItems()}>{(cat) => renderCategoryRow(cat)}</For>
                </div>
              </Show>

              <Show when={zeroRecommendedItems().length > 0}>
                <button
                  type="button"
                  class="link-btn storage-zero-toggle"
                  aria-expanded={showZeroRecommended() ? "true" : "false"}
                  onClick={() => setShowZeroRecommended(!showZeroRecommended())}
                >
                  {showZeroRecommended()
                    ? "收起无占用的常规检查项"
                    : `查看其余 ${zeroRecommendedItems().length} 项无占用的常规检查项（0 B）`}
                </button>
                <Show when={showZeroRecommended()}>
                  <div class="storage-list">
                    <For each={zeroRecommendedItems()}>{(cat) => renderCategoryRow(cat)}</For>
                  </div>
                </Show>
              </Show>
            </section>

            {/* ===== 深度清理 ===== */}
            <section class="storage-section">
              <div class="storage-section-head">
                <div class="storage-section-title-row">
                  <h4 class="storage-section-title">深度清理</h4>
                  <span class="storage-pill">按需勾选</span>
                </div>
              </div>
              <p class="storage-section-desc">
                默认不勾选：包含已失效的历史终端数据、回收站会话或体积较大的组件索引，请确认说明后按需选择。
              </p>

              <Show
                when={activeDeepItems().length > 0}
                fallback={
                  <div class="storage-empty-clean">
                    当前没有额外的深度清理候选数据。
                  </div>
                }
              >
                <div class="storage-list">
                  <For each={activeDeepItems()}>{(cat) => renderCategoryRow(cat)}</For>
                </div>
              </Show>

              <Show when={zeroDeepItems().length > 0}>
                <button
                  type="button"
                  class="link-btn storage-zero-toggle"
                  aria-expanded={showZeroDeep() ? "true" : "false"}
                  onClick={() => setShowZeroDeep(!showZeroDeep())}
                >
                  {showZeroDeep()
                    ? "收起无占用的深度检查项"
                    : `查看其余 ${zeroDeepItems().length} 项无占用的深度检查项（0 B）`}
                </button>
                <Show when={showZeroDeep()}>
                  <div class="storage-list">
                    <For each={zeroDeepItems()}>{(cat) => renderCategoryRow(cat)}</For>
                  </div>
                </Show>
              </Show>
            </section>

            {/* ===== 数据占用明细 ===== */}
            <section class="storage-section">
              <div class="storage-section-head">
                <div class="storage-section-title-row">
                  <h4 class="storage-section-title">数据占用构成</h4>
                </div>
              </div>
              <p class="storage-section-desc">
                完整展示 Nova 当前占用的空间去向；核心会话、配置与代码工作区不在上方自动删除。
              </p>
              <div class="storage-list">
                <For each={sortedGroups()}>{(group) => renderGroupItem(group)}</For>
              </div>
            </section>

            {/* ===== 吸底操作栏 ===== */}
            <div class="storage-action-bar">
              <div class="storage-action-summary">
                <Show
                  when={selectedCategories().length > 0}
                  fallback={<span>勾选上方可清理项后即可释放存储空间</span>}
                >
                  <span>
                    已选择 <strong>{selectedCategories().length}</strong> 项 · 预计释放约{" "}
                    <strong>{formatStorageBytes(selectedBytes())}</strong>
                  </span>
                </Show>
              </div>
              <div class="storage-action-buttons">
                <Show when={selectedCategories().length > 0}>
                  <button
                    type="button"
                    class="btn secondary small"
                    disabled={cleaning()}
                    onClick={() => {
                      setUserTouchedSelection(true);
                      setSelected({});
                    }}
                  >
                    清空勾选
                  </button>
                </Show>
                <button
                  type="button"
                  class="btn primary"
                  disabled={selectedCategories().length === 0 || cleaning() || scanning()}
                  onClick={() => void handleCleanSelected()}
                >
                  <IconTrash size={14} />
                  <span>{cleaning() ? "正在清理…" : "清理所选内容"}</span>
                </button>
              </div>
            </div>
          </>
        )}
      </Show>
    </div>
  );
}

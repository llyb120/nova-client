import { useMobileDismiss } from "../starlink/mobileHistory";
import { MobileChatSheet } from "./MobileChatSheet";
import { isMobileViewport, isTouchDevice } from "../responsive";
import { open as openDialog } from "@tauri-apps/plugin-dialog";
import { createEffect, createMemo, createSignal, For, onCleanup, onSettled, Show, untrack } from "solid-js";
import type { JSX } from "@solidjs/web";
import {
  formatTerminalPromptWithPaths,
  isAgySlashUiCommand,
  partitionAgyAttachmentPaths,
  type DerivedAgyBackgroundTask,
  type DerivedAgySwarmDisplay,
  type TerminalSendAttachments,
} from "../agyTerminalPrompt";
import { api } from "../ipc";
import { clipboardFiles, MAX_ATTACHMENT_BYTES } from "../pasteAttachments";
import { isPasteFilePathsShortcut, resolveClipboardFilePaths } from "../pasteFilePaths";
import { promptDisplayOf } from "../promptDisplay";
import { saveSessionDraft, takeSessionDraft, terminalDraftKey } from "../promptDraft";
import { showToast } from "../store";
import {
  dropTerminalQueuedPromptsMatching,
  type TerminalQueuedPrompt,
} from "../terminalPromptQueue";
import type { PromptImage } from "../types";
import { createImageAttachments, fileToAttachment, ImageAttachmentStrip } from "./ImageAttachmentStrip";
import { IconChevron, IconFile, IconPaperclip, IconSend, IconStop, IconTerminal, IconUndo } from "./icons";
import { fitSlashMenuHeight } from "./slashMenuLayout";
import { fmtDuration } from "./TurnGroup";
import { resizeTextareaWithoutCollapse } from "../textareaAutoResize";

const TERMINAL_STAGE_SUGGESTION = {
  id: "nova:stage",
  title: "/stage",
  detail: "用轻量模型开启引用当前会话的 Stage：前置内容先续跑当前会话",
  kind: "Nova",
  insertText: "/stage ",
} as const;

export function TerminalComposer(props: {
  threadId: string;
  agy: boolean;
  nativeImagePaste?: boolean;
  cliLabel?: string;
  autoFocus?: boolean;
  autoSendState: "waiting" | "ready" | "cancelled";
  terminalReady: boolean;
  starting?: boolean;
  waitingAsk?: boolean;
  running?: boolean;
  supportsSteer?: boolean;
  steerKeyLabel?: string;
  stopTitle?: string;
  swarmParked?: boolean;
  swarm?: DerivedAgySwarmDisplay | null;
  onToggleSwarmBoard?: () => void;
  onManageSwarmAgents?: () => void;
  backgroundTasks?: DerivedAgyBackgroundTask[];
  onOpenTasks?: () => void;
  queuedItems?: TerminalQueuedPrompt[];
  queueHeld?: boolean;
  dispatchingQueueIds?: Set<string>;
  failedQueueIds?: Set<string>;
  canStop: boolean;
  onStop: () => void;
  onSend: (payload: string, submit: boolean, attachments?: TerminalSendAttachments) => Promise<boolean>;
  isStageCommand?: (text: string) => boolean;
  isStageOnlyCommand?: (text: string) => boolean;
  onStageSubmit?: (text: string, images: PromptImage[]) => Promise<boolean>;
  onEnqueue?: (text: string, images: PromptImage[]) => void;
  onWithdrawQueued?: (item: TerminalQueuedPrompt) => void;
  onSendQueuedNow?: (item: TerminalQueuedPrompt, steerNow: boolean) => void;
  topSlot?: JSX.Element;
  barSlot?: JSX.Element;
  mobileStatus?: string;
  mobileTerminal?: () => void;
  restoreDraft?: { seq: number; text: string } | null;
}) {
  let draftThreadId = untrack(() => props.threadId);
  let autoSendDraft = takeSessionDraft(terminalDraftKey(draftThreadId));
  let autoArmed = false;
  let autoSendTimer: number | undefined;
  const [text, setText] = createSignal(autoSendDraft?.text ?? "");
  const [sending, setSending] = createSignal(false);
  const [autoPending, setAutoPending] = createSignal(false);
  const cancelAutoPending = () => {
    if (autoSendTimer !== undefined) {
      window.clearTimeout(autoSendTimer);
      autoSendTimer = undefined;
    }
    setAutoPending(false);
  };
  const armAutoSend = (draft: typeof autoSendDraft) => {
    cancelAutoPending();
    autoSendDraft = draft;
    if (!draft?.autoSend) return;
    setAutoPending(true);
    autoSendTimer = window.setTimeout(() => {
      autoSendTimer = undefined;
      setAutoPending(false);
    }, 45_000);
  };
  const compact = () => props.agy && isMobileViewport();
  const [sheet, setSheet] = createSignal<"tasks" | "more" | null>(null);
  const dismiss = () => { setSheet(null); };
  createEffect(() => [props.threadId, compact()], dismiss);
  const [showFinishedTasks, setShowFinishedTasks] = createSignal(false);
  const [swarmExpandedOverride, setSwarmExpandedOverride] = createSignal<boolean | null>(null);
  const [runClock, setRunClock] = createSignal(Date.now());
  let disposed = false;
  let textareaRef: HTMLTextAreaElement | undefined;
  let resizeFrame: number | undefined;
  let resizeForce = false;
  const resizeState = { measuredLength: 0 };
  let observedWidth = 0;
  let pasteAsPaths = false;
  let pastePathsSeq = 0;

  const swarm = () => props.swarm ?? null;
  const swarmExpanded = () => {
    const override = swarmExpandedOverride();
    if (override !== null) return override;
    return (swarm()?.activeWorkers ?? 0) > 0;
  };
  const swarmMemberStateLabel = (state: string) => {
    switch (state) {
      case "working":
        return "执行中";
      case "waiting":
        return "待命";
      case "stopped":
        return "已停止";
      case "killed":
        return "已终止";
      default:
        return state;
    }
  };

  const background = () => props.backgroundTasks ?? [];
  const backgroundRunning = createMemo(() => background().filter((task) => task.running).length);
  const backgroundHidden = createMemo(() => background().length - backgroundRunning());
  const visibleBackground = createMemo(() =>
    background().filter((task) => task.running || showFinishedTasks()),
  );

  createEffect(
    () => backgroundRunning() > 0,
    (active) => {
      if (!active) return;
      setRunClock(Date.now());
      const timer = window.setInterval(() => setRunClock(Date.now()), 1_000);
      return () => window.clearInterval(timer);
    },
  );

  const attach = createImageAttachments({ enableFileDrop: true });
  onSettled(() => {
    attach.set(autoSendDraft?.images ?? []);
    if (untrack(() => props.autoFocus)) textareaRef?.focus({ preventScroll: true });
    autoArmed = true;
    armAutoSend(autoSendDraft);
    return () => {
      if (autoSendTimer !== undefined) {
        window.clearTimeout(autoSendTimer);
        autoSendTimer = undefined;
      }
    };
  });

  const flushInputResize = (force: boolean) => {
    resizeFrame = undefined;
    if (!textareaRef) return;
    resizeTextareaWithoutCollapse(textareaRef, resizeState, {
      force,
      maxHeight: 180,
      fallbackMinHeight: 44,
    });
  };

  const resizeInput = (force = false) => {
    if (force) resizeForce = true;
    if (resizeFrame !== undefined) return;
    resizeFrame = requestAnimationFrame(() => {
      const forced = resizeForce;
      resizeForce = false;
      flushInputResize(forced);
    });
  };

  createEffect(text, () => resizeInput());

  let lastRestoreSeq = 0;
  createEffect(
    () => props.restoreDraft,
    (restore) => {
      if (!restore || restore.seq === lastRestoreSeq || !restore.text.trim()) return;
      lastRestoreSeq = restore.seq;
      if (untrack(text).trim() || untrack(sending)) return;
      cancelAutoPending();
      setText(restore.text);
      saveSessionDraft(terminalDraftKey(draftThreadId), restore.text, untrack(attach.images), false);
      resizeInput(true);
    },
  );

  onSettled(() => {
    if (!textareaRef) return;
    const ro = new ResizeObserver(() => {
      if (!textareaRef) return;
      const width = textareaRef.clientWidth;
      if (width === observedWidth) return;
      observedWidth = width;
      resizeInput(true);
    });
    observedWidth = textareaRef.clientWidth;
    ro.observe(textareaRef);
    const onWindowResize = () => resizeInput(true);
    window.addEventListener("resize", onWindowResize);
    return () => {
      ro.disconnect();
      window.removeEventListener("resize", onWindowResize);
    };
  });

  createEffect(
    () => props.threadId,
    (nextId, prevId) => {
      if (!nextId || prevId === undefined || nextId === prevId) return;
      const departingText = untrack(text);
      const departingImages = autoArmed ? untrack(attach.images) : (autoSendDraft?.images ?? []);
      const pendingBeforeSettle =
        !autoArmed && Boolean(autoSendDraft?.autoSend) && departingText === (autoSendDraft?.text ?? "");
      const keepAutoSend =
        (pendingBeforeSettle || untrack(autoPending)) && untrack(() => props.autoSendState !== "cancelled");
      cancelAutoPending();
      setShowFinishedTasks(false);
      setSwarmExpandedOverride(null);
      saveSessionDraft(terminalDraftKey(draftThreadId), departingText, departingImages, keepAutoSend);
      draftThreadId = nextId;
      const draft = takeSessionDraft(terminalDraftKey(nextId));
      setText(draft?.text ?? "");
      attach.set(draft?.images ?? []);
      autoArmed = true;
      armAutoSend(draft);
      resizeInput(true);
    },
  );

  onCleanup(() => {
    disposed = true;
    if (autoSendTimer !== undefined) {
      window.clearTimeout(autoSendTimer);
      autoSendTimer = undefined;
    }
    if (resizeFrame !== undefined) cancelAnimationFrame(resizeFrame);
    const departingText = untrack(text);
    const departingImages = autoArmed ? untrack(attach.images) : (autoSendDraft?.images ?? []);
    const pendingBeforeSettle =
      !autoArmed && Boolean(autoSendDraft?.autoSend) && departingText === (autoSendDraft?.text ?? "");
    const keepAutoSend =
      (pendingBeforeSettle || untrack(autoPending)) && untrack(() => props.autoSendState !== "cancelled");
    saveSessionDraft(terminalDraftKey(draftThreadId), departingText, departingImages, keepAutoSend);
  });

  const empty = () => !text().trim() && attach.images().length === 0;
  const canSubmitOfflineStage = () =>
    Boolean(props.agy && props.onStageSubmit && props.isStageOnlyCommand?.(text()));
  const disabled = () =>
    empty() || (!props.terminalReady && !props.starting && !canSubmitOfflineStage()) || sending();

  const insertTextAtCursor = (snippet: string) => {
    if (!textareaRef || !snippet) return;
    const focused = document.activeElement === textareaRef;
    const start = focused ? (textareaRef.selectionStart ?? text().length) : text().length;
    const end = focused ? (textareaRef.selectionEnd ?? start) : text().length;
    const next = `${text().slice(0, start)}${snippet}${text().slice(end)}`;
    const nextCursor = start + snippet.length;
    setText(next);
    queueMicrotask(() => {
      if (!textareaRef) return;
      textareaRef.focus({ preventScroll: true });
      textareaRef.setSelectionRange(nextCursor, nextCursor);
      resizeInput();
    });
  };

  const insertClipboardFilePaths = (data?: DataTransfer | null) => {
    const seq = ++pastePathsSeq;
    void resolveClipboardFilePaths(data).then((paths) => {
      if (seq !== pastePathsSeq || paths.length === 0) return;
      insertTextAtCursor(paths.join("\n"));
    });
  };

  const pickAttachments = async () => {
    cancelAutoPending();
    try {
      const picked = await openDialog({ multiple: true, title: "选择要附加的文件或图片" });
      const paths = (Array.isArray(picked) ? picked : picked ? [picked] : []).filter(
        (item): item is string => typeof item === "string" && item.length > 0,
      );
      if (paths.length > 0) await attach.addPaths(paths);
    } catch (error) {
      showToast(`选择附件失败：${error}`);
    }
  };

  const [cursor, setCursor] = createSignal(0);
  const [slashStart, setSlashStart] = createSignal<number | null>(null);
  const [activeSlashIndex, setActiveSlashIndex] = createSignal(0);
  let slashMenuRef: HTMLDivElement | undefined;

  const updateSlashState = (el = textareaRef, allowOpen = false) => {
    if (!el || !props.agy || !props.onStageSubmit) {
      setSlashStart(null);
      return;
    }
    const value = el.value;
    const pos = el.selectionStart ?? value.length;
    setCursor(pos);
    if (slashStart() === null && !allowOpen) {
      setSlashStart(null);
      return;
    }
    const prefix = value.slice(0, pos);
    const start = Math.max(prefix.lastIndexOf(" "), prefix.lastIndexOf("\n"), prefix.lastIndexOf("\t")) + 1;
    const token = prefix.slice(start);
    setSlashStart(token.startsWith("/") ? start : null);
  };

  const slashQuery = createMemo(() => {
    if (!props.agy || !props.onStageSubmit) return null;
    const start = slashStart();
    if (start === null) return null;
    const current = text();
    const pos = Math.min(cursor(), current.length);
    if (start >= pos || current[start] !== "/") return null;
    const query = current.slice(start + 1, pos);
    if (/\s/.test(query)) return null;
    return query.toLowerCase();
  });

  const slashSuggestions = createMemo(() => {
    const query = slashQuery();
    if (!query) return [];
    return "stage".startsWith(query) ? [TERMINAL_STAGE_SUGGESTION] : [];
  });
  useMobileDismiss(() => slashSuggestions().length > 0, () => setSlashStart(null), "content");

  createEffect(
    () => props.threadId,
    () => { setSlashStart(null); },
  );

  createEffect(
    () => [slashSuggestions().length, activeSlashIndex()] as const,
    ([count, index]) => {
      if (index >= count) setActiveSlashIndex(Math.max(0, count - 1));
    },
  );

  createEffect(
    () => slashSuggestions().length > 0,
    (open) => {
      if (!open) return;
      const sync = () => fitSlashMenuHeight(slashMenuRef);
      const frame = requestAnimationFrame(sync);
      const host = textareaRef?.closest(".composer");
      const ro = host instanceof HTMLElement ? new ResizeObserver(sync) : undefined;
      if (host instanceof HTMLElement) ro?.observe(host);
      window.addEventListener("resize", sync);
      return () => {
        cancelAnimationFrame(frame);
        ro?.disconnect();
        window.removeEventListener("resize", sync);
      };
    },
  );

  const insertSlashSuggestion = (item: typeof TERMINAL_STAGE_SUGGESTION) => {
    const start = slashStart();
    if (start === null) return;
    const current = text();
    const pos = Math.min(cursor(), current.length);
    const insert = item.insertText.endsWith(" ") ? item.insertText : `${item.insertText} `;
    const next = `${current.slice(0, start)}${insert}${current.slice(pos)}`;
    const nextCursor = start + insert.length;
    setText(next);
    setSlashStart(null);
    setCursor(nextCursor);
    queueMicrotask(() => {
      if (!textareaRef) return;
      textareaRef.focus({ preventScroll: true });
      textareaRef.setSelectionRange(nextCursor, nextCursor);
      resizeInput();
    });
  };

  const clearInput = () => {
    setText("");
    attach.clear();
    resizeState.measuredLength = 0;
    if (textareaRef) textareaRef.style.height = "";
  };

  const withdrawQueuedPrompt = (item: TerminalQueuedPrompt) => {
    cancelAutoPending();
    props.onWithdrawQueued?.(item);
    const existing = text();
    const restored = existing.trim() ? `${item.text}\n${existing}` : item.text;
    setText(restored);
    attach.set([...item.images, ...attach.images()]);
    queueMicrotask(() => {
      if (!textareaRef) return;
      textareaRef.focus({ preventScroll: true });
      textareaRef.setSelectionRange(restored.length, restored.length);
      resizeInput();
    });
  };

  const submit = async (autoSubmit: boolean, fromHome = false) => {
    cancelAutoPending();
    if (!fromHome && textareaRef && textareaRef.value !== text()) {
      setText(textareaRef.value);
    }
    if (disabled()) return;
    const threadId = props.threadId;
    const currentText = text();
    const currentImages = attach.images();
    const sameDraft = () => currentText === text() && currentImages === attach.images();
    if (
      autoSubmit &&
      !fromHome &&
      props.agy &&
      props.onStageSubmit &&
      props.isStageCommand?.(currentText)
    ) {
      setSending(true);
      try {
        const accepted = await props.onStageSubmit(
          currentText,
          currentImages.map((image) => ({ ...image })),
        );
        if (accepted) {
          if (!disposed && props.threadId === threadId) {
            if (sameDraft()) {
              clearInput();
              saveSessionDraft(terminalDraftKey(threadId), "", []);
            }
          } else {
            saveSessionDraft(terminalDraftKey(threadId), "", []);
          }
        }
      } catch (error) {
        if (!disposed) showToast(`创建 Stage 失败：${error}`);
      } finally {
        if (!disposed) setSending(false);
      }
      return;
    }
    if (
      autoSubmit &&
      !fromHome &&
      props.agy &&
      (props.running || props.starting) &&
      props.onEnqueue &&
      !isAgySlashUiCommand(currentText)
    ) {
      props.onEnqueue(currentText, currentImages.map((image) => ({ ...image })));
      clearInput();
      saveSessionDraft(terminalDraftKey(threadId), "", []);
      return;
    }
    if (autoSubmit && !fromHome && props.agy && !props.running) {
      dropTerminalQueuedPromptsMatching(threadId, currentText, currentImages);
    }
    setSending(true);
    try {
      const paths = currentImages.length > 0
        ? await api.saveTerminalAttachments(currentImages.map((image) => ({ ...image })))
        : [];
      if (disposed || props.threadId !== threadId) return;
      if (fromHome && (!sameDraft() || props.autoSendState !== "ready")) return;
      if (paths.length !== currentImages.length) throw new Error("部分附件未能写入终端草稿");
      let payload: string;
      let attachments: TerminalSendAttachments | undefined;
      if (props.nativeImagePaste && paths.length > 0) {
        const partitioned = partitionAgyAttachmentPaths(paths);
        if (partitioned.nativeImagePaths.length > 0) {
          payload = currentText.replace(/\r\n/g, "\n").trim();
          attachments = partitioned;
        } else {
          payload = formatTerminalPromptWithPaths(currentText, paths);
        }
      } else {
        payload = !props.agy && paths.length === 0 ? currentText : formatTerminalPromptWithPaths(currentText, paths);
      }
      const hasNativeImages = (attachments?.nativeImagePaths.length ?? 0) > 0;
      if ((!payload && !hasNativeImages) || (fromHome && payload && (payload.trimStart().startsWith("/") || /[\x00-\x09\x0b\x0c\x0e-\x1f\x7f]/.test(payload)))) return;
      const accepted = await props.onSend(payload, autoSubmit, attachments);
      if (!accepted) {
        if (!disposed) showToast("未确认写入终端，已保留草稿");
        return;
      }
      if (!disposed && props.threadId === threadId && sameDraft()) {
        clearInput();
        saveSessionDraft(terminalDraftKey(threadId), "", []);
      }
    } catch (error) {
      if (!disposed) showToast(`发送失败：${error}`);
    } finally {
      if (!disposed) setSending(false);
    }
  };

  createEffect(() => {
    if (!autoPending() || !autoSendDraft) return;
    const draft = autoSendDraft;
    const images = attach.images();
    if (text() !== draft.text || images.length !== draft.images.length || images.some((image, index) => {
      const seed = draft.images[index];
      return image.name !== seed.name || image.mimeType !== seed.mimeType || image.data !== seed.data || image.uri !== seed.uri;
    })) return "cancelled";
    if (props.autoSendState === "cancelled") return "cancelled";
    if (props.autoSendState === "ready" && !disabled()) return "ready";
  }, (decision) => {
    if (decision === "cancelled") cancelAutoPending();
    if (decision === "ready") void submit(true, true);
  });

  const onKeyDown = (e: KeyboardEvent) => {
    if (isPasteFilePathsShortcut(e)) {
      cancelAutoPending();
      e.preventDefault();
      e.stopPropagation();
      pasteAsPaths = true;
      insertClipboardFilePaths();
      queueMicrotask(() => {
        pasteAsPaths = false;
      });
      return;
    }
    const suggestions = slashSuggestions();
    if (suggestions.length > 0) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setActiveSlashIndex((i) => (i + 1) % suggestions.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setActiveSlashIndex((i) => (i - 1 + suggestions.length) % suggestions.length);
        return;
      }
      if (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey && !e.isComposing && e.keyCode !== 229)) {
        e.preventDefault();
        insertSlashSuggestion(suggestions[activeSlashIndex()] ?? suggestions[0]);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        setSlashStart(null);
        return;
      }
    }
    if (e.key === "Enter" && isTouchDevice() && !e.metaKey && !e.ctrlKey) return;
    if (props.agy && e.key === "Enter" && !e.shiftKey && !e.isComposing && e.keyCode !== 229) {
      e.preventDefault();
      const firstQueued = props.queuedItems?.[0];
      if (empty() && firstQueued && props.terminalReady && !props.starting && (!props.running || props.supportsSteer)) {
        props.onSendQueuedNow?.(firstQueued, !!props.running);
        return;
      }
      void submit(true);
    }
  };

  const onPaste = (e: ClipboardEvent) => {
    cancelAutoPending();
    const asPaths = pasteAsPaths;
    pasteAsPaths = false;
    if (asPaths) {
      e.preventDefault();
      insertClipboardFilePaths(e.clipboardData);
      return;
    }

    const items = e.clipboardData?.items ?? [];
    const { files, oversized } = clipboardFiles(items);
    if (files.length > 0) {
      e.preventDefault();
      void Promise.all(files.map(fileToAttachment)).then(attach.add);
      if (oversized > 0) {
        void api.clipboardFilePaths()
          .then((paths) => {
            if (paths.length > 0) void attach.addPaths(paths);
            else showToast(`附件过大：单个文件不能超过 ${MAX_ATTACHMENT_BYTES / 1024 / 1024}MB`);
          })
          .catch(() => {
            showToast(`附件过大：单个文件不能超过 ${MAX_ATTACHMENT_BYTES / 1024 / 1024}MB`);
          });
      }
      return;
    }
    if (oversized > 0) {
      e.preventDefault();
      void api.clipboardFilePaths()
        .then((paths) => {
          if (paths.length > 0) void attach.addPaths(paths);
          else showToast(`附件过大：单个文件不能超过 ${MAX_ATTACHMENT_BYTES / 1024 / 1024}MB`);
        })
        .catch(() => {
          showToast(`附件过大：单个文件不能超过 ${MAX_ATTACHMENT_BYTES / 1024 / 1024}MB`);
        });
      return;
    }

    let plainText = "";
    try {
      plainText = e.clipboardData?.getData("text/plain") ?? "";
    } catch {
      plainText = "";
    }
    if (!plainText) {
      void (async () => {
        try {
          const paths = await api.clipboardFilePaths();
          if (paths.length > 0) {
            await attach.addPaths(paths);
            return;
          }
        } catch {
          // 忽略原生剪贴板路径探测异常，继续尝试位图截图
        }
        try {
          const img = await api.clipboardImage();
          if (img) attach.add([img]);
        } catch {
          // 忽略原生剪贴板图片探测异常
        }
      })();
    }
  };

  const cliLabel = () => props.cliLabel ?? "反重力 CLI";
  const steerKeyLabel = () => props.steerKeyLabel ?? "Alt+M";
  const target = () => props.agy ? cliLabel() : "终端";
  const queuedCount = () => props.queuedItems?.length ?? 0;
  const hintText = () => {
    if (sending()) return props.starting ? `正在等待 ${cliLabel()} 就绪…` : `正在发送到 ${cliLabel()}…`;
    if (autoPending()) {
      return props.starting
        ? `正在启动 ${cliLabel()}，就绪后自动发送；编辑草稿或操作终端可取消`
        : `${cliLabel()} 就绪后自动发送；编辑草稿或操作终端可取消`;
    }
    if (props.starting) return `正在启动 ${cliLabel()}，可先点发送，消息将在就绪后提交`;
    if (!props.terminalReady) {
      return canSubmitOfflineStage()
        ? "终端未运行 · 可直接发送 /stage 开启独立 Stage 会话"
        : "终端未运行，启动就绪后可发送";
    }
    if (!props.agy) return "草稿不会自动执行；核对后点击发送，内容可能作为命令执行";
    if (props.waitingAsk) {
      return `${cliLabel()} 正在等待上方提问的回答，请在卡片中选择或放大终端窗口响应`;
    }
    if (queuedCount() > 0 && props.running && props.supportsSteer) {
      return props.swarmParked
        ? `已排队 ${queuedCount()} 条 · 输入为空时按 Enter 直接发给协调者`
        : `已排队 ${queuedCount()} 条 · 输入为空时按 Enter 立即引导（${steerKeyLabel()}）`;
    }
    if (props.swarmParked) {
      return "蜂群成员后台执行中 · 可点看板查看进度、点管理打开 /agents，或点右侧停止按钮中止蜂群";
    }
    if (props.canStop) {
      return "CLI 执行中 · 输入并回车加入队列，或点右侧停止按钮中止当前轮次";
    }
    return "Enter 发送 · Shift+Enter 换行 · 支持 Ctrl+V 粘贴截图/文件与拖入附件";
  };

  const fillButton = () => (
    <Show when={props.agy}>
      <button
        type="button"
        class="terminal-composer-fill"
        disabled={empty() || (!props.terminalReady && !props.starting) || sending()}
        title="仅将内容粘贴到 CLI 输入框，不自动回车"
        onClick={() => { dismiss(); void submit(false); }}
      >
        仅填入
      </button>
    </Show>
  );
  const taskPanels = () => (
    <>
      <Show when={swarm()}>
        {(sw) => (
          <section
            class={["terminal-swarm-panel", { active: sw().activeWorkers > 0 }]}
            aria-label="蜂群协作状态"
          >
            <div class="terminal-swarm-head">
              <span
                class={["terminal-swarm-dot", { running: sw().activeWorkers > 0 }]}
                aria-hidden="true"
              />
              <span class="terminal-swarm-title" title={sw().goalLine || sw().title}>
                蜂群 · {sw().title}
              </span>
              <span class="terminal-swarm-count">
                {sw().activeWorkers > 0
                  ? `${sw().activeWorkers}/${Math.max(sw().totalWorkers, sw().activeWorkers)} 运行中`
                  : sw().waitingWorkers > 0
                    ? `${sw().waitingWorkers} 成员待命`
                    : sw().workers.length > 0
                      ? "已结束"
                      : "已初始化"}
              </span>
              <Show when={sw().postCount > 0}>
                <span class="terminal-swarm-posts">{sw().postCount} 条看板</span>
              </Show>
              <Show when={sw().activeWorkers > 0 && props.onManageSwarmAgents && props.terminalReady}>
                <button
                  type="button"
                  class="terminal-swarm-action"
                  title="放大终端并打开 /agents 查看或按 K 终止单个蜂群成员"
                  onClick={() => { dismiss(); props.onManageSwarmAgents?.(); }}
                >
                  管理
                </button>
              </Show>
              <Show when={props.onToggleSwarmBoard && props.terminalReady}>
                <button
                  type="button"
                  class="terminal-swarm-action"
                  title="放大终端并打开/关闭蜂群看板（Alt+S）"
                  onClick={() => { dismiss(); props.onToggleSwarmBoard?.(); }}
                >
                  <IconTerminal size={12} />看板
                </button>
              </Show>
              <Show when={sw().workers.length > 0 || !!sw().latestPost}>
                <button
                  type="button"
                  class="terminal-swarm-toggle"
                  aria-expanded={swarmExpanded() ? "true" : "false"}
                  onClick={() => setSwarmExpandedOverride(!swarmExpanded())}
                >
                  {swarmExpanded() ? "收起" : "详情"}
                  <IconChevron size={12} open={swarmExpanded()} />
                </button>
              </Show>
            </div>
            <Show when={swarmExpanded() && (sw().workers.length > 0 || !!sw().latestPost)}>
              <div class="terminal-swarm-body">
                <Show when={sw().workers.length > 0}>
                  <div class="terminal-swarm-workers">
                    <For each={sw().workers}>
                      {(member) => (
                        <div class={["terminal-swarm-worker", `state-${member.state}`]}>
                          <span class="terminal-swarm-worker-dot" aria-hidden="true" />
                          <span class="terminal-swarm-worker-name">{member.name}</span>
                          <span class="terminal-swarm-worker-task" title={member.task || member.name}>
                            {member.task || "协作中"}
                          </span>
                          <span class="terminal-swarm-worker-state">
                            {swarmMemberStateLabel(member.state)}
                            <Show when={member.lastPostSeq}>
                              {(seq) => ` · #${seq()}`}
                            </Show>
                          </span>
                        </div>
                      )}
                    </For>
                  </div>
                </Show>
                <Show when={sw().latestPost}>
                  {(post) => (
                    <div
                      class="terminal-swarm-latest"
                      title={`#${post().seq} ${post().agent} (${post().time}): ${post().summary}`}
                    >
                      <span class="terminal-swarm-latest-tag">#{post().seq} {post().agent}</span>
                      <span class="terminal-swarm-latest-text">{post().summary}</span>
                    </div>
                  )}
                </Show>
              </div>
            </Show>
          </section>
        )}
      </Show>
      <Show when={background().length > 0}>
        <section class="background-tasks" aria-label="后台任务">
          <div class="background-tasks-head">
            <span class="background-tasks-title">后台任务</span>
            <span class="background-tasks-count">
              {backgroundRunning() ? `${backgroundRunning()} 运行中` : "全部已结束"}
            </span>
            <Show when={backgroundHidden() > 0}>
              <button
                type="button"
                class="background-tasks-toggle"
                aria-expanded={showFinishedTasks() ? "true" : "false"}
                onClick={() => setShowFinishedTasks(!showFinishedTasks())}
              >
                {showFinishedTasks() ? "收起" : "查看已结束"} {backgroundHidden()}
                <IconChevron size={12} open={showFinishedTasks()} />
              </button>
            </Show>
          </div>
          <Show when={visibleBackground().length > 0}>
            <div class="background-tasks-list">
              <For each={visibleBackground()}>
                {(task) => (
                  <div class={["background-tasks-row", { running: task.running }]}>
                    <span class="background-tasks-command" title={task.command}>
                      {task.command || "（命令未记录）"}
                    </span>
                    <span class="background-tasks-meta">
                      {task.running
                        ? task.startedAt == null
                          ? "运行中"
                          : `运行 ${fmtDuration(Math.max(0, runClock() - task.startedAt)) || "0s"}`
                        : task.status === "cancelled"
                          ? "已停止"
                          : task.status === "failed"
                            ? "已失败"
                            : "已结束"} · #{task.shortId}
                    </span>
                    <Show when={task.running && props.onOpenTasks && props.terminalReady}>
                      <button
                        type="button"
                        class="background-tasks-stop"
                        title="放大终端并打开 /tasks 查看或停止后台任务"
                        aria-label={`在终端管理后台任务 ${task.shortId}`}
                        onClick={() => { dismiss(); props.onOpenTasks?.(); }}
                      >
                        <IconTerminal size={12} />管理
                      </button>
                    </Show>
                  </div>
                )}
              </For>
            </div>
          </Show>
        </section>
      </Show>
    </>
  );
  const hasTasks = () => !!swarm() || background().length > 0;
  const taskSummary = createMemo(() => {
    const team = swarm();
    return [
      team && `协作 ${team.activeWorkers}/${Math.max(team.totalWorkers, team.activeWorkers)}`,
      background().length ? `任务 ${backgroundRunning()}` : "",
    ].filter(Boolean).join(" · ");
  });
  const openTerminal = () => { dismiss(); props.mobileTerminal?.(); };

  return (
    <div class="terminal-composer-stack">
      <Show when={compact()} fallback={taskPanels()}>
        <Show when={props.mobileTerminal || hasTasks()}>
          <div class="mobile-cli-status">
            <Show when={props.mobileTerminal}>
              <button type="button" class="terminal-pip-icon-btn" aria-label="放大终端" onClick={openTerminal}>
                <IconTerminal size={16} />
                <span role="status">{cliLabel()} · {props.mobileStatus}</span>
              </button>
            </Show>
            <Show when={hasTasks()}>
              <button type="button" aria-haspopup="dialog" aria-label="查看任务详情"
                aria-expanded={sheet() === "tasks" ? "true" : "false"} onClick={() => setSheet("tasks")}>
                <span>{taskSummary()}</span>
                <IconChevron size={12} open />
              </button>
            </Show>
          </div>
        </Show>
        <Show when={sheet() === "tasks"}>
          <MobileChatSheet title="任务详情" onClose={dismiss}>
            <div class="mobile-cli-details">{cliLabel()} · {props.mobileStatus}</div>
            <Show when={hasTasks()} fallback={<p>当前任务已结束</p>}>{taskPanels()}</Show>
          </MobileChatSheet>
        </Show>
      </Show>
      <Show when={queuedCount() > 0}>
        <div class="prompt-queue" aria-label="待发送提示词">
          <div class="prompt-queue-head">
            <span>待发送</span>
            <small>
              {props.queueHeld
                ? "已停止，可手动发送或撤回"
                : props.running && props.supportsSteer
                  ? props.swarmParked
                    ? "蜂群完成后自动发送；空输入回车可直接发给协调者"
                    : "当前任务结束后自动发送；空输入回车可立即引导"
                  : "当前任务结束后自动发送"}
            </small>
          </div>
          <For each={props.queuedItems}>
            {(item, index) => {
              const isDispatching = () => !!props.dispatchingQueueIds?.has(item.id);
              const isFailed = () => !!props.failedQueueIds?.has(item.id);
              const shownQueueText = () => promptDisplayOf(item.text) ?? item.text;
              return (
                <div class={["prompt-queue-item", { failed: isFailed() }]}>
                  <span class="prompt-queue-index">{index() + 1}</span>
                  <span class="prompt-queue-text" title={shownQueueText()}>{shownQueueText() || "附件"}</span>
                  <Show when={item.images.length > 0}>
                    <span class="prompt-history-attach" title={`${item.images.length} 个附件`}>
                      <IconFile size={12} />
                      {item.images.length}
                    </span>
                  </Show>
                  <button
                    type="button"
                    class="prompt-queue-action"
                    disabled={isDispatching()}
                    onClick={() => withdrawQueuedPrompt(item)}
                    title="撤回到输入框"
                  >
                    <IconUndo size={13} />
                    撤回
                  </button>
                  <button
                    type="button"
                    class="prompt-queue-action send-now"
                    disabled={isDispatching() || !props.terminalReady || (!!props.running && !props.supportsSteer)}
                    onClick={() => props.onSendQueuedNow?.(item, !!props.running)}
                    title={
                      isFailed()
                        ? "重试发送"
                        : props.running
                          ? props.supportsSteer
                            ? props.swarmParked
                              ? "立即发送给协调者（Enter）"
                              : `立即作为引导发送（${steerKeyLabel()}）`
                            : "等待当前轮次结束后自动发送"
                          : "立即发送"
                    }
                  >
                    <IconSend size={13} />
                    {isDispatching() ? "发送中" : "发送"}
                  </button>
                </div>
              );
            }}
          </For>
        </div>
      </Show>
      {props.topSlot}
      <div class={["composer", "terminal-composer", { "is-dragging": attach.dragging() }]}>
        <ImageAttachmentStrip images={attach.images()} onRemove={(index) => { cancelAutoPending(); attach.remove(index); }} />
        <Show when={slashSuggestions().length > 0}>
          <div ref={slashMenuRef} class="slash-menu" role="listbox" aria-label="Nova 快捷指令">
            <div class="slash-menu-head">Nova 指令</div>
            <For each={slashSuggestions()}>
              {(item, index) => (
                <button
                  type="button"
                  role="option"
                  aria-selected={index() === activeSlashIndex() ? "true" : "false"}
                  class={{ "slash-item": true, active: index() === activeSlashIndex() }}
                  onMouseEnter={() => setActiveSlashIndex(index())}
                  onMouseDown={(e) => {
                    e.preventDefault();
                    insertSlashSuggestion(item);
                  }}
                >
                  <span class="slash-title">{item.title}</span>
                  <span class="slash-detail">{item.detail}</span>
                  <span class="slash-kind">{item.kind}</span>
                </button>
              )}
            </For>
          </div>
        </Show>
        <div class="composer-input-wrap">
          <textarea
            ref={textareaRef}
            class="composer-input terminal-composer-input"
            placeholder={
              !props.agy
                ? "终端草稿 · 核对后点击发送"
                : props.waitingAsk
                  ? `${cliLabel()} 正在等待上方提问的回答，请在卡片中作答或放大终端响应`
                  : isTouchDevice()
                    ? props.running ? "输入新消息，点发送加入队列" : `输入内容发送给 ${cliLabel()}，回车换行`
                    : props.running
                    ? props.swarmParked
                      ? "蜂群成员后台执行中…输入并回车加入队列；输入为空时回车可直接发给协调者"
                      : props.supportsSteer
                        ? `${cliLabel()} 正在工作…输入并回车加入队列；输入为空时回车可立即引导`
                        : `${cliLabel()} 正在工作…输入并回车加入队列，任务结束后自动发送`
                    : `输入内容发送给 ${cliLabel()}（Enter 发送，Shift+Enter 换行）`
            }
            value={text()}
            readonly={sending()}
            onInput={(e) => {
              cancelAutoPending();
              setText(e.currentTarget.value);
              updateSlashState(e.currentTarget, true);
            }}
            onCompositionEnd={(e) => {
              cancelAutoPending();
              if (e.currentTarget.value !== text()) {
                setText(e.currentTarget.value);
                updateSlashState(e.currentTarget, true);
              }
            }}
            onClick={(e) => updateSlashState(e.currentTarget, false)}
            onKeyUp={(e) => {
              if (e.key !== "Escape") updateSlashState(e.currentTarget, false);
            }}
            onKeyDown={onKeyDown}
            onPaste={onPaste}
            rows={2}
          />
        </div>
        <div class="composer-bar terminal-composer-bar">
          <button
            type="button"
            class="terminal-composer-attach"
            title="选择本地文件或图片作为附件"
            onClick={() => void pickAttachments()}
          >
            <IconPaperclip size={14} />
            <span>附件</span>
          </button>
          <Show when={compact()} fallback={props.barSlot}>
            <button type="button" class="terminal-composer-attach" aria-haspopup="dialog"
              aria-expanded={sheet() === "more" ? "true" : "false"} onClick={() => setSheet("more")}>更多</button>
            <Show when={sheet() === "more"}>
              <MobileChatSheet title="终端操作" onClose={dismiss}>
                <div class="terminal-mobile-options">
                  {props.barSlot}
                  <Show when={props.mobileTerminal}>
                    <button type="button" class="terminal-composer-attach" onClick={openTerminal}>
                      <IconTerminal size={16} />打开终端
                    </button>
                  </Show>
                  {fillButton()}
                </div>
              </MobileChatSheet>
            </Show>
          </Show>
          <span class="terminal-composer-hint" title={hintText()}>
            {hintText()}
          </span>
          <div class="composer-actions">
            <Show when={props.canStop}>
              <button
                type="button"
                class="composer-btn stop"
                disabled={!props.terminalReady}
                title={
                  props.swarmParked
                    ? "停止蜂群（中止后台成员并恢复会话）"
                    : (props.stopTitle || "停止当前任务（向 CLI 发送 Esc）")
                }
                aria-label={props.swarmParked ? "停止蜂群协作" : "停止当前任务"}
                onClick={() => props.onStop()}
              >
                <IconStop size={15} />
              </button>
            </Show>
            <Show when={!compact()}>{fillButton()}</Show>
            <button
              type="button"
              class="composer-btn send"
              disabled={disabled()}
              title={
                props.agy
                  ? props.running
                    ? "加入待发送队列（Enter）"
                    : `发送到 ${cliLabel()}（Enter）`
                  : "发送到终端并回车，可能执行命令"
              }
              aria-label={`发送到${target()}`}
              onClick={() => void submit(true)}
            >
              <IconSend size={16} />
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}

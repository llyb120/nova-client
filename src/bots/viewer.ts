import { invoke } from "@tauri-apps/api/core";
import { createSignal } from "solid-js";
import { starlinkStatus } from "../starlink/bridge";
import { hostTabSession, hostWindowTabs } from "../starlink/windowTabs";
import { stale, type Action, type View, type Entry, type snapshot, type earlier } from "./exchange";

export function remoteSession() {
  const status = starlinkStatus();
  return status.active && status.state === "connected" && status.targetId && hostWindowTabs()?.personalBots === 2
    ? hostTabSession() : undefined;
}

// The read-only index is optional so a mixed-version Starlink desktop can
// still open Bots on a Host that only implements the original detail read.
export function remoteIndexSession() {
  return hostWindowTabs()?.personalBotIndex === true ? remoteSession() : undefined;
}

export function outdatedHost() {
  const status = starlinkStatus();
  return status.active && status.state === "connected" && !!hostTabSession() && !remoteSession();
}

// No browser storage. Even late replies belong to exactly one paired socket.
export const [entries, setEntries] = createSignal<Entry[]>([]);
export const [detail, setDetail] = createSignal<View>();
export const [unreadLines, setUnreadLines] = createSignal(0);
export const [olderTasks, setOlderTasks] = createSignal(0);
export const [waiting, setWaiting] = createSignal<string[]>([]);
export const [loaded, setLoaded] = createSignal(false);
export const [notice, setNotice] = createSignal("");
export const [indexNotice, setIndexNotice] = createSignal("");
export const drafts = new Map<string, { request: string; text: string }>();
let generation = 0;
let reading = 0;
let indexing = 0;
let readingNow: { id: string; session: string; result: Promise<string | undefined> } | undefined;
let indexingNow: { session: string; result: Promise<boolean> } | undefined;
export function pauseViewer() {
  reading++;
  readingNow = undefined;
  setWaiting([]);
  setDetail(undefined);
  setNotice("");
  setUnreadLines(0);
  setOlderTasks(0);
}
export function clearViewer(disconnected = false) {
  generation++;
  indexing++;
  indexingNow = undefined;
  pauseViewer();
  setLoaded(false);
  setEntries([]);
  setIndexNotice("");
  if (disconnected) drafts.clear();
}

export async function ask<T>(action: Action): Promise<T> {
  const session = remoteSession(), ticket = generation;
  if (!session) throw Error("请重新连接目标机并打开 Bot");
  try {
    return await invoke<T>("host_bot_request", { session, action });
  } finally {
    if (session !== remoteSession() || ticket !== generation) throw Error("目标机连接已变化，请重连并核对 Bot 列表后再试");
  }
}

function updateIndex(index: Entry[]) {
  if (!Array.isArray(index) || index.some(b => typeof b?.id !== "string" || typeof b?.name !== "string")) {
    throw Error("目标机返回了无效的 Bot 目录");
  }
  const old = entries();
  if (old.length !== index.length || index.some((b, i) => b.id !== old[i]?.id || b.name !== old[i]?.name)) {
    setEntries(index);
    const ids = new Set(index.map(b => b.id));
    for (const key of drafts.keys()) if (!ids.has(key)) drafts.delete(key);
  }
  setLoaded(true);
}

export function refreshDirectory(force = false): Promise<boolean> {
  const session = remoteIndexSession();
  if (!session) return Promise.resolve(false);
  if (!force && indexingNow?.session === session) return indexingNow.result;
  const ticket = ++indexing;
  const current = () => ticket === indexing && session === remoteIndexSession();
  const result = ask<Entry[]>({ kind: "index" })
    .then(index => {
      if (!current()) return false;
      updateIndex(index);
      setIndexNotice("");
      return true;
    }).catch(() => {
      if (current()) setIndexNotice("无法读取目标机 Bot 列表");
      return false;
    }).finally(() => {
      if (indexingNow?.result === result) indexingNow = undefined;
    });
  indexingNow = { session, result };
  return result;
}

export function refresh(id: string, selected: () => boolean): Promise<string | undefined> {
  const session = remoteSession();
  if (!session) return Promise.resolve(undefined);
  if (readingNow?.session === session && readingNow.id === id) return readingNow.result;
  const ticket = ++reading;
  const current = () => ticket === reading && session === remoteSession() && selected();
  const result = readDetail(id, current).finally(() => {
    if (readingNow?.result === result) readingNow = undefined;
  });
  readingNow = { id, session, result };
  return result;
}

async function readDetail(id: string, current: () => boolean) {
  const cached = detail();
  const revision = cached?.id === id ? cached.revision : undefined;
  try {
    const result = await ask<ReturnType<typeof snapshot> & { waiting?: string[] }>({kind: "read", id, revision});
    if (!current()) return;
    const prev = detail();
    if (!Array.isArray(result.index) || (!result.bot && result.index.length && (!id || prev?.id !== id))) {
      throw Error("目标机没有返回所选 Bot 的内容");
    }
    setNotice("");
    if (result.bot && (!prev || result.bot.id !== prev.id || result.bot.revision >= prev.revision)) {
      const {bot, lineCount, taskCursor} = result;
      const start = lineCount! - bot.lines.length;
      const oldStart = unreadLines();
      if (prev?.id === bot.id && oldStart < start && oldStart + prev.lines.length >= start) {
        bot.lines = [...prev.lines.slice(0, start - oldStart), ...bot.lines];
      }
      setUnreadLines(lineCount! - bot.lines.length);
      setOlderTasks(taskCursor!);
      setDetail(bot);
    } else if (!result.index.length) setDetail(undefined);
    setWaiting(result.waiting ?? []);
    if (!remoteIndexSession()) updateIndex(result.index);
    // Solid commits signals later. Reading detail() here would select the old
    // Bot again and alternate the two IDs on every poll.
    return result.bot?.id ?? (result.index.length ? id : "");
  } catch {
    if (current()) setNotice("无法读取目标机 Bot，请检查主窗口和 Starlink 连接。");
  }
}

export async function loadOlder(kind: "history" | "tasks") {
  const b = detail();
  const before = kind === "history" ? unreadLines() : olderTasks();
  if (!b || !before) return;
  const {lines, tasks} = await ask<ReturnType<typeof earlier>>({kind, id: b.id, revision: b.revision, before});
  if (detail() !== b) throw Error(stale);
  const ids = new Set(b.tasks.map(t => t.id));
  setDetail({ ...b, lines: [...lines, ...b.lines], tasks: [...tasks.filter(t => !ids.has(t.id)), ...b.tasks] });
  if (kind === "history") setUnreadLines(before - lines.length);
  else setOlderTasks(before - tasks.length);
}

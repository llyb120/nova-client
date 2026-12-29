// The target computer owns this store. A paired viewer receives projections
// through host_bot_request; it cannot pass in a writable Bot or database path.
import type { Bot, ChatLine } from "./conversation";
import { stale } from "./exchange";
import { latestVisibleHumanTurn } from "./routing";

export type Summary = { id: string; name: string; wake: boolean };
type Row = { bot: Bot; total: number };
export type BotCreation = { bot: Bot; scope: string };
type Call = <T>(op: Record<string, unknown>) => Promise<T>;

export function hostStore(call: Call, put: (row: Row) => void, deleted: (id: string) => void) {
  // Serialize callbacks in this renderer and check the revision again inside
  // the SQL transaction. Never retry a callback against a changed record.
  const pending = new Map<string, Promise<unknown>>();
  function locked<T>(id: string, operation: () => Promise<T>): Promise<T> {
    const result = (pending.get(id) ?? Promise.resolve()).catch(() => {}).then(operation);
    pending.set(id, result);
    const clear = () => { if (pending.get(id) === result) pending.delete(id); };
    void result.then(clear, clear);
    return result;
  }
  const record = (id: string) => call<Row | null>({ kind: "read", id });
  return {
    index: () => call<Summary[]>({ kind: "index" }),
    prepareCreate: (scope: string) => call<string>({kind:"prepareCreate",scope}),
    cancelCreate: (id:string,scope:string) => call({kind:"cancelCreate",id,scope}),
    line: (id: string, line: string) => call<ChatLine | null>({ kind: "line", id, line }),
    page: (id: string, revision: number, before: number) =>
      call<ChatLine[]>({ kind: "page", id, revision, before }),
    read: (id: string) => locked(id, async () => {
      const row = await record(id);
      if (row) put(row);
      return row?.bot;
    }),
    edit: (id: string, change: (bot: Bot) => void | false, create?: BotCreation, remove = false, once?: string) => locked(id, async () => {
      const row = await record(id);
      if (create && row) {
        if (row.bot.name !== create.bot.name) throw Error(stale);
        put(row);
        return row.bot;
      }
      const bot = row?.bot ?? create?.bot;
      if (!bot || bot.id !== id) return null;
      // A native receipt may be replayed even after its original line has
      // paged out of the renderer. Check under the same per-Bot lock; SQL's
      // UNIQUE(bot,id) and revision CAS also protect the committing writer.
      // A lost acknowledgement can be repaired by publishing the durable
      // row without appending another line.
      if (row && once && (bot.lines.some(l => l.id === once) ||
          await call<ChatLine | null>({kind:"line", id, line:once}))) {
        // The exact line lookup may have observed a commit from another
        // renderer after our initial snapshot. Publish only a fresh row
        // (or remove a deleted Bot), never that older snapshot.
        const latest = await record(id);
        if (latest) put(latest);
        else deleted(id);
        return null;
      }
      const expected = row?.bot.revision ?? null, total = row?.total ?? 0;
      const originals = bot.lines.map(line => ({ id: line.id, text: JSON.stringify(line) }));
      if (change(bot) === false) return null;
      if (remove) {
        await call({ kind: "remove", id, expected });
        deleted(id);
        return bot;
      }
      // Persist just IDs in the same transaction, not the human message.
      // Bot/worker receipts never move focus; they can push it past the tail.
      bot.lastHumanTurn = latestVisibleHumanTurn(bot) ?? bot.lastHumanTurn;
      bot.revision++;
      const { lines, ...body } = bot;
      const changes = originals.flatMap((old, i) => {
        if (lines[i]?.id !== old.id) throw Error(stale);
        return JSON.stringify(lines[i]) === old.text ? [] : [{ seq: total - originals.length + i, row: lines[i] }];
      });
      const wake = !!bot.pending || !!bot.inbox?.length || bot.tasks.some(t => !t.answeredBy && !(t.phase === "waiting" && t.questionSkipped) && ["queued", "starting", "running", "cancelling", "waiting", "syncing"].includes(t.phase));
      const count = await call<number>({ kind: "commit", id, expected, ...(create && !row ? {scope:create.scope} : {}), body, wake, changes, append: lines.slice(originals.length) });
      put({bot, total: count});
      return bot;
    }),
  };
}

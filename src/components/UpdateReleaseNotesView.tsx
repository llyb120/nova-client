import { For, Show } from "solid-js";
import type { UpdateReleaseNotes } from "../types";

/** Human-readable registered release summaries only; plain text, no commit/PR bodies. */
export function UpdateReleaseNotesView(props: { notes?: UpdateReleaseNotes }) {
  return (
    <Show when={props.notes?.entries?.length} fallback={
      <p class="update-notes-unavailable">本版本暂无可用的中文更新日志。</p>
    }>
      <details class="update-notes" open>
        <summary>
          更新日志 <span class="update-notes-count">· {props.notes!.entries.length} 个版本</span>
        </summary>
        <div class="update-notes-scroll" role="region" aria-label="版本更新日志">
          <Show when={!props.notes!.coversInstalledVersion}>
            <p class="update-notes-hint">部分历史未登记或版本区间不完整，以下仅显示已知更新，可能包含已安装的变化。</p>
          </Show>
          <For each={[...props.notes!.entries].reverse()}>{entry => (
            <section class="update-notes-version" aria-label={`版本 v${entry.version}`}>
              <h4>v{entry.version}
                <Show when={entry.fromVersion}><span>相对 v{entry.fromVersion}</span></Show>
              </h4>
              <Show when={entry.summaries.length} fallback={
                <p class="update-notes-hint">
                  {entry.sameSource && entry.rangeComplete ? "与上一发布的源码相同，无新增变更。" : "本版本暂无已登记的中文说明。"}
                </p>
              }>
                <ul><For each={entry.summaries}>{line => <li>{line}</li>}</For></ul>
              </Show>
              <Show when={entry.missingPrs > 0}>
                <p class="update-notes-hint">另有 {entry.missingPrs} 项已合并的 PR 未登记中文摘要。</p>
              </Show>
              <Show when={entry.unknownCommits > 0}>
                <p class="update-notes-hint">另有 {entry.unknownCommits} 项直接变更或未能确认关联的记录。</p>
              </Show>
              <Show when={entry.omittedPrs > 0}>
                <p class="update-notes-hint">另有 {entry.omittedPrs} 项摘要未列出。</p>
              </Show>
              <Show when={!entry.rangeComplete}>
                <p class="update-notes-hint">此版本的部分历史或关联记录无法核实。</p>
              </Show>
            </section>
          )}</For>
        </div>
      </details>
    </Show>
  );
}

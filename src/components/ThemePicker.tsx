import { createMemo, For, Show } from "solid-js";
import { selectJeanneDuel, selectThemeSeries, setTheme, state } from "../store";
import { canAccessTheme, getThemeMeta, JEANNE_DUEL_LABEL, seriesForTheme, visibleThemeSeries } from "../themes";
import {
  IconBlueprint, IconCheck, IconKidHat, IconNyankoCat, IconOldSword, IconPrism, IconStarlight, IconTwinSwords,
} from "./icons";
import "./ThemePicker.css";
import "./fate/palette.css";
import "./shinjuku/palette.css";

function WorldlineIcon() {
  return (
    <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round">
      <circle cx="12" cy="12" r="9" />
      <path d="M12 5v7l4 2M3 12h2m14 0h2M12 19v2" />
    </svg>
  );
}

function CrownIcon() {
  return (
    <svg width="15" height="15" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
      <path d="m2 6 5.8 4L12 3l4.2 7L22 6l-2.4 10H4.4zM5 18h14v2H5z" />
    </svg>
  );
}

function MasterIcon() {
  return (
    <svg width="15" height="15" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
      <path d="M12 0l2 7-1 2 6-1 4 2-4 1-6-1 1 4-2 10-2-10 1-4-6 1-4-1 4-2 6 1-1-2z" />
    </svg>
  );
}

function LanceIcon() {
  return (
    <svg width="15" height="15" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
      <path d="M22 2 17 15l-2.1-2.2L3.5 22 2 20.5 11.2 9 9 7zM13 10l2 1 4-6z" fill-rule="evenodd" />
    </svg>
  );
}

const seriesIcons = {
  classic: IconPrism, xuandi: IconOldSword, zhaolie: IconTwinSwords,
  natsume: IconNyankoCat, conan: IconKidHat, steins: WorldlineIcon, fate: IconTwinSwords,
  shinjuku: IconStarlight,
};

export function ThemeGallery() {
  const series = createMemo(() => visibleThemeSeries(state.settings?.relayToken));
  return (
    <section class="settings-group">
      <h3 class="settings-group-title">主题系列</h3>
      <p class="settings-group-desc">在首页切换系列内的样式。每个系列都会记住上次的选择。</p>
      <div class="theme-gallery">
        <For each={series()}>
          {item => {
            const Icon = seriesIcons[item.id];
            const active = () => seriesForTheme(state.theme).id === item.id;
            return (
              <button type="button" class="theme-series-card" data-series={item.id}
                aria-pressed={active() ? "true" : "false"} onClick={() => selectThemeSeries(item)}>
                <span class="series-art" aria-hidden="true"><Icon size={22} /></span>
                <span class="series-info"><strong>{item.title}</strong><small>{item.note}</small></span>
                <Show when={active()}><IconCheck size={16} /></Show>
              </button>
            );
          }}
        </For>
      </div>
    </section>
  );
}

/** 只挂在首页。隐藏的世界线不出现在常规的样式列表里。 */
export function HomeThemePicker() {
  const series = createMemo(() => seriesForTheme(state.theme));
  const choices = createMemo(() => series().themeIds.filter(id => canAccessTheme(id, state.settings?.relayToken)));
  return (
    <Show when={choices().length > 1}>
      <div class="home-theme-picker" role="group" aria-label={`${series().title}样式`}>
        <For each={choices()}>
          {id => {
            const meta = getThemeMeta(id);
            const duel = id === "fate-jeanne";
            const title = duel ? JEANNE_DUEL_LABEL : meta.title;
            const active = () => state.theme === id || (duel && state.theme === "fate-jeanne-alter");
            const Icon = id === "fate-gilgamesh" ? CrownIcon : id === "fate-lancer" ? LanceIcon
              : id === "fate-kiritsugu" ? MasterIcon
              : duel ? IconTwinSwords
              : meta.mode === "dark" ? IconStarlight : id === "rainbow" ? IconPrism : IconBlueprint;
            return (
              <button type="button" title={title} data-choice={id}
                aria-label={series().id === "fate" ? title : undefined} aria-pressed={active() ? "true" : "false"}
                onClick={() => {
                  if (active()) return;
                  if (duel) selectJeanneDuel();
                  else setTheme(id);
                }}>
                <Icon size={14} /><span>{duel ? JEANNE_DUEL_LABEL : meta.shortLabel}</span>
              </button>
            );
          }}
        </For>
      </div>
    </Show>
  );
}

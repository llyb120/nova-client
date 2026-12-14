import { createStore } from 'solid-js';

export const defaultSidebarLayout = { collapsed: false, collapsedProjects: [] as string[] };
const key = 'fd:sidebarLayout';
function validated(value: Partial<typeof defaultSidebarLayout> & { collapsedSessions?: unknown }): typeof defaultSidebarLayout {
  return {
    // 旧版没有单一偏好：有明确收起过的会话时沿用收起态。
    collapsed: typeof value.collapsed === 'boolean' ? value.collapsed
      : Array.isArray(value.collapsedSessions) && value.collapsedSessions.some(id => typeof id === 'string'),
    collapsedProjects: Array.isArray(value.collapsedProjects)
      ? value.collapsedProjects.filter((path): path is string => typeof path === 'string')
      : [],
  };
}
let initial = defaultSidebarLayout;
try {
  initial = validated(JSON.parse(localStorage.getItem(key) ?? 'null') ?? {});
} catch { /* 存储不可用或损坏时使用默认布局。 */ }
export const [sidebarLayout, updateSidebarLayout] = createStore(initial);
export function setSidebarLayout(patch: Partial<typeof defaultSidebarLayout>) {
  updateSidebarLayout(draft => {
    const next = validated({
      collapsed: patch.collapsed ?? draft.collapsed,
      collapsedProjects: patch.collapsedProjects ?? draft.collapsedProjects,
    });
    if (draft.collapsed !== next.collapsed) {
      draft.collapsed = next.collapsed;
    }
    if (patch.collapsedProjects !== undefined) {
      const nextSet = new Set(next.collapsedProjects);
      for (let i = draft.collapsedProjects.length - 1; i >= 0; i -= 1) {
        if (!nextSet.has(draft.collapsedProjects[i])) {
          draft.collapsedProjects.splice(i, 1);
        }
      }
      const existing = new Set(draft.collapsedProjects);
      for (const path of next.collapsedProjects) {
        if (!existing.has(path)) {
          draft.collapsedProjects.push(path);
          existing.add(path);
        }
      }
    }
    try {
      localStorage.setItem(key, JSON.stringify({
        collapsed: draft.collapsed,
        collapsedProjects: [...draft.collapsedProjects],
      }));
    } catch { /* 本次窗口内仍然生效。 */ }
  });
}

export const isSidebarCollapsed = () => sidebarLayout.collapsed;
export const setSidebarCollapsed = (collapsed: boolean) => setSidebarLayout({ collapsed });

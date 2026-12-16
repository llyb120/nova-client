import { createSignal } from "solid-js";

export const [cdpConnected, setCdpConnected] = createSignal(false);
export const [managedRunning, setManagedRunning] = createSignal(false);

export const [loginSyncId, setLoginSyncId] = createSignal<string | null>(null);

export function updateBrowserStatus(status: { cdpConnected: boolean; headlessConnected?: boolean; loginSyncId?: string | null }) {
  setLoginSyncId(status.loginSyncId ?? null);
  setCdpConnected(status.cdpConnected);
  setManagedRunning(!!status.headlessConnected);
}

export const chromeCdpGuide = [
  "请用剑来帮助我打开 Chrome 的远程调试设置。只用 list_windows、get_window_state 和 run_steps 操作本机界面，禁止使用终端、脚本或 browser_*。",
  "找到 Google Chrome 窗口。若未启动，请正常启动 Chrome，不添加启动参数。不读取网页内容、浏览器配置文件、登录凭据或调试地址。",
  "在新标签中打开 chrome://inspect/#remote-debugging 后立即停止操作。若无法打开或有策略限制，请告知我并停止。",
  "请提醒我亲自开启远程调试，回到 Nova 的「设置 → 剑来」点击「连接 CDP」，在 Chrome 核对并允许本次请求。禁止代我开关调试、点击授权、允许或确认。未连接时只能使用独立无头模式。",
].join("\n");

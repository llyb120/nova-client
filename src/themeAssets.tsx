import { type Component, Errored, lazy, onSettled } from "solid-js";
import { onStarlinkReconnected } from "./starlink/bridge";
import { isWebStarlinkMode } from "./starlink/env";
import { webStarlinkClient } from "./starlink/webClient";

// One extra attempt for a transient relay/transport failure. A different Host
// gets a new document. Never start delayed work for a disconnected document.
export async function loadThemeAsset<T>(load: (retry: boolean) => Promise<T>, signal?: AbortSignal): Promise<T> {
  if (!isWebStarlinkMode()) return load(false);
  const host = webStarlinkClient.getStatus().targetId;
  try {
    return await load(false);
  } catch (error) {
    if (signal?.aborted) throw error;
    await new Promise(resolve => setTimeout(resolve, 250));
    if (signal?.aborted || !webStarlinkClient.isConnected() || webStarlinkClient.getStatus().targetId !== host) throw error;
    return load(true);
  }
}

// Vite remembers a failed stylesheet as preloaded. Replace only that link,
// retaining its original URL, CORS attributes and the relay's ETag handling.
function reloadStyle(link: HTMLLinkElement) {
  return new Promise<void>((resolve, reject) => {
    const next = link.cloneNode() as HTMLLinkElement;
    next.onload = () => resolve();
    next.onerror = () => reject(new Error("Unable to preload CSS for " + next.href));
    link.replaceWith(next);
  });
}

class ThemeLoadError extends Error {}

// Keep the successful module (and share a pending load across mounts).
// WebKit remembers a rejected import by URL, even after switching away and
// back. Only on failure use a fresh module URL from this build's theme list.
export function themeModule<T>(name: string, load: () => Promise<T>): () => Promise<T> {
  if (!isWebStarlinkMode()) return load;
  let shared: Promise<T> | undefined;
  let failedStyle: HTMLLinkElement | undefined;
  let attempt = 0;
  async function request(): Promise<T> {
    try {
      if (failedStyle) {
        await reloadStyle(failedStyle);
        failedStyle = undefined;
      }
      if (attempt) {
        const files = document.querySelector<HTMLMetaElement>('meta[name="nova-theme-chunks"]')?.content.split(" ");
        const file = files?.find(path => path.startsWith("assets/" + name + "-") && /^assets\/[\w-]+\.js$/.test(path));
        if (file) {
          const url = new URL(file, location.href);
          url.searchParams.set("theme-retry", String(attempt));
          return await import(/* @vite-ignore */ url.href);
        }
      }
      return await load();
    } catch (error) {
      const prefix = "Unable to preload CSS for ";
      if (error instanceof Error && error.message.startsWith(prefix)) {
        const href = error.message.slice(prefix.length);
        failedStyle = [...document.head.querySelectorAll<HTMLLinkElement>('link[rel="stylesheet"]')].find(l => l.href === href);
      } else {
        attempt++;
      }
      throw error;
    }
  }
  return () => shared ??= loadThemeAsset(request).catch(error => {
    shared = undefined;
    throw new ThemeLoadError(String(error), { cause: error });
  });
}

function ThemeRetry(props: { error: unknown; reset: () => void }) {
  if (!(props.error instanceof ThemeLoadError)) throw props.error;
  console.warn("主题资源暂时不可用", props.error);
  onSettled(() => onStarlinkReconnected(props.reset));
  return <button type="button" class="btn secondary small" onClick={props.reset}>重新加载主题</button>;
}

export function lazyTheme<P extends object>(name: string, load: () => Promise<{ default: Component<P> }>): Component<P> {
  const Scene = lazy(themeModule(name, load));
  if (!isWebStarlinkMode()) return Scene;
  return props => (
    <Errored fallback={(error, reset) => <ThemeRetry error={error()} reset={reset} />}>
      <Scene {...props} />
    </Errored>
  );
}

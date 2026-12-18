// Export page localStorage & sessionStorage on request from the extension worker for headless login-state sync.
(() => {
  if (window.top !== window || globalThis.__novaContent) return;
  globalThis.__novaContent = true;
  const readStore = store => {
    const pairs = [];
    let totalChars = 0;
    const MAX_ENTRIES = 200;
    const MAX_CHARS = 512 * 1024;
    try {
      for (let i = 0; i < store.length && pairs.length < MAX_ENTRIES; i++) {
        const key = store.key(i);
        if (typeof key !== 'string') continue;
        const val = store.getItem(key);
        if (typeof val !== 'string') continue;
        if (totalChars + key.length + val.length > MAX_CHARS) continue;
        totalChars += key.length + val.length;
        pairs.push([key, val]);
      }
    } catch {}
    return pairs;
  };
  chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
    if (message?.type === 'nova-storage-export') {
      try {
        const pairs = readStore(localStorage);
        const sessionPairs = readStore(sessionStorage);
        sendResponse({ ok: true, origin: location.origin, pairs, sessionPairs });
      } catch (err) {
        sendResponse({ ok: false, error: String(err?.message || err) });
      }
      return true;
    }
  });
})();

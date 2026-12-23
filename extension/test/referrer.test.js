// The page that asked for a file (often an embedded player) must reach Sluice.
import assert from 'node:assert/strict';
import test from 'node:test';

const listeners = {};
const sent = [];

/** Answers every chrome.* call with nothing, and remembers the listeners. */
function stub(path) {
  return new Proxy(function () {}, {
    get(_, key) {
      if (key === 'then') return undefined;
      if (key === 'addListener') return (fn) => { listeners[path] = fn; };
      if (key === 'postMessage') return (message) => {
        sent.push(message);
        if (message.cmd === 'hello') {
          queueMicrotask(() => listeners['port.onMessage']?.({ seq: message.seq, reply: 'hello' }));
        }
      };
      return stub(path ? `${path}.${String(key)}` : String(key));
    },
    apply() {
      return Promise.resolve(path.endsWith('.get') ? { consent: 1 } : undefined);
    },
  });
}

test('the observed Referer is sent, and the tab address only without one', async () => {
  globalThis.chrome = stub('');
  // connectNative answers at once, unlike the other calls.
  globalThis.chrome = new Proxy(globalThis.chrome, {
    get(target, key) {
      if (key !== 'runtime') return target[key];
      return new Proxy(target.runtime, {
        get: (runtime, name) => (name === 'connectNative' ? () => stub('port') : runtime[name]),
      });
    },
  });
  await import('../background.js');

  const site = 'site.test';
  const url = `https://cdn.${site}/v.mp4`;
  const player = `https://player.${site}/embed`;
  const page = `https://${site}/watch`;
  listeners['webRequest.onBeforeSendHeaders']({
    url,
    tabId: 1,
    method: 'GET',
    requestHeaders: [{ name: 'Referer', value: player }],
  });

  const menu = listeners['contextMenus.onClicked'];
  const tab = { id: -1, url: page };
  const refererOf = async (srcUrl) => {
    menu({ menuItemId: 'sluice-download', srcUrl, pageUrl: page }, tab);
    for (let i = 0; i < 50; i += 1) {
      const found = sent.find((m) => m.cmd === 'capture' && m.capture.request.url === srcUrl);
      if (found) return found.capture.request.headers.find(([name]) => name === 'Referer')?.[1];
      await new Promise((resolve) => { setTimeout(resolve, 10); });
    }
    throw new Error('nothing was sent');
  };
  assert.equal(await refererOf(url), player);
  assert.equal(await refererOf(`https://cdn.${site}/unseen.mp4`), page);
  listeners['port.onDisconnect']?.();
});

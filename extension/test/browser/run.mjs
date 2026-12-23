// The extension in a real, hidden Chrome with a profile of its own, against a local
// site. Not part of `node --test`: it needs Chrome.
//   node extension/test/browser/run.mjs [chrome.exe] [sluice.exe]
// With a sluice.exe the browser's native host is told to use that copy, started here
// with its own folder and pipe. The host itself is the one registered on this computer.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { browser } from './browser.mjs';

const chrome = process.argv[2] || 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe';
const app = process.argv[3];
const root = resolve(import.meta.dirname, '../..');
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(what, check, ms = 8000) {
  for (const end = Date.now() + ms; Date.now() < end; await wait(60)) {
    const value = await check();
    if (value) return value;
  }
  throw new Error(`waited too long: ${what}`);
}

const server = createServer((req, res) => {
  if (req.url.startsWith('/file')) {
    res.setHeader('Content-Type', 'application/zip');
    res.setHeader('Content-Disposition', 'attachment; filename="file.zip"');
    return res.end(Buffer.alloc(3 << 20, 7));
  }
  if (req.url.startsWith('/list.m3u8')) {
    res.setHeader('Content-Type', 'application/vnd.apple.mpegurl');
    return res.end('#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\na.ts\n#EXT-X-ENDLIST\n');
  }
  res.setHeader('Content-Type', 'text/html');
  return res.end('<title>Test page</title><a id="get" href="/file?n=1">get</a>');
});
await new Promise((r) => server.listen(0, '127.0.0.1', r));
const site = `http://127.0.0.1:${server.address().port}`;

const home = mkdtempSync(join(tmpdir(), 'sluice-e2e-'));
const env = {
  SLUICE_HOME: home, SLUICE_PIPE: `sluice-e2e-${process.pid}`, SLUICE_NO_AUTOSTART: '1', SLUICE_NDM_PORT: '0',
  SLUICE_UPDATE_URL: `${site}/none`,
};
mkdirSync(join(home, 'dl'));
writeFileSync(join(home, 'settings.json'), JSON.stringify({
  version: 1,
  settings: { download_dir: join(home, 'dl'), capture: 'direct', capture_min_bytes: 0, progress_window: false },
}));
const daemon = app && spawn(app, ['--no-tray', '--no-window'], { env: { ...process.env, ...env }, stdio: 'ignore', windowsHide: true });
if (daemon) await wait(1500);
const b = await browser(chrome, env);
let failed = 0;
async function step(name, body) {
  try { await body(); console.log(`ok   ${name}`); } catch (e) { failed += 1; console.log(`FAIL ${name}\n     ${e.message}`); }
}
try {
  const downloads = join(home, 'browser');
  await b.send('Browser.setDownloadBehavior', { behavior: 'allow', downloadPath: downloads });
  const { id } = await b.send('Extensions.loadUnpacked', { path: root });
  const own = (t) => t.url.startsWith(`chrome-extension://${id}/`);
  const targets = async () => (await b.send('Target.getTargets')).targetInfos;
  const open = async (url) => {
    const session = await b.attach((await b.send('Target.createTarget', { url })).targetId);
    await until(url, () => b.run(session, 'location.href !== "about:blank" && document.readyState === "complete"'));
    return session;
  };
  const worker = await b.attach((await until('worker', async () => (await targets()).find((t) => own(t) && t.type === 'service_worker'))).targetId);
  await until('worker script', () => b.run(worker, `typeof chrome === 'object' && !!chrome.storage`));
  const stored = (key) => b.run(worker, `chrome.storage.local.get('${key}').then((v) => v['${key}'])`);
  let page;

  await step('nothing is taken or looked at before the user agrees', async () => {
    assert.notEqual(await stored('consent'), true);
    page = await open(`${site}/`);
    await b.run(page, `fetch('/list.m3u8').then((r) => r.text())`);
    assert.deepEqual(await b.run(worker, `chrome.storage.session.get(null).then((v) => Object.keys(v).filter((k) => /^tab:/.test(k)))`), []);
  });

  await step('the welcome page turns it on', async () => {
    const welcome = await b.attach((await until('welcome', async () => (await targets()).find((t) => own(t) && t.type === 'page'))).targetId);
    await until('button', () => b.run(welcome, `document.getElementById('allow')?.textContent !== ''`));
    await b.run(welcome, `document.getElementById('allow').click()`);
    await until('consent', async () => (await stored('consent')) !== undefined);
  });

  let popup;
  await step('the popup opens without an error and remembers how to announce a download', async () => {
    popup = await open(`chrome-extension://${id}/popup/popup.html`);
    await until('footer', () => b.run(popup, `!document.getElementById('foot').hidden`));
    await until('labels', () => b.run(popup, `[...document.querySelectorAll('#feedbackMode option')].every((o) => o.textContent.length > 1)`));
    await b.run(popup, `(() => { const s = document.getElementById('feedbackMode'); s.value = 'quiet'; s.dispatchEvent(new Event('change')); })()`);
    await until('mode', async () => (await stored('feedbackMode')) === 'quiet');
  });

  await step('a video playlist on a page is found', async () => {
    page = await open(`${site}/watch`);
    await b.run(page, `fetch('/list.m3u8?token=1').then((r) => r.text())`);
    await until('entry', () => b.run(worker, `chrome.storage.session.get(null).then((v) => JSON.stringify(v).includes('list.m3u8'))`));
  });

  await step(app ? 'a click on a file goes to Sluice and the page says so' : 'without the app the file still arrives in Chrome', async () => {
    page = await open(`${site}/page`);
    await b.run(page, `document.getElementById('get').click()`);
    if (!app) return void await until('file in Chrome', () => existsSync(join(downloads, 'file.zip')));
    await until('file from Sluice', () => existsSync(join(home, 'dl', 'file.zip')), 6000).catch(async (e) => {
      const seen = await b.run(popup, `chrome.runtime.sendMessage({ type: 'connectionCheck' }).then((s) => JSON.stringify(s))`);
      throw new Error(`${e.message}; in Chrome: ${existsSync(join(downloads, 'file.zip'))}; ${seen}`);
    });
    await until('card', () => b.run(page, `!!document.querySelector('sluice-feedback-host')`));
    assert.equal(existsSync(join(downloads, 'file.zip')), false);
  });
} catch (e) {
  failed += 1;
  console.log(`FAIL ${e.message}`);
} finally {
  await b.close();
  if (daemon) { const gone = new Promise((r) => daemon.once('exit', r)); daemon.kill(); await gone; }
  server.close();
  server.closeAllConnections();
  rmSync(home, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
}
process.exitCode = failed ? 1 : 0;

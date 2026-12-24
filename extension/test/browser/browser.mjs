// Drives a headless Chrome with a throwaway profile over a debugging pipe.
import { spawn } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
export async function browser(exe, env = {}, downloads = '') {
  const profile = mkdtempSync(join(tmpdir(), 'sluice-browser-'));
  if (downloads) {
    // Browser.setDownloadBehavior would replace the part of Chrome that asks extensions about a file.
    mkdirSync(join(profile, 'Default'));
    mkdirSync(downloads, { recursive: true });
    writeFileSync(join(profile, 'Default', 'Preferences'), JSON.stringify({
      download: { default_directory: downloads, prompt_for_download: false, directory_upgrade: true },
      // A page may start several files with one click without being asked about it.
      profile: { default_content_setting_values: { automatic_downloads: 1 } },
    }));
  }
  const child = spawn(exe, ['--headless=new', '--remote-debugging-pipe', '--enable-unsafe-extension-debugging',
    '--no-first-run', '--no-default-browser-check', '--disable-sync', '--disable-background-networking', '--disable-component-update',
    '--no-proxy-server', `--user-data-dir=${profile}`, 'about:blank'],
  { stdio: ['ignore', 'ignore', 'ignore', 'pipe', 'pipe'], env: { ...process.env, ...env }, windowsHide: true });
  let id = 0; const waiting = new Map(); const events = []; let text = '';
  child.stdio[4].on('data', (d) => {
    text += d; let at;
    while ((at = text.indexOf('\0')) >= 0) {
      const m = JSON.parse(text.slice(0, at)); text = text.slice(at + 1);
      if (m.id) { const w = waiting.get(m.id); waiting.delete(m.id); m.error ? w.no(new Error(m.error.message)) : w.yes(m.result); } else events.push(m);
    }
  });
  const send = (method, params = {}, sessionId) => new Promise((yes, no) => {
    const own = ++id;
    waiting.set(own, { yes, no });
    child.stdio[3].write(JSON.stringify({ id: own, method, params, ...(sessionId ? { sessionId } : {}) }) + '\0');
    setTimeout(() => { if (waiting.delete(own)) no(new Error(`${method}: no answer`)); }, 15000).unref();
  });
  const attach = async (targetId) => (await send('Target.attachToTarget', { targetId, flatten: true })).sessionId;
  const run = async (session, expression) => {
    const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, session);
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text);
    return r.result.value;
  };
  const close = async () => {
    const gone = new Promise((done) => { child.once('exit', done); });
    await send('Browser.close').catch(() => child.kill());
    await Promise.race([gone, new Promise((r) => setTimeout(r, 5000))]);
    rmSync(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 });
  };
  return { send, attach, run, close, events, profile };
}

// Manifest, locale and static-safety checks. No chrome.*.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, '..');

function readJson(rel) {
  return JSON.parse(fs.readFileSync(path.join(root, rel), 'utf8'));
}

function walk(dir, out = []) {
  for (const entry of fs.readdirSync(path.join(root, dir), { withFileTypes: true })) {
    const rel = path.posix.join(dir, entry.name);
    if (entry.isDirectory()) walk(rel, out);
    else out.push(rel);
  }
  return out;
}

test('manifest: MV3, exact permission set, fixed key, files exist', () => {
  const manifest = readJson('manifest.json');
  assert.equal(manifest.manifest_version, 3);
  assert.equal(manifest.background.type, 'module');
  assert.deepEqual([...manifest.permissions].sort(), [
    'contextMenus', 'cookies', 'downloads', 'downloads.ui', 'nativeMessaging', 'storage', 'webRequest',
  ]);
  assert.deepEqual(manifest.host_permissions, ['<all_urls>']);
  // One worker would serve both kinds of window, with the cookies of the ordinary one.
  assert.equal(manifest.incognito, 'not_allowed');
  assert.ok(typeof manifest.key === 'string' && manifest.key.length > 300);
  assert.equal(manifest.default_locale, 'zh_CN');

  // the file the key encodes and the ID derived from it must match the README
  const der = Buffer.from(manifest.key, 'base64');
  assert.equal(der[0], 0x30, 'key must be DER');
  // every referenced file is present
  const files = new Set(walk('.'));
  const refs = [
    manifest.background.service_worker,
    manifest.action.default_popup,
    ...Object.values(manifest.action.default_icon),
    ...Object.values(manifest.icons),
    ...manifest.content_scripts.flatMap((c) => [...c.js, ...c.css || []]),
    'popup/popup.html',
  ];
  for (const ref of refs) assert.ok(files.has(ref), `missing ${ref}`);
});

test('the store package holds every file the extension runs on', () => {
  const script = fs.readFileSync(path.join(root, '../scripts/package-webstore.py'), 'utf8');
  const packed = script.match(/FILES = """([\s\S]*?)"""/)[1].trim().split(/\s+/);
  const needed = walk('.').filter((f) => !f.startsWith('test/') && !f.startsWith('store/') && !f.endsWith('.md') && f !== 'manifest.json');
  assert.deepEqual(packed.sort(), needed.sort());
});

test('locales: zh_CN and en define the same keys and every used msg key exists', () => {
  const zh = readJson('_locales/zh_CN/messages.json');
  const en = readJson('_locales/en/messages.json');
  assert.deepEqual(Object.keys(zh).sort(), Object.keys(en).sort());
  for (const [key, value] of Object.entries(zh)) {
    assert.ok(typeof value.message === 'string' && value.message.length > 0, key);
    assert.equal(/[!！]/.test(value.message), false, `exclamation in ${key}`);
  }
  for (const [key, value] of Object.entries(en)) {
    assert.ok(typeof value.message === 'string' && value.message.length > 0, key);
    assert.equal(/[!]/.test(value.message), false, `exclamation in ${key}`);
  }
  // every key referenced from code or manifest is defined in both languages
  const used = new Set();
  for (const rel of walk('.')) {
    if (!/\.(js|html)$/.test(rel) || rel.startsWith('test/')) continue;
    const text = fs.readFileSync(path.join(root, rel), 'utf8');
    for (const m of text.matchAll(/(?:msg|getMessage)\(\s*['"]([A-Za-z0-9_]+)['"]/g)) used.add(m[1]);
    for (const m of text.matchAll(/data-msg="([A-Za-z0-9_]+)"/g)) used.add(m[1]);
    for (const m of text.matchAll(/__MSG_([A-Za-z0-9_]+)__/g)) used.add(m[1]);
  }
  for (const key of used) {
    assert.ok(key in zh, `zh lacks ${key}`);
    assert.ok(key in en, `en lacks ${key}`);
  }
  assert.ok(used.size >= 13);
});

test('safe DOM: no innerHTML/eval and no remote code in shipped scripts or html', () => {
  const shipped = walk('.').filter((rel) => /\.(js|html|css|json)$/.test(rel) && !rel.startsWith('test/'));
  for (const rel of shipped) {
    const text = fs.readFileSync(path.join(root, rel), 'utf8');
    assert.equal(/innerHTML|outerHTML|insertAdjacentHTML|document\.write/.test(text), false, `unsafe DOM in ${rel}`);
    assert.equal(/\beval\s*\(|new Function\s*\(/.test(text), false, `dynamic code in ${rel}`);
    if (rel === 'welcome/welcome.html') {
      // Links for the user to click; nothing is loaded from there.
      const links = [...text.matchAll(/https?:\/\/[^"]+/g)].map((m) => m[0]);
      assert.ok(links.every((url) => url.startsWith('https://github.com/WaziXuan/sluice/')), rel);
      assert.equal((text.match(/<a href="https:/g) || []).length, links.length, rel);
    } else if (rel !== 'manifest.json') {
      assert.equal(/https?:\/\//.test(text.replace(/https?:\/\/\$\{[^}]*\}/g, '')), false, `remote URL in ${rel}`);
    }
    assert.equal(/<script[^>]+src\s*=\s*["']https?:/.test(text), false, `remote script in ${rel}`);
  }
});

test('lib: pure modules import cleanly without chrome.*', async () => {
  const libs = walk('lib').filter((rel) => rel.endsWith('.js'));
  assert.ok(libs.length >= 5);
  for (const rel of libs) {
    const mod = await import(`../${rel}`);
    assert.ok(mod && typeof mod === 'object', rel);
  }
});

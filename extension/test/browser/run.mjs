// The extension in a real, hidden Chrome with a profile of its own, against a local
// site. Not part of `node --test`: it needs Chrome.
//   node extension/test/browser/run.mjs [chrome.exe] [sluice.exe] [extension folder]
// The third one is for the store edition; without a key it cannot reach a sluice.exe.
// With a sluice.exe the browser's native host is told to use that copy, started here
// with its own folder and pipe. The host itself is the one registered on this computer.
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { createServer } from 'node:http';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { browser } from './browser.mjs';

const chrome = process.argv[2] || 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe';
const app = process.argv[3];
const original = resolve(process.argv[4] || join(import.meta.dirname, '../..'));
const storeEdition = !!process.argv[4];
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(what, check, ms = 8000) {
  for (const end = Date.now() + ms; Date.now() < end; await wait(60)) {
    const value = await check();
    if (value) return value;
  }
  throw new Error(`waited too long: ${what}`);
}

let onceAsked = 0;
const server = createServer((req, res) => {
  if (req.url.startsWith('/file')) {
    res.setHeader('Content-Type', 'application/zip');
    res.setHeader('Content-Disposition', 'attachment; filename="file.zip"');
    return res.end(Buffer.alloc(3 << 20, 7));
  }
  if (req.url.startsWith('/ref.zip')) {
    if (req.headers.referer !== `${site}/`) { res.writeHead(403); return res.end(); }
    res.setHeader('Content-Type', 'application/zip');
    return res.end(Buffer.alloc(3 << 20, 8));
  }
  if (req.url.startsWith('/once.zip')) {
    // A link that is good for one request only.
    onceAsked += 1;
    if (onceAsked > 1) { res.writeHead(403); return res.end(); }
    res.setHeader('Content-Type', 'application/zip');
    return res.end(Buffer.alloc(3 << 20, 5));
  }
  if (req.url.startsWith('/get.php')) {
    res.setHeader('Content-Disposition', 'attachment; filename="thesis.zip"');
    return res.end(Buffer.alloc(2 << 20, 6));
  }
  if (req.url.startsWith('/many')) {
    res.setHeader('Content-Disposition', `attachment; filename="many${req.url.slice(6)}.zip"`);
    return res.end(Buffer.alloc(2 << 20, 9));
  }
  if (req.url.startsWith('/list.m3u8')) {
    res.setHeader('Content-Type', 'application/vnd.apple.mpegurl');
    return res.end('#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\na.ts\n#EXT-X-ENDLIST\n');
  }
  if (req.url.startsWith('/ext_tw_video/1873245678901234567/pl/bDjd_p6bCw5rxKlO.m3u8')) {
    res.setHeader('Content-Type', 'application/vnd.apple.mpegurl');
    return res.end([
      '#EXTM3U',
      '#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="aud",NAME="Main",DEFAULT=YES,AUTOSELECT=YES,URI="aud.m3u8"',
      '#EXT-X-STREAM-INF:BANDWIDTH=1600000,RESOLUTION=720x900,AUDIO="aud"',
      'vid720.m3u8',
      '#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=480x600,AUDIO="aud"',
      'vid480.m3u8',
    ].join('\n'));
  }
  if (req.url.startsWith('/ext_tw_video/1873245678901234567/pl/vid')) {
    res.setHeader('Content-Type', 'application/vnd.apple.mpegurl');
    return res.end('#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:3.2,\ns0.ts\n#EXTINF:3.0,\ns1.ts\n#EXT-X-ENDLIST\n');
  }
  if (req.url.startsWith('/amplify_video/1873999888777666555/pl/R8gDjyHBokT3z26X.m3u8')) {
    res.setHeader('Content-Type', 'application/vnd.apple.mpegurl');
    return res.end([
      '#EXTM3U',
      '#EXT-X-STREAM-INF:BANDWIDTH=3200000,RESOLUTION=1920x1080',
      'vid1080.m3u8',
    ].join('\n'));
  }
  if (req.url.startsWith('/amplify_video/1873999888777666555/pl/vid')) {
    res.setHeader('Content-Type', 'application/vnd.apple.mpegurl');
    return res.end('#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXTINF:10.0,\ns0.ts\n#EXTINF:12.0,\ns1.ts\n#EXT-X-ENDLIST\n');
  }
  if (req.url.includes('_thumb/')) {
    res.setHeader('Content-Type', 'image/gif');
    return res.end(Buffer.from('R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7', 'base64'));
  }
  if (req.url.startsWith('/raw-bytes')) {
    res.setHeader('Content-Type', 'application/x-mse-chunk');
    return res.end(clip);
  }
  if (req.url.startsWith('/clip.mp4')) {
    res.setHeader('Content-Type', 'video/mp4');
    return res.end(clip);
  }
  res.setHeader('Content-Type', 'text/html');
  if (req.url.startsWith('/unstarted')) {
    return res.end('<body style="margin:0"><video id="v" muted preload="none" width="480" height="300" poster="/_thumb/unstarted.gif" src="/clip.mp4"></video></body>');
  }
  if (req.url.startsWith('/two')) {
    return res.end('<video muted autoplay loop width="480" height="300" src="/clip.mp4"></video><video muted preload="auto" width="200" src="/clip.mp4?other=1"></video>');
  }
  if (req.url.startsWith('/feed')) {
    res.setHeader('Content-Type', 'text/html; charset=utf-8');
    return res.end(`<!doctype html><meta charset="utf-8"><body style="margin:0">
      <article data-testid="tweet">
        <div data-testid="User-Name">青桃 @pitw174420 · 4h</div>
        <div data-testid="tweetText">又发现了一个有趣的的GIF</div>
        <video id="v1" muted loop width="360" height="450" poster="/ext_tw_video_thumb/1873245678901234567/img/a.jpg"></video>
      </article>
      <article data-testid="tweet">
        <div data-testid="User-Name">路人甲 @demo · 2h</div>
        <div data-testid="tweetText">第二条视频</div>
        <video id="v2" muted preload="metadata" width="320" height="180" poster="/amplify_video_thumb/1873999888777666555/img/b.jpg"></video>
      </article>
      <script>
        (async () => {
          const buf = await (await fetch('/raw-bytes')).arrayBuffer();
          const b1 = URL.createObjectURL(new Blob([buf], { type: 'video/mp4' }));
          const b2 = URL.createObjectURL(new Blob([buf], { type: 'video/mp4' }));
          document.getElementById('v1').src = b1;
          document.getElementById('v2').src = b2;
          await fetch('/ext_tw_video/1873245678901234567/pl/bDjd_p6bCw5rxKlO.m3u8');
          await fetch('/amplify_video/1873999888777666555/pl/R8gDjyHBokT3z26X.m3u8');
          await document.getElementById('v1').play();
        })();
      </script>
    </body>`);
  }
  if (req.url.startsWith('/player')) {
    return res.end(`<body style="margin:0"><my-player style="display:block;width:480px;margin-left:100px;overflow:hidden"></my-player><script>
      customElements.define('my-player', class extends HTMLElement { connectedCallback() {
        this.attachShadow({ mode: location.search.slice(1) }).innerHTML = '<div><video muted autoplay loop width="480" height="300" src="/clip.mp4"></video></div>';
      } })</script>`);
  }
  if (req.url.startsWith('/covered')) {
    // Controls of every kind in the corners; one of them comes later, one is a plain element.
    return res.end(`<body style="margin:0"><div id="player" style="position:relative;width:640px;height:360px;margin:20px">
      <video muted autoplay loop width="640" height="360" src="/clip.mp4"></video><style>.c{position:absolute}</style>
      <button class="c" style="left:4px;top:4px;width:80px;height:36px">Back</button>
      <div class="c" style="right:4px;top:4px;width:90px;height:36px;cursor:pointer">Share</div>
      <a class="c" id="late" href="#x" style="left:90px;top:4px;width:200px;height:36px;display:none">Title</a>
      <button class="c" style="left:4px;bottom:4px;width:40px;height:30px">Play</button></div>`);
  }
  if (req.url.startsWith('/outer')) {
    // Another site as far as Chrome is concerned, so the frame gets a process of its own.
    return res.end(`<title>Outer</title><iframe id="f" width="500" height="320" src="${site.replace('127.0.0.1', 'localhost')}/inner"></iframe>`);
  }
  if (req.url.startsWith('/inner')) {
    return res.end('<body style="margin:0"><video muted autoplay loop width="480" height="300" src="/clip.mp4"></video>');
  }
  return res.end('<title>Test page</title><a id="get" href="/file?n=1">get</a> <a id="ref" href="/ref.zip">ref</a>');
});
await new Promise((r) => server.listen(0, '127.0.0.1', r));
const site = `http://127.0.0.1:${server.address().port}`;

const home = mkdtempSync(join(tmpdir(), 'sluice-e2e-'));
execFileSync('ffmpeg', ['-v', 'error', '-f', 'lavfi', '-i', 'testsrc=duration=20:size=480x300:rate=25', '-c:v', 'libx264',
  '-preset', 'ultrafast', '-pix_fmt', 'yuv420p', '-b:v', '3M', '-minrate', '3M', '-maxrate', '3M', '-bufsize', '3M',
  '-movflags', '+faststart', join(home, 'clip.mp4')], { windowsHide: true });
// A copy, because one step changes it.
const root = join(home, 'extension');
cpSync(original, root, { recursive: true, filter: (from) => !/[\\/](test|store)$/.test(from) });
const clip = readFileSync(join(home, 'clip.mp4'));
const env = {
  SLUICE_HOME: home, SLUICE_PIPE: `sluice-e2e-${process.pid}`, SLUICE_NO_AUTOSTART: '1', SLUICE_NDM_PORT: '0',
  SLUICE_UPDATE_URL: `${site}/none`,
};
mkdirSync(join(home, 'dl'));
writeFileSync(join(home, 'settings.json'), JSON.stringify({
  version: 1,
  settings: { download_dir: join(home, 'dl'), capture: 'direct', progress_window: false },
}));
const daemon = app && spawn(app, ['--no-tray', '--no-window'], { env: { ...process.env, ...env }, stdio: 'ignore', windowsHide: true });
if (daemon) await wait(1500);
const downloads = join(home, 'browser');
const b = await browser(chrome, env, downloads);
let failed = 0;
async function step(name, body) {
  try { await body(); console.log(`ok   ${name}`); } catch (e) { failed += 1; console.log(`FAIL ${name}\n     ${e.message}`); }
}
try {
  const { id } = await b.send('Extensions.loadUnpacked', { path: root });
  // As for everybody who loads a folder. Without it Chrome turns the extension off when it reloads.
  const settings = await b.attach((await b.send('Target.createTarget', { url: 'chrome://extensions' })).targetId);
  await until('developer mode', () => b.run(settings, `chrome.developerPrivate.updateProfileConfiguration({ inDeveloperMode: true }).then(() => true)`).catch(() => false));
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
    const unstartedBefore = await open(`${site}/unstarted?before=1`);
    await wait(250);
    assert.equal(await b.run(unstartedBefore, `!!document.getElementById('sluice-page-button-host')`), false);
    assert.deepEqual(await b.run(worker, `chrome.storage.session.get(null).then((v) => Object.keys(v).filter((k) => /^(?:tabs?|players|activePlayer):/.test(k)))`), []);
    const beforeTarget = (await targets()).find((t) => t.url === `${site}/unstarted?before=1`);
    if (beforeTarget) await b.send('Target.closeTarget', { targetId: beforeTarget.targetId });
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
    // Even if Chrome creates the popup viewport at 100 px before first preferred-size layout, body stays 360 px.
    await b.send('Emulation.setDeviceMetricsOverride', { width: 100, height: 300, deviceScaleFactor: 1, mobile: false }, popup);
    assert.equal(await b.run(popup, `document.body.offsetWidth`), 360);
    await b.send('Emulation.clearDeviceMetricsOverride', {}, popup);
    await until('footer', () => b.run(popup, `!document.getElementById('foot').hidden`));
    assert.equal(await stored('floating'), undefined);
    assert.equal(await b.run(popup, `document.getElementById('floating').checked`), true);
    const tabState = await b.run(popup, `['tabPage', 'tabTasks', 'tabOptions'].map((id) => {
      const btn = document.getElementById(id);
      const first = btn?.firstElementChild;
      const label = document.getElementById(id + 'Label');
      return {
        id,
        firstTag: first?.tagName?.toLowerCase() ?? '',
        hasIcoClass: first?.classList?.contains('tab-ico') ?? false,
        icoWidth: Math.round(first?.getBoundingClientRect().width ?? 0),
        labelLen: (label?.textContent ?? '').trim().length,
      };
    })`);
    for (const t of tabState) {
      assert.equal(t.firstTag, 'svg', `${t.id} leading svg`);
      assert.equal(t.hasIcoClass, true, `${t.id} .tab-ico`);
      assert.ok(t.icoWidth >= 12, `${t.id} svg rendered width`);
      assert.ok(t.labelLen > 0, `${t.id} localized label`);
    }
    await until('labels', () => b.run(popup, `[...document.querySelectorAll('#feedbackMode option')].every((o) => o.textContent.length > 1)`));
    await b.run(popup, `(() => { const s = document.getElementById('feedbackMode'); s.value = 'quiet'; s.dispatchEvent(new Event('change')); })()`);
    await until('mode', async () => (await stored('feedbackMode')) === 'quiet');
  });

  await step('the popup shows nothing that is hidden, and says when Chrome does the downloading', async () => {
    await until('connection', () => b.run(popup, `!['', 'unchecked'].includes(document.getElementById('connWrap').dataset.status ?? '')`));
    assert.equal(await b.run(popup, `[...document.querySelectorAll('[hidden]')].filter((e) => getComputedStyle(e).display !== 'none').map((e) => e.id).join()`), '');
    assert.equal(await b.run(popup, `document.getElementById('connOffline').hidden`), !!app);
    if (!app) assert.equal(await b.run(popup, `getComputedStyle(document.getElementById('siteSection')).display`), 'none');
  });

  await step(storeEdition ? 'the store edition has no switch for YouTube' : 'the switch for YouTube is off, and is kept', async () => {
    if (storeEdition) return void assert.equal(await b.run(popup, `document.getElementById('editionOptions').childElementCount`), 0);
    assert.equal(await b.run(popup, `document.getElementById('youtube').checked`), false);
    await b.run(popup, `document.getElementById('youtube').click()`);
    await until('kept', async () => (await stored('youtube')) === true);
  });

  await step('a video playlist on a page is found', async () => {
    page = await open(`${site}/watch`);
    await b.run(page, `fetch('/list.m3u8?token=1').then((r) => r.text())`);
    await until('entry', () => b.run(worker, `chrome.storage.session.get(null).then((v) => JSON.stringify(v).includes('list.m3u8'))`));
  });

  await step('the list stays when the page changes its own address, and goes with the page', async () => {
    const listed = () => b.run(worker, `chrome.tabs.query({}).then(async (tabs) => {
      const tab = tabs.find((t) => t.url?.startsWith('${site}/watch') || t.url?.startsWith('${site}/next'));
      return ((await chrome.storage.session.get('tabs:' + tab.id))['tabs:' + tab.id] ?? []).length;
    })`);
    await b.run(page, `history.replaceState(null, '', '/watch?t=30')`);
    await wait(300);
    await b.run(page, `history.pushState(null, '', '/watch/2'); location.hash = 'comments'`);
    await wait(500);
    assert.equal(await listed(), 1);
    await b.run(page, `void (location.href = '/next')`);
    await until('empty list', async () => (await listed()) === 0);
    await b.run(page, `history.back()`).catch(() => {});
    await wait(500);
    page = await open(`${site}/watch`);
  });

  // What the popup would say for the tab at this address, once `ready` likes it.
  const popupList = async (url, ready) => {
    let last = null;
    await until('popup list', async () => {
      const state = JSON.parse(await b.run(popup, `chrome.tabs.query({}).then((tabs) => chrome.runtime.sendMessage({
        type: 'popupState', tabId: tabs.find((t) => t.url === '${url}').id })).then((s) => JSON.stringify(s))`));
      last = state;
      return ready(state);
    }).catch((err) => {
      throw new Error(`${err.message}: ${JSON.stringify(last?.entries?.map((e) => ({ name: e.name, dur: e.durationLabel, res: e.resolutionLabel, size: e.sizeLabel, thumb: Boolean(e.thumb), pid: e.playerId })))}`);
    });
  };

  await step('an unstarted video gets the default button with poster thumbnail and idle dimming before play', async () => {
    assert.equal(await stored('floating'), undefined);
    page = await open(`${site}/unstarted`);
    assert.deepEqual(await b.run(page, `(() => { const v = document.getElementById('v'); return [v.readyState < 2, v.paused]; })()`), [true, true]);
    await until('default floating button before play', () => b.run(page, `document.getElementById('sluice-page-button-host')?.style.display === 'block'`));
    await popupList(`${site}/unstarted`, (s) => (
      s.current.length === 1
      && s.others.length === 0
      && s.current[0].name === 'clip.mp4'
      && s.current[0].thumb.startsWith('data:image/')
    ));
    assert.equal(await b.run(page, `document.getElementById('v').readyState < 2`), true);

    await b.send('DOM.enable', {}, page);
    const pillState = async () => {
      const { nodes } = await b.send('DOM.getFlattenedDocument', { depth: -1, pierce: true }, page);
      const pill = nodes.find((n) => n.nodeName === 'BUTTON' && n.attributes?.[n.attributes.indexOf('class') + 1]?.split(' ').includes('pill'));
      if (!pill) return null;
      const { object } = await b.send('DOM.resolveNode', { nodeId: pill.nodeId }, page);
      const r = await b.send('Runtime.callFunctionOn', {
        objectId: object.objectId,
        returnByValue: true,
        functionDeclaration: 'function () { return { idle: this.getAttribute("data-idle"), opacity: Number(getComputedStyle(this).opacity) }; }',
      }, page);
      return r.result.value;
    };

    await until('idle dimmed while unstarted & unhovered', async () => {
      const st = await pillState();
      return st && st.idle === 'true' && st.opacity < 0.8;
    });

    await b.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 240, y: 180 }, page);
    await until('hovering video clears data-idle', async () => {
      const st = await pillState();
      return st && st.idle === null && st.opacity > 0.98;
    });

    const [hx, hy] = await b.run(page, `(() => {
      const r = document.getElementById('sluice-page-button-host').getBoundingClientRect();
      return [r.left + r.width / 2, r.top + r.height / 2];
    })()`);
    await b.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: hx, y: hy }, page);
    await wait(180);
    assert.equal(await b.run(page, `document.getElementById('sluice-page-button-host')?.style.display`), 'block');
    assert.equal((await pillState())?.idle, null);

    await b.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 620, y: 450 }, page);
    await until('leaving video restores data-idle', async () => (await pillState())?.idle === 'true');

    await b.run(page, `document.getElementById('v').play()`);
    await until('playing clears data-idle', async () => {
      const playing = await b.run(page, `document.getElementById('v').currentTime > 0.25`);
      const st = await pillState();
      return playing && st && st.idle === null;
    });
    await popupList(`${site}/unstarted`, (s) => s.current.length === 1 && s.others.length === 0 && s.current[0].sizeLabel.length > 0);

    await b.run(page, `document.getElementById('v').pause()`);
    await until('paused video keeps pill visible with data-idle', async () => {
      const visible = await b.run(page, `document.getElementById('sluice-page-button-host')?.style.display === 'block'`);
      const st = await pillState();
      return visible && st && st.idle === 'true';
    });
  });

  await step('the popup knows which video plays, without the button on the page and after a pause', async () => {
    await b.run(worker, `chrome.storage.local.set({ floating: false })`);
    page = await open(`${site}/two`);
    await popupList(`${site}/two`, (s) => s.current.length === 1 && s.current[0].name === 'clip.mp4' && s.others.length === 1);
    assert.notEqual(await b.run(page, `document.getElementById('sluice-page-button-host')?.style.display`), 'block');
    await b.run(page, `document.querySelectorAll('video').forEach((v) => v.pause())`);
    await wait(400);
    await popupList(`${site}/two`, (s) => s.current.length === 1);
    await b.run(worker, `chrome.storage.local.remove('floating')`);
  });

  await step('a multi-video feed matches blob players to streams with tweet titles, duration, size and frame thumbnail', async () => {
    page = await open(`${site}/feed`);
    await popupList(`${site}/feed`, (s) => (
      s.current.length === 1
      && s.others.length === 1
      && s.current[0].name === '青桃 — 又发现了一个有趣的的GIF'
      && s.current[0].durationLabel === '0:06'
      && s.current[0].resolutionLabel === '720×900'
      && s.current[0].sizeLabel.startsWith('~')
      && s.current[0].thumb.startsWith('data:image/')
      && s.others[0].name === '路人甲 — 第二条视频'
      && s.others[0].durationLabel === '0:22'
      && s.others[0].resolutionLabel === '1080p'
    ));
    // Hovering a row in the popup highlights the matching <video> element on the page.
    await b.run(popup, `chrome.tabs.query({}).then((tabs) => chrome.runtime.sendMessage({
      type: 'popupHighlight', tabId: tabs.find((t) => t.url === '${site}/feed').id, playerId: 'p-2' }))`);
    await b.send('DOM.enable', {}, page);
    await until('spot ring', async () => {
      const { nodes } = await b.send('DOM.getFlattenedDocument', { depth: -1, pierce: true }, page);
      const spot = nodes.find((n) => n.attributes?.[n.attributes.indexOf('class') + 1] === 'spot');
      return spot && !spot.attributes?.includes('hidden');
    });
  });

  await step('a player that hides its parts gets the button too', async () => {
    for (const mode of ['open', 'closed']) {
      page = await open(`${site}/player?${mode}`);
      await until(`button, ${mode}`, () => b.run(page, `document.getElementById('sluice-page-button-host')?.style.display === 'block'`));
      await popupList(`${site}/player?${mode}`, (s) => s.current.length === 1);
      assert.equal(await b.run(page, `document.getElementById('sluice-page-button-host').getBoundingClientRect().left`), 110);
    }
  });

  await step('the button keeps clear of the controls of a player, also of one that comes later', async () => {
    page = await open(`${site}/covered`);
    const over = () => b.run(page, `(() => {
      const box = (e) => e.getBoundingClientRect();
      const host = document.getElementById('sluice-page-button-host');
      if (host?.style.display !== 'block') return null;
      const [own, player] = [box(host), box(document.getElementById('player'))];
      if (own.left < player.left || own.right > player.right || own.top < player.top || own.bottom > player.bottom) return 'the edge';
      return [...document.querySelectorAll('.c')].filter((e) => { const r = box(e);
        return r.width && own.left < r.right && own.right > r.left && own.top < r.bottom && own.bottom > r.top; }).map((e) => e.textContent).join();
    })()`);
    await until('button', async () => (await over()) !== null);
    await wait(300);
    assert.equal(await over(), '');
    await b.run(page, `void (document.getElementById('late').style.display = 'block')`);
    await wait(300);
    assert.equal(await over(), '');
  });

  await step('a video in an embedded page gets its button, which downloads that video', async () => {
    assert.ok(clip.length > 1 << 20, 'clip');
    page = await open(`${site}/outer`);
    const inner = await b.attach((await until('frame', async () => (await targets()).find((t) => t.type === 'iframe'))).targetId);
    await until('playing', () => b.run(inner, `(document.querySelector('video')?.currentTime ?? 0) > 0.2`));
    await until('button', () => b.run(inner, `document.getElementById('sluice-page-button-host')?.style.display === 'block'`));
    assert.equal(await b.run(page, `!!document.getElementById('sluice-page-button-host')`), false);
    // The button lives in a closed shadow root, so it is found and pressed from outside.
    await b.send('DOM.enable', {}, inner);
    const press = async (cls) => {
      const { nodes } = await b.send('DOM.getFlattenedDocument', { depth: -1, pierce: true }, inner);
      const hit = nodes.find((n) => n.attributes?.[n.attributes.indexOf('class') + 1]?.split(' ').includes(cls) && n.nodeName === 'BUTTON');
      if (!hit) return false;
      const { model } = await b.send('DOM.getBoxModel', { nodeId: hit.nodeId }, inner).catch(() => ({}));
      if (!model) return false;
      const { object } = await b.send('DOM.resolveNode', { nodeId: hit.nodeId }, inner);
      await b.send('Runtime.callFunctionOn', { objectId: object.objectId, functionDeclaration: 'function () { this.click(); }' }, inner);
      return true;
    };
    assert.ok(await press('pill'), 'pill');
    await until('row', () => press('action'));
    const place = app ? join(home, 'dl', 'clip.mp4') : join(downloads, 'clip.mp4');
    await until('video', () => existsSync(place) && statSync(place).size === clip.length);
  });

  await step('texts with a number in them show it', async () => {
    const said = await b.run(popup, `Promise.all([import('/sw/tabstate.js')]).then(([m]) =>
      ['groupUnconfirmed', 'groupOthers', 'groupMerged', 'soundAdd', 'feedbackAddedCount'].map((k) => m.i18n(k)))`);
    for (const text of said) assert.match(text, /\$1/);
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

  // A real click: the page cannot fake the kind that the extension could act on.
  const click = async (session, selector) => {
    const [x, y] = await b.run(session, `(() => { const r = document.querySelector('${selector}').getBoundingClientRect(); return [r.x + r.width / 2, r.y + r.height / 2]; })()`);
    for (const type of ['mousePressed', 'mouseReleased']) await b.send('Input.dispatchMouseEvent', { type, x, y, button: 'left', clickCount: 1 }, session);
  };
  await step('a site that checks where a click came from gets to see it', async () => {
    page = await open(`${site}/`);
    await wait(300);
    await click(page, '#ref');
    await until('file', () => existsSync(join(app ? join(home, 'dl') : downloads, 'ref.zip')));
  });

  if (app) await step('the file keeps the name its site gives it', async () => {
    page = await open(`${site}/`);
    await b.run(page, `document.getElementById('get').href = '/get.php?id=1'`);
    await click(page, '#get');
    await until('named file', () => existsSync(join(home, 'dl', 'thesis.zip')));
  });

  await step('a file that Sluice cannot get stays in Chrome', async () => {
    page = await open(`${site}/`);
    await b.run(page, `document.getElementById('get').href = '/once.zip'`);
    await click(page, '#get');
    const start = Date.now();
    await until('file in Chrome', () => existsSync(join(downloads, 'once.zip')) && statSync(join(downloads, 'once.zip')).size === 3 << 20, 15000);
    console.log(`     after ${Date.now() - start} ms, asked ${onceAsked} times`);
    assert.equal(existsSync(join(home, 'dl', 'once.zip')), false);
  });

  if (app) await step('ten files at once all go to Sluice, and none of them twice', async () => {
    page = await open(`${site}/`);
    await b.run(page, `for (let i = 1; i <= 10; i += 1) document.body.append(Object.assign(document.createElement('a'), { href: '/many?' + i, download: '', className: 'many' }));
      document.getElementById('get').addEventListener('click', (e) => { e.preventDefault(); document.querySelectorAll('.many').forEach((a) => a.click()); })`);
    await click(page, '#get');
    const got = (place) => (existsSync(place) ? readdirSync(place).filter((name) => /^many\d+\.zip$/.test(name)) : []);
    await until('ten files', () => got(join(home, 'dl')).length + got(downloads).length >= 10, 15000).catch(() => {});
    await wait(500);
    assert.deepEqual([got(join(home, 'dl')).length, got(downloads)], [10, []]);
  });

  await step(storeEdition ? 'the store edition leaves updates to Chrome' : 'a newer version in the folder is loaded, and what was chosen stays', async () => {
    const file = join(root, 'manifest.json');
    const manifest = JSON.parse(readFileSync(file, 'utf8'));
    writeFileSync(file, JSON.stringify({ ...manifest, version: '99.0.0' }));
    // An open popup holds it back.
    for (const t of await targets()) if (own(t) && t.type === 'page') await b.send('Target.closeTarget', { targetId: t.targetId });
    // The last file was handed over a moment ago; it waits until that is over.
    await wait(app ? 11000 : 500);
    const { targetId } = await until('worker', async () => {
      const found = (await targets()).find((t) => own(t) && t.type === 'service_worker');
      if (!found) await b.send('Target.createTarget', { url: `${site}/page` });
      return found;
    });
    const last = await b.attach(targetId);
    b.run(last, `void chrome.windows.onFocusChanged.dispatch(chrome.windows.WINDOW_ID_NONE)`).catch(() => {});
    await wait(1500);
    // The new worker sleeps until something asks for it.
    const after = await open(`chrome-extension://${id}/popup/popup.html`);
    const now = await b.run(after, `chrome.runtime.sendMessage({ type: 'consent' }).then(async ({ allowed }) => ({
      allowed, version: chrome.runtime.getManifest().version, youtube: (await chrome.storage.local.get('youtube')).youtube }))`);
    assert.deepEqual(now, storeEdition ? { allowed: true, version: manifest.version } : { allowed: true, version: '99.0.0', youtube: true });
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

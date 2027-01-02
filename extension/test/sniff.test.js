// Sniffing, filtering, dedupe, cap and payload building. Pure logic; no chrome.*.
import test from 'node:test';
import assert from 'node:assert/strict';

import {
  contentDispositionName,
  extensionOf,
  fileNameFromUrl,
  MIN_MEDIA_BYTES,
  sniffDomMediaUrl,
  sniffResponse,
} from '../lib/sniff.js';
import {
  addEntry,
  findEntry,
  isDownloadable,
  markProtected,
  MAX_ENTRIES_PER_TAB,
  publicEntry,
} from '../lib/entries.js';
import { formatBytes, hostOf } from '../lib/format.js';
import { isProtectedPlaylist, parseAttrList, parseMasterPlaylist, qualitySummary } from '../lib/m3u8.js';

test('sniff: HLS by mime and by .m3u8 extension', () => {
  const byMime = sniffResponse({
    url: 'https://cdn.test/video',
    responseHeaders: [{ name: 'Content-Type', value: 'application/vnd.apple.mpegurl' }],
    statusCode: 200,
  });
  assert.equal(byMime.kind, 'hls');

  const byExt = sniffResponse({
    url: 'https://cdn.test/master.m3u8?token=1',
    responseHeaders: [],
    statusCode: 200,
  });
  assert.equal(byExt.kind, 'hls');
  assert.equal(byExt.name, 'master.m3u8');
});

test('sniff: video and audio by mime or extension, with size', () => {
  const vid = sniffResponse({
    url: 'https://cdn.test/stream',
    responseHeaders: [
      { name: 'content-type', value: 'video/mp4; codecs="avc1"' },
      { name: 'content-length', value: '10485760' },
    ],
    statusCode: 200,
  });
  assert.equal(vid.kind, 'video');
  assert.equal(vid.size, 10485760);

  const aud = sniffResponse({
    url: 'https://cdn.test/a.mp3',
    responseHeaders: [],
    statusCode: 200,
  });
  assert.equal(aud.kind, 'audio');
  assert.equal(aud.size, null);
});

test('sniff: segments (ts/m4s) are ignored by extension and mime', () => {
  for (const url of [
    'https://cdn.test/seg-001.ts',
    'https://cdn.test/chunk.m4s',
    'https://cdn.test/seg.m2ts',
  ]) {
    assert.equal(sniffResponse({ url, responseHeaders: [], statusCode: 200 }), null, url);
  }
  const byMime = sniffResponse({
    url: 'https://cdn.test/piece',
    responseHeaders: [{ name: 'Content-Type', value: 'video/mp2t' }],
    statusCode: 200,
  });
  assert.equal(byMime, null);
  assert.equal(MIN_MEDIA_BYTES, 512 * 1024);
});

test('sniff: media under 512 KB is ignored, at or above is kept', () => {
  const small = sniffResponse({
    url: 'https://cdn.test/clip.mp4',
    responseHeaders: [
      { name: 'Content-Type', value: 'video/mp4' },
      { name: 'Content-Length', value: String(MIN_MEDIA_BYTES - 1) },
    ],
    statusCode: 200,
  });
  assert.equal(small, null);

  const exact = sniffResponse({
    url: 'https://cdn.test/clip.mp4',
    responseHeaders: [
      { name: 'Content-Type', value: 'video/mp4' },
      { name: 'Content-Length', value: String(MIN_MEDIA_BYTES) },
    ],
    statusCode: 200,
  });
  assert.equal(exact.kind, 'video');
  assert.equal(exact.size, MIN_MEDIA_BYTES);

  // 206 responses carry the full size only in Content-Range.
  const partial = sniffResponse({
    url: 'https://cdn.test/clip.mp4',
    responseHeaders: [
      { name: 'Content-Type', value: 'video/mp4' },
      { name: 'Content-Range', value: 'bytes 0-1023/50000000' },
      { name: 'Content-Length', value: '1024' },
    ],
    statusCode: 206,
  });
  assert.equal(partial.size, 50000000);

  // A 206 with only a tiny Content-Range total stays filtered.
  const tinyPartial = sniffResponse({
    url: 'https://cdn.test/clip.mp4',
    responseHeaders: [{ name: 'Content-Range', value: 'bytes 0-99/1000' }],
    statusCode: 206,
  });
  assert.equal(tinyPartial, null);
});

test('sniff: only http(s), no error pages, no text pages behind media URLs', () => {
  for (const url of ['blob:https://x.test/abc', 'data:video/mp4;base64,AAAA', 'chrome-extension://x/a.mp4', 'file:///a.mp4']) {
    assert.equal(sniffResponse({ url, responseHeaders: [{ name: 'Content-Type', value: 'video/mp4' }], statusCode: 200 }), null, url);
  }
  const html = sniffResponse({
    url: 'https://cdn.test/login.mp4',
    responseHeaders: [{ name: 'Content-Type', value: 'text/html; charset=utf-8' }],
    statusCode: 200,
  });
  assert.equal(html, null);
  const missing = sniffResponse({
    url: 'https://cdn.test/a.mp4',
    responseHeaders: [{ name: 'Content-Type', value: 'video/mp4' }],
    statusCode: 404,
  });
  assert.equal(missing, null);
});

test('names: Content-Disposition wins, unsafe characters are stripped', () => {
  assert.equal(
    contentDispositionName('attachment; filename="movie final.mp4"'),
    'movie final.mp4',
  );
  assert.equal(
    contentDispositionName("attachment; filename*=UTF-8''%E8%A7%86%E9%A2%91.mp4"),
    '视频.mp4',
  );
  assert.equal(contentDispositionName('inline'), '');
  assert.equal(fileNameFromUrl('https://cdn.test/a/%E7%89%87.mp4?x=1'), '片.mp4');
  assert.equal(fileNameFromUrl('https://cdn.test/'), '');
  assert.equal(contentDispositionName('attachment; filename="../..\\evil.mp4"'), '....evil.mp4');
  const sniffed = sniffResponse({
    url: 'https://cdn.test/download',
    responseHeaders: [
      { name: 'Content-Type', value: 'video/webm' },
      { name: 'Content-Disposition', value: 'attachment; filename="clip.webm"' },
    ],
    statusCode: 200,
  });
  assert.equal(sniffed.name, 'clip.webm');
  assert.equal(extensionOf('https://a.test/x.MP4?sig=1'), 'mp4');
});

test('entries: dedupe by URL, refresh metadata, keep id and protection', () => {
  let list = [];
  list = addEntry(list, { id: 'a', url: 'https://a.test/1.mp4', kind: 'video', size: 600000, name: '1.mp4' });
  list = addEntry(list, { id: 'b', url: 'https://a.test/2.mp4', kind: 'video', size: 700000, name: '2.mp4' });
  assert.equal(list.length, 2);
  // same URL with a new observation: no duplicate, newest first, id kept
  list = addEntry(list, { id: 'c', url: 'https://a.test/1.mp4', kind: 'video', size: 650000 });
  assert.equal(list.length, 2);
  assert.equal(list[0].url, 'https://a.test/1.mp4');
  assert.equal(list[0].id, 'a');
  assert.equal(list[0].size, 650000);
  assert.equal(list[0].name, '1.mp4');

  list = markProtected(list);
  assert.ok(list.every((e) => e.protected === true));
  // a later observation of the same URL must not clear protection
  list = addEntry(list, { id: 'd', url: 'https://a.test/1.mp4', kind: 'video', size: 650000 });
  assert.equal(list[0].protected, true);
  // and un-protected new entries stay unprotected
  list = addEntry(list, { id: 'e', url: 'https://a.test/3.mp4', kind: 'video' });
  assert.equal(list[0].protected, false);
});

test('entries: cap at 50, evicting the oldest', () => {
  let list = [];
  for (let i = 0; i < 60; i += 1) {
    list = addEntry(list, { id: `e${i}`, url: `https://a.test/${i}.mp4`, kind: 'video' });
  }
  assert.equal(list.length, MAX_ENTRIES_PER_TAB);
  assert.equal(MAX_ENTRIES_PER_TAB, 50);
  assert.equal(list[0].url, 'https://a.test/59.mp4');
  assert.equal(list[list.length - 1].url, 'https://a.test/10.mp4');
  assert.equal(list.some((e) => e.url === 'https://a.test/9.mp4'), false);
  // a limit override is honoured
  let small = [];
  for (let i = 0; i < 5; i += 1) small = addEntry(small, { id: `s${i}`, url: `https://a.test/s${i}.mp4`, kind: 'audio' }, { limit: 3 });
  assert.equal(small.length, 3);
  assert.deepEqual(small.map((e) => e.id), ['s4', 's3', 's2']);
  // invalid input is ignored
  assert.deepEqual(addEntry([], null), []);
  assert.deepEqual(addEntry([], { url: '' }), []);
});

test('entries: lookup, downloadability, public shape hides the URL', () => {
  const list = [
    { id: 'x', url: 'https://a.test/v.mp4?token=secret', kind: 'video', size: 1048576, name: 'v.mp4', protected: false },
    { id: 'p', url: 'https://a.test/drm.mp4', kind: 'video', protected: true },
    { id: 'z', url: 'https://a.test/page', kind: '' },
  ];
  assert.equal(findEntry(list, 'x').id, 'x');
  assert.equal(findEntry(list, 'nope'), null);
  assert.equal(findEntry(null, 'x'), null);
  assert.equal(isDownloadable(list[0]), true);
  assert.equal(isDownloadable(list[1]), false);
  assert.equal(isDownloadable(list[2]), false);

  const pub = publicEntry(list[0]);
  assert.equal(pub.id, 'x');
  assert.equal(pub.name, 'v.mp4');
  assert.equal(pub.host, 'a.test');
  assert.equal(pub.size, 1048576);
  assert.equal(pub.sizeLabel, '1 MB');
  assert.equal(pub.typeKey, 'typeVideo');
  assert.equal(JSON.stringify(pub).includes('secret'), false);
  assert.equal('url' in pub, false);
  // no name: filename from URL, then host
  assert.equal(publicEntry(list[1]).name, 'drm.mp4');
  assert.equal(publicEntry({ id: 'q', url: 'https://b.test/', kind: 'audio' }).name, 'b.test');
});

test('format: byte sizes and hosts', () => {
  assert.equal(formatBytes(0), '0 B');
  assert.equal(formatBytes(999), '999 B');
  assert.equal(formatBytes(1024), '1 KB');
  assert.equal(formatBytes(1536), '1.5 KB');
  assert.equal(formatBytes(10 * 1024 * 1024), '10 MB');
  assert.equal(formatBytes(1.25 * 1024 * 1024 * 1024), '1.3 GB');
  assert.equal(formatBytes(-1), '');
  assert.equal(formatBytes(null), '');
  assert.equal(hostOf('https://cdn.test:8443/x'), 'cdn.test:8443');
  assert.equal(hostOf('not a url'), '');
});

test('hls: master playlist variants, quality summary, attribute parsing', () => {
  const master = `#EXTM3U
#EXT-X-VERSION:3
#EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,CODECS="avc1.640028,mp4a.40.2"
1080/index.m3u8
#EXT-X-STREAM-INF:RESOLUTION=1280x720,BANDWIDTH=2800000
720/index.m3u8
#EXT-X-STREAM-INF:BANDWIDTH=800000
low/index.m3u8
`;
  const variants = parseMasterPlaylist(master);
  assert.equal(variants.length, 3);
  assert.deepEqual(variants[0], {
    bandwidth: 5000000,
    width: 1920,
    height: 1080,
    codecs: 'avc1.640028,mp4a.40.2',
    uri: '1080/index.m3u8',
  });
  assert.equal(qualitySummary(variants), '1080p, 720p');

  // media playlist: no variants, no quality
  const media = '#EXTM3U\n#EXTINF:4.0,\nseg0.ts\n#EXTINF:4.0,\nseg1.ts\n#EXT-X-ENDLIST\n';
  assert.deepEqual(parseMasterPlaylist(media), []);
  assert.equal(qualitySummary([]), null);
  assert.equal(qualitySummary([{ bandwidth: 2500000, height: null, width: null }]), '2.5 Mbps');
  const attrs = parseAttrList('METHOD=AES-128,URI="https://k.test/key?a=1,2",IV=0x1');
  assert.equal(attrs.METHOD, 'AES-128');
  assert.equal(attrs.URI, 'https://k.test/key?a=1,2');
  assert.equal(parseAttrList(undefined).METHOD, undefined);
});

test('hls: DRM and unsupported encryption are marked protected; plain AES-128 is not', () => {
  assert.equal(isProtectedPlaylist('#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI="k.key"\n#EXTINF:4,\na.ts\n'), false);
  assert.equal(isProtectedPlaylist('#EXTM3U\n#EXT-X-KEY:METHOD=NONE\n'), false);
  assert.equal(isProtectedPlaylist('#EXTM3U\n#EXTINF:4,\na.ts\n'), false);
  assert.equal(isProtectedPlaylist('#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI="k.key"\n'), true);
  assert.equal(isProtectedPlaylist('#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI="skd://x",KEYFORMAT="com.apple.streamingkeydelivery"\n'), true);
  assert.equal(isProtectedPlaylist('#EXTM3U\n#EXT-X-SESSION-KEY:METHOD=AES-128,KEYFORMAT="urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed"\n'), true);
  assert.equal(isProtectedPlaylist('#EXTM3U\n' + 'x'.repeat(100) + '\n#EXT-X-KEY:METHOD=SAMPLE-AES-CTR\n'), true);
});

test('a playlist is not pushed out by numbered .mp4 pieces, and only two of those are listed', () => {
  const at = (name, more = {}) => ({ url: `https://cdn.test/v/${name}`, kind: 'video', size: 1_500_000, frameId: 0, ...more });
  let list = addEntry([], at('master.m3u8', { kind: 'hls', size: null }));
  for (let i = 0; i < 60; i += 1) list = addEntry(list, at(`seg-${i}.mp4`));
  assert.deepEqual(list.map((e) => e.url.split('/').pop()), ['seg-1.mp4', 'seg-0.mp4', 'master.m3u8']);
  // Whole episodes, another folder or another frame are no pieces of it.
  for (let i = 0; i < 4; i += 1) list = addEntry(list, at(`episode-${i}.mp4`, { size: 200_000_000 }));
  list = addEntry(list, at('sub/seg-9.mp4'));
  list = addEntry(list, at('seg-8.mp4', { frameId: 3 }));
  assert.equal(list.length, 9);
  // Without a playlist nothing is folded.
  let plain = [];
  for (let i = 0; i < 5; i += 1) plain = addEntry(plain, at(`clip${i}.mp4`));
  assert.equal(plain.length, 5);
});

test('a full list gives up old files first and playlists last', () => {
  const names = (list) => list.map((e) => e.url.split('/').pop());
  const item = (name, more = {}) => ({ url: `https://cdn.test/${name}`, kind: 'video', size: null, ...more });
  let list = [item('new.webm'), item('was.webm', { old: true }), item('first.webm'), item('a.m3u8', { kind: 'hls' })];
  list = addEntry(list, item('x.webm'), { limit: 4 });
  assert.deepEqual(names(list), ['x.webm', 'new.webm', 'first.webm', 'a.m3u8']);
  list = addEntry(list, item('y.webm'), { limit: 4 });
  assert.deepEqual(names(list), ['y.webm', 'x.webm', 'new.webm', 'a.m3u8']);
  list = addEntry([item('b.m3u8', { kind: 'hls' }), item('a.m3u8', { kind: 'hls' })], item('c.m3u8', { kind: 'hls' }), { limit: 2 });
  assert.deepEqual(names(list), ['c.m3u8', 'b.m3u8']);
});

test('a playlist saved as .m3u8.txt is recognised', () => {
  const headers = [{ name: 'content-type', value: 'text/plain' }];
  assert.equal(sniffResponse({ url: 'https://cdn.test/a.m3u8.txt?x=1', responseHeaders: headers })?.kind, 'hls');
  assert.equal(sniffResponse({ url: 'https://cdn.test/a.txt', responseHeaders: headers }), null);
});

test('sniffDomMediaUrl accepts http(s) video and HLS URLs and rejects segments, audio, non-http, and extensionless URLs', () => {
  assert.deepEqual(sniffDomMediaUrl('https://cdn.test/movies/demo.mp4?sig=1'), {
    url: 'https://cdn.test/movies/demo.mp4?sig=1',
    kind: 'video',
    name: 'demo.mp4',
  });
  assert.deepEqual(sniffDomMediaUrl('http://cdn.test/live/master.m3u8'), {
    url: 'http://cdn.test/live/master.m3u8',
    kind: 'hls',
    name: 'master.m3u8',
  });
  assert.deepEqual(sniffDomMediaUrl('https://cdn.test/a.m3u8.txt'), {
    url: 'https://cdn.test/a.m3u8.txt',
    kind: 'hls',
    name: 'a.m3u8.txt',
  });
  for (const rejected of [
    'https://cdn.test/seg-1.ts',
    'https://cdn.test/chunk.m4s',
    'https://cdn.test/part.m2ts',
    'https://cdn.test/frag.m4f',
    'https://cdn.test/track.mp3',
    'https://cdn.test/audio.m4a',
    'https://cdn.test/sound.ogg',
    'blob:https://cdn.test/1234',
    'data:video/mp4;base64,AAAA',
    'file:///tmp/video.mp4',
    'ftp://cdn.test/video.mp4',
    'https://site.test/watch?v=123',
    'https://site.test/video',
    'https://site.test/index.html',
    'https://site.test/thumb.jpg',
    'https://site.test/a.txt',
    '',
    null,
  ]) {
    assert.equal(sniffDomMediaUrl(rejected), null, `expected rejected: ${String(rejected)}`);
  }
});

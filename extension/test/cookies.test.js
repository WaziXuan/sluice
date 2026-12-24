// Which cookies go along with a file: the ones Chrome would send, and no others.
import test from 'node:test';
import assert from 'node:assert/strict';

import { cookieGoesAlong } from '../lib/cookies.js';

const file = 'https://cdn.player.test/v.mp4';
const under = (topLevelSite, more = {}) => ({ name: 'a', partitionKey: { topLevelSite, ...more } });

test('an ordinary cookie always goes along', () => {
  assert.equal(cookieGoesAlong({ name: 'a' }, file, 'https://news.test/'), true);
});

test('a cookie kept for one top page goes along only below that page', () => {
  assert.equal(cookieGoesAlong(under('https://news.test'), file, 'https://www.news.test/a'), true);
  assert.equal(cookieGoesAlong(under('https://news.test'), file, 'https://othernews.test/a'), false);
  assert.equal(cookieGoesAlong(under('https://news.test'), file, 'http://news.test/a'), false);
  assert.equal(cookieGoesAlong(under('https://news.test'), file, ''), false);
  assert.equal(cookieGoesAlong(under('https://player.test'), file, file), true);
  assert.equal(cookieGoesAlong(under('https://player.test', { hasCrossSiteAncestor: true }), file, file), false);
});

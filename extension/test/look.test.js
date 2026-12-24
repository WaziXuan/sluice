// The extension has the colours of the desktop window, and all of its text can be read.
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const read = (path) => readFileSync(new URL('../../' + path, import.meta.url), 'utf8');
const theme = read('crates/window/src/theme.rs');
/** [light, dark] of a colour in theme.rs. */
function desktop(name) {
  const body = theme.match(new RegExp(`pub fn ${name}\\(\\) -> Color32 \\{([^}]*)\\}`))[1];
  return body.match(/0x([0-9A-F]{6})/g).slice(0, 2).map((hex) => '#' + hex.slice(2).toLowerCase());
}
const NAMES = {
  bg: 'bg', card: 'surface', raised: 'raised', hover: 'hover', line: 'border', outline: 'outline', track: 'track', button: 'btn',
  'button-line': 'btn_line', 'button-hover': 'btn_hover', 'button-active': 'btn_active', popup: 'popup', text: 'text', muted: 'text3',
  link: 'accent', accent: 'accent_fill', 'accent-text': 'on_accent', success: 'success', warn: 'warning', danger: 'danger',
};
const CARD = { 'sf-card': 'popup', 'sf-line': 'border', 'sf-text': 'text', 'sf-muted': 'text3', 'sf-accent': 'accent_fill', 'sf-ok': 'success', 'sf-warn': 'warning', 'sf-danger': 'danger' };

function colours(path) {
  const css = read(path);
  const dark = css.indexOf('prefers-color-scheme: dark');
  const vars = (text) => Object.fromEntries([...text.matchAll(/--([a-z-]+): (#[0-9a-f]{6});/gi)].map(([, name, value]) => [name, value.toLowerCase()]));
  return [vars(css.slice(0, dark)), vars(css.slice(dark))];
}

for (const path of ['extension/popup/popup.css', 'extension/content/content.js', 'extension/content/feedback.js', 'extension/welcome/welcome.css']) {
  test(`${path} has the colours of theme.rs`, () => {
    const modes = colours(path);
    assert.deepEqual(Object.keys(modes[0]), Object.keys(modes[1]), 'both modes name the same colours');
    modes.forEach((vars, mode) => {
      for (const [name, value] of Object.entries(vars)) {
        if (name === 'tab') continue; // the chosen tab: surface by day, a pressed button by night
        const from = { ...NAMES, ...CARD }[name] ?? (name === 'outline' ? 'border_strong' : name);
        const wanted = from === 'outline' ? desktop('border_strong') : desktop(from);
        assert.equal(value, wanted[mode], `--${name}, ${mode ? 'dark' : 'light'}`);
      }
    });
  });
}

const channel = (v) => (v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
const light = (hex) => [1, 3, 5].reduce((sum, at, i) => sum + [0.2126, 0.7152, 0.0722][i] * channel(parseInt(hex.slice(at, at + 2), 16) / 255), 0);
const contrast = (a, b) => (Math.max(light(a), light(b)) + 0.05) / (Math.min(light(a), light(b)) + 0.05);

test('text has a contrast of 4.5, outlines and dots of 3, on every surface they stand on', () => {
  const [day, night] = colours('extension/popup/popup.css');
  for (const [mode, c] of [['light', day], ['dark', night]]) {
    const check = (names, surfaces, least) => {
      for (const name of names) for (const on of surfaces) {
        const got = contrast(c[name], c[on]);
        assert.ok(got >= least, `${mode}: ${name} on ${on} is ${got.toFixed(2)}`);
      }
    };
    check(['text'], ['bg', 'card', 'raised', 'hover', 'popup', 'button', 'button-hover', 'button-active', 'tab'], 4.5);
    check(['muted', 'link'], ['bg', 'card', 'hover', 'popup'], 4.5);
    check(['muted'], ['raised'], 4.5);
    check(['accent-text'], ['accent'], 4.5);
    check(['outline'], ['bg', 'card', 'button'], 3);
    check(['success', 'warn', 'danger', 'accent', 'muted'], ['bg', 'card', 'popup', 'hover'], 3);
  }
});

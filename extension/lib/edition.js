// What only the edition from GitHub does. The Chrome Web Store edition has
// `store/edition.js` in this place, with none of it.

const YOUTUBE = 'youtube';
const RELOADED = 'reloadedFor';

/** Off until the user turns it on. */
export async function allowsYouTube() {
  try {
    return (await chrome.storage.local.get(YOUTUBE))[YOUTUBE] === true;
  } catch {
    return false;
  }
}

/** The switches of this edition, for the options of the popup. `failed` says that one was not kept. */
export async function addOptions(place, failed) {
  const zh = chrome.i18n.getUILanguage().startsWith('zh');
  const row = document.createElement('label');
  row.className = 'row';
  const label = document.createElement('span');
  label.textContent = zh ? '在 YouTube 上识别视频' : 'Look for videos on YouTube';
  const input = document.createElement('input');
  input.type = 'checkbox';
  input.id = 'youtube';
  input.setAttribute('role', 'switch');
  row.append(label, input);
  const note = document.createElement('p');
  note.className = 'site-hint edition-note';
  note.textContent = zh ? '只下载你有权保存的内容。不保证能下载，刷新网页后生效。' : 'Only download what you have the right to save. It may not work. Reload the page after a change.';
  place.append(row, note);
  input.checked = await allowsYouTube();
  input.addEventListener('change', async () => {
    const wanted = input.checked;
    try {
      await chrome.storage.local.set({ [YOUTUBE]: wanted });
    } catch {
      input.checked = !wanted;
      failed();
    }
  });
}

const parts = (version) => (/^\d+(\.\d+){0,3}$/.test(version) ? version.split('.').map(Number) : null);

export function isNewer(version, than) {
  const [a, b] = [parts(String(version)), parts(String(than))];
  if (!a || !b) return false;
  for (let i = 0; i < 4; i += 1) {
    if ((a[i] ?? 0) !== (b[i] ?? 0)) return (a[i] ?? 0) > (b[i] ?? 0);
  }
  return false;
}

/**
 * Sluice puts a newer extension into the folder when it updates itself. Chrome goes on with
 * the old one until it is started again or the extension reloads itself, which is what the
 * function given back does: when there is nothing to do, and once for each version.
 */
export function followFolder({ busy }) {
  let checking = false;
  return async () => {
    if (checking || busy()) return;
    checking = true;
    try {
      const response = await fetch(chrome.runtime.getURL('manifest.json'), { cache: 'no-store' });
      const { version } = await response.json();
      if (!isNewer(version, chrome.runtime.getManifest().version)) return;
      if ((await chrome.storage.local.get(RELOADED))[RELOADED] === version || busy()) return;
      await chrome.storage.local.set({ [RELOADED]: version });
      if (!busy()) chrome.runtime.reload();
    } catch {
      // The folder is just being changed, or is gone.
    } finally {
      checking = false;
    }
  };
}

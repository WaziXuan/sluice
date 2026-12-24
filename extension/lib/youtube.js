// Whose videos may only be downloaded with permission: YouTube's terms and the rules of
// the Chrome Web Store both say so. What is allowed there is up to the edition.

const HOSTS = ['youtube.com', 'youtu.be', 'youtube-nocookie.com', 'youtubekids.com', 'youtube.googleapis.com', 'googlevideo.com'];

/** An address of YouTube, or of the servers its videos come from. */
export function isYouTube(address) {
  let host;
  try {
    host = new URL(address).hostname.replace(/\.+$/, '');
  } catch {
    return false;
  }
  return HOSTS.some((own) => host === own || host.endsWith(`.${own}`));
}

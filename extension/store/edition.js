// The Chrome Web Store edition. `scripts/package-webstore.py` puts this file in the place
// of `lib/edition.js`: no YouTube, no switch for it, and only Chrome installs updates.

export const allowsYouTube = async () => false;
export const addOptions = async () => {};
export const followFolder = () => async () => {};

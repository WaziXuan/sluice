// Which cookies Chrome itself would send. A partitioned cookie belongs to one top page:
// an embedded player gets it only below the site it was set under.

function within(url, site) {
  try {
    const at = new URL(url);
    const top = new URL(site);
    return at.protocol === top.protocol
      && (at.hostname === top.hostname || at.hostname.endsWith(`.${top.hostname}`));
  } catch {
    return false;
  }
}

export function cookieGoesAlong({ partitionKey }, url, page) {
  const site = partitionKey?.topLevelSite;
  if (!site) return true;
  // Set by a page of the same site that sat inside a foreign one; it does not count here.
  if (partitionKey.hasCrossSiteAncestor && within(url, site)) return false;
  return within(page, site);
}

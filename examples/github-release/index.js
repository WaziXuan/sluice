// https://github.com/<owner>/<repo>/releases/tag/<tag>  ->  every file of that release
gopeed.events.onResolve(async (ctx) => {
  const [, owner, repo, , , ...tag] = new URL(ctx.req.url).pathname.split("/");
  const api = `https://api.github.com/repos/${owner}/${repo}/releases/tags/${tag.join("/")}`;
  const answer = await fetch(api, { headers: { Accept: "application/vnd.github+json" } });
  if (answer.status === 404) throw new MessageError("This release does not exist");
  if (!answer.ok) throw new MessageError(`GitHub answered ${answer.status}`);
  const release = await answer.json();
  const extra = /\.(sha\d+|md5|sig|asc|sigstore)(\.txt)?$/i;
  const files = release.assets
    .filter((file) => gopeed.settings.checksums || !extra.test(file.name))
    .map((file) => ({
      name: file.name,
      size: file.size,
      req: { url: file.browser_download_url },
    }));
  if (!files.length) throw new MessageError("This release has no files of its own");
  ctx.res = { name: `${repo} ${release.tag_name}`, files };
});

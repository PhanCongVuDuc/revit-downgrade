// Tells Bing, Yandex and the other IndexNow search engines that the site's pages changed, so they recrawl them soon
// instead of waiting for their next visit. Run it after a deploy, once the new pages are live:
//   npm run indexnow
// It sends every address in dist/sitemap.xml. The key proves the site is ours: the same key is served as
// https://revitdowngrade.com/<key>.txt from public/. It is not a secret.
import { readFile } from 'node:fs/promises';
import { resolve } from 'node:path';

const HOST = 'revitdowngrade.com';
const KEY = '6930ebed06c82435a1ed5a06d42f231f';
const ENDPOINT = 'https://api.indexnow.org/indexnow';

const sitemap = await readFile(resolve(import.meta.dirname, '../dist/sitemap.xml'), 'utf8');
const urlList = [...sitemap.matchAll(/<loc>([^<]+)<\/loc>/g)].map((m) => m[1] ?? '').filter((u) => u !== '');
if (urlList.length === 0) {
  throw new Error('dist/sitemap.xml lists no pages: run npm run build first');
}

const resp = await fetch(ENDPOINT, {
  method: 'POST',
  headers: { 'content-type': 'application/json; charset=utf-8' },
  body: JSON.stringify({ host: HOST, key: KEY, keyLocation: `https://${HOST}/${KEY}.txt`, urlList }),
});
// 200 and 202 both mean accepted; anything else names the problem in its status.
console.log(`IndexNow: ${String(resp.status)} ${resp.statusText} for ${String(urlList.length)} pages`);
if (!resp.ok) {
  process.exitCode = 1;
}

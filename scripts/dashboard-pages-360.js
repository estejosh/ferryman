// Opens every dashboard page at 360 px (a small phone) with a mocked server and checks that
// no page is wider than the screen, nothing that can be pressed sits off its edge, and the
// Menu opens the nav. Also checks the Home counts read the server's task states.
// Usage: node scripts/dashboard-pages-360.js crates/ferryman-server/src/dashboard.html <chrome.exe>
// (needs playwright-core)
const { chromium } = require('playwright-core');
const fs = require('fs');
const html = fs.readFileSync(process.argv[2], 'utf8');
const pages = [...new Set([...html.matchAll(/^pages\.([a-z]+) =/gm)].map((m) => m[1]))];
const now = new Date().toISOString();
const long = 'x'.repeat(220);
const tasks = [
  { id: 'a-very-long-order-id-' + long, title: 'Claimed ' + long, state: { status: 'claimed', by: 'ichabod-beastly-swarm' }, sig: 'valid', task: long, holder: 'ichabod-beastly-swarm', stage: 'claimed' },
  { id: 'o2', title: 'Open', state: { status: 'open' }, sig: 'valid', task: 'two', stage: 'pending' },
  { id: 'o3', title: 'Waiting', state: { status: 'awaiting_review', by: 'w', revision: 1 }, sig: 'valid', task: 'three' },
  { id: 'o4', title: 'Unsigned', state: { status: 'open' }, sig: 'unsigned', task: 'four' },
  { id: 'o5', title: 'Unsigned, killed', state: { status: 'killed', by: 'h', at: '2026-12-08T00:00:00Z' }, sig: 'unsigned', task: 'five' },
];
const items = [{ project: 'ferryman', id: 'engine-down-x', kind: 'engine-policy', title: 'Engine down ' + long, why: 'w', asked_by: 'a', asked_at: now, options: ['Block x', 'Retry now x', 'Keep re-routing', 'Leave all 37 as they are'] }];
const body = (path) => {
  if (path === '/api/tasks') return tasks;
  if (path === '/api/roster') return [{ name: 'ichabod-beastly-swarm-' + long, role: 'worker', key: 'k' }];
  if (path === '/api/approvals') return { items };
  if (path === '/api/session' || path === '/api/me') return { name: 'josh' };
  return {};
};
(async () => {
  const browser = await chromium.launch({ executablePath: process.argv[3] });
  const page = await browser.newPage({ viewport: { width: 360, height: 780 } });
  await page.addInitScript(() => sessionStorage.setItem('ferryman.dashboard.token', 't'));
  await page.route('**/*', (route) => {
    const u = new URL(route.request().url());
    if (u.pathname === '/') return route.fulfill({ contentType: 'text/html', body: html });
    if (u.pathname.startsWith('/api/')) return route.fulfill({ contentType: 'application/json', body: JSON.stringify(body(u.pathname)) });
    return route.fulfill({ status: 404, body: '' });
  });
  let bad = 0;
  for (const name of pages) {
    await page.goto('http://dash.test/#' + name);
    await page.waitForTimeout(700);
    const r = await page.evaluate(() => {
      const vw = document.documentElement.clientWidth;
      const off = [...document.querySelectorAll('button, a, input, select, textarea')]
        .filter((e) => e.offsetParent !== null && !e.closest('.side, .drawer[aria-hidden="true"]') && !e.closest('[style*="overflow-x"], .scroll, .tabs, table'))
        .filter((e) => { const x = e.getBoundingClientRect(); return x.width > 0 && (x.left < -1 || x.right > vw + 1); })
        .map((e) => (e.textContent || e.id || e.tagName).trim().slice(0, 30));
      const main = document.querySelector('#main');
      return { vw, sw: document.documentElement.scrollWidth, mainOver: main.scrollWidth - main.clientWidth, off };
    });
    const ok = r.sw <= r.vw && r.mainOver <= 1 && r.off.length === 0;
    if (!ok) { bad++; await page.screenshot({ path: `pages360-${name}.png`, fullPage: true }); }
    console.log(ok ? 'ok  ' : 'BAD ', name, JSON.stringify(r));
  }
  await page.goto('http://dash.test/#home');
  await page.waitForTimeout(700);
  const counts = await page.evaluate(() => [...document.querySelectorAll('.card .v')].map((e) => e.textContent.trim()));
  console.log('home counts', counts.join(' '));
  const banner = await page.evaluate(() => (document.querySelector('.notice') || {}).textContent || '');
  if (!/1\s+record does not/.test(banner)) { bad++; console.log('BAD banner should count only the live unsigned record:', banner.trim().slice(0, 80)); }
  if (counts[0] !== '1' || counts[2] !== '2') { bad++; console.log('BAD home counts: want being worked 1, unclaimed 2'); }
  await page.click('#menu');
  const menu = await page.evaluate(() => getComputedStyle(document.querySelector('.side')).display !== 'none');
  console.log(menu ? 'ok   menu opens the nav' : 'BAD  menu does not open the nav');
  if (!menu) bad++;
  await browser.close();
  process.exit(bad ? 1 : 0);
})();

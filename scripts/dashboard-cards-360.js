// Renders the dashboard's approval cards at 360 px with every card shape and checks that
// nothing overflows sideways and every button is fully on screen.
// Usage: node scripts/dashboard-cards-360.js crates/ferryman-server/src/dashboard.html <chrome.exe>
// (needs playwright-core; screenshots go to $TMPDIR or the current folder)
const { chromium } = require('playwright-core');
const fs = require('fs');
const html = fs.readFileSync(process.argv[2], 'utf8');
const blob = '{"ts":"2026-12-04T00:32:22.370Z","type":"agent_event","event":{"type":"content_update","contentType":"tool","toolName":"run_commands","toolCallId":"call_21f1aa2ec7ca41e5979753a9","update":{"stream":"s...';
const now = new Date().toISOString();
const items = [
  { project: 'ferryman', id: 'engine-down-x', kind: 'engine-policy', title: `Engine tokenlab (model DeepSeek-V4.1-Flash) on grouchly failed 2 run(s) in a row: ${blob}`, why: 'It is left alone until Fri. (86 older hold(s) like it in ferryman are folded into this one.)', asked_by: 'ichabod-grouchly-swarm', asked_at: now, options: ['Block tokenlab', 'Retry now tokenlab', 'Keep re-routing'] },
  { project: 'hone', id: 'order-stuck-y', kind: 'engine-policy', title: 'Order stuck', why: 'x', asked_by: 'a', asked_at: now, options: ['Retry now', 'Block claude-sonnet', 'Block glm-flash', 'Block hone', 'Keep waiting'] },
  { project: 'ferryman', id: 'release:v0.6.6', kind: 'release', title: 'Release v0.6.6 at 891c3d1905317dae23f38c2618f34f0f17a7b30c', why: 'Tests passed.', asked_by: 'ichabod-beastly-swarm', asked_at: now, options: ['Approve', 'Decline'] },
  { project: 'natv', id: 'head-z', kind: 'head', title: 'Make ichabod-grouchly-swarm-with-a-very-long-name the head agent of natv', why: 'The head agent runs natv.', asked_by: 'b', asked_at: now, options: ['Approve', 'Decline'] },
  { project: 'redaktly', id: 'clarify-1', kind: 'clarify', title: 'Which path? C:\Users\someone\AppData\Local\ferryman\operators\devices\josh.724b5c64df9d.json', why: '`cargo build --release --target x86_64-unknown-linux-musl -p ferryman-cli`', asked_by: 'c', asked_at: now, options: ['Accept recommended', 'Keep holding'] },
  { project: 'bullship', id: 'hw-o-claude-ai-josh-1796610082447', kind: 'access', title: 'Allow the steward to mint Birderlands test invites', why: 'Tier 2.', asked_by: 'd', asked_at: now, options: ['Approve', 'Deny'] },
];
(async () => {
  const browser = await chromium.launch({ executablePath: process.argv[3] });
  const page = await browser.newPage({ viewport: { width: 360, height: 780 } });
  await page.addInitScript(() => sessionStorage.setItem('ferryman.dashboard.token', 't'));
  await page.route('**/*', (route) => {
    const u = new URL(route.request().url());
    if (u.pathname === '/' ) return route.fulfill({ contentType: 'text/html', body: html });
    if (u.pathname === '/api/approvals') return route.fulfill({ contentType: 'application/json', body: JSON.stringify({ items }) });
    if (u.pathname.startsWith('/api/')) return route.fulfill({ contentType: 'application/json', body: '{}' });
    return route.fulfill({ status: 404, body: '' });
  });
  let bad = 0;
  for (const hash of ['#review', '#home']) {
    await page.goto('http://dash.test/' + hash);
    await page.waitForTimeout(1500);
    const r = await page.evaluate(() => {
      const vw = document.documentElement.clientWidth;
      const btns = [...document.querySelectorAll('[data-approve-answer]')];
      const off = btns.filter((b) => { const x = b.getBoundingClientRect(); return x.left < 0 || x.right > vw + 0.5; }).map((b) => b.textContent);
      return { vw, sw: document.documentElement.scrollWidth, buttons: btns.length, off };
    });
    console.log(hash, JSON.stringify(r));
    if (r.buttons === 0 || r.sw > r.vw || r.off.length) bad++;
    await page.screenshot({ path: `cards360${hash.slice(1)}.png`, fullPage: true });
  }
  await browser.close();
  process.exit(bad ? 1 : 0);
})();

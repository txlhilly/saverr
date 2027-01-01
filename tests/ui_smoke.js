#!/usr/bin/env node
// Drives the real web UI (static/index.html + app.js) in jsdom against a running Saverr that
// is pointed at tests/mock_plex.py (build it with --features dev-overrides). Optional developer test:
//   npm install jsdom   (in any temp dir)   then   NODE_PATH=<dir>/node_modules node tests/ui_smoke.js http://127.0.0.1:18081
const { JSDOM } = require('jsdom');
const base = process.argv[2] || 'http://127.0.0.1:18081';
let failed = 0, total = 0;
const check = (c, l) => { total++; if (!c) failed++; console.log((c ? '  ok   ' : '  FAIL ') + l); };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn, ms = 15000) {
  const end = Date.now() + ms;
  while (Date.now() < end) { if (await fn()) return true; await sleep(100); }
  return false;
}

(async () => {
  const session = await (await fetch(base + '/api/auth/session')).json();
  if (!session.local) throw new Error('Complete setup on a disposable test instance with local bypass first');
  // Configure the server through the API first (the settings dialog needs showModal, absent in jsdom).
  await fetch(base + '/api/settings', { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-Saverr-Request': '1' },
    body: JSON.stringify({ server: '127.0.0.1:32499', server_token: 'srvtoken' }) });

  const html = await (await fetch(base + '/')).text();
  const dom = new JSDOM(html, { url: base + '/', runScripts: 'outside-only', pretendToBeVisual: true });
  const w = dom.window;
  w.fetch = (u, o) => fetch(new URL(u, base), o);
  w.confirm = () => true;
  const $ = (id) => w.document.getElementById(id);
  const click = (id) => $(id).dispatchEvent(new w.Event('click', { bubbles: true }));
  const change = (id) => $(id).dispatchEvent(new w.Event('change', { bubbles: true }));
  const src = await (await fetch(base + '/app.js')).text();
  w.eval(src);

  console.log('[movies]');
  await sleep(300);
  check($('btn-download').disabled, 'download disabled before selection');
  $('search').value = 'inception';
  click('btn-search');
  check(await until(() => $('results').options.length === 1 && !$('results').disabled), 'single hit auto-selected');
  check($('media-title').textContent === 'Inception (2010)', 'title + year shown: ' + $('media-title').textContent);
  check($('media-rating').textContent === 'PG-13' && $('media-score').textContent === '8.8', 'rating and score shown');
  check(!$('thumb').hidden && $('thumb').src.includes('/api/thumb?id=10'), 'thumbnail via proxy');
  check(!$('btn-download').disabled, 'download enabled');
  click('btn-download');
  check(await until(() => /Download Completed/.test($('dl-title').textContent)), 'movie download completes: ' + $('dl-title').textContent);
  check($('dl-title').classList.contains('ok'), 'completion styled green');
  $('search').value = 'zzz'; click('btn-search');
  await until(() => /No results/.test($('results').options[0]?.text || ''));
  check(/No results found!/.test($('results').options[0].text), 'no results message');
  check($('dl').hidden, 'old completion message cleared on new search');

  console.log('[tv shows]');
  w.document.querySelector('input[value="show"]').checked = true;
  w.document.querySelector('input[value="show"]').dispatchEvent(new w.Event('change', { bubbles: true }));
  check(!$('pickers').hidden && $('search-label').textContent === 'Search TV Show:', 'TV pickers visible, label updated');
  $('search').value = 'breaking bad'; click('btn-search');
  check(await until(() => $('seasons').options.length > 0 && $('episodes').options.length > 0), 'seasons and episodes populated');
  const seasons = [...$('seasons').options].map((o) => o.text);
  check(seasons.join('|') === 'All Seasons|Season 1|Season 2', 'seasons: ' + seasons.join(' | '));
  check($('seasons').selectedIndex === 1, 'first real season preselected (like the original)');
  const eps = [...$('episodes').options].map((o) => o.text);
  check(eps.join('|') === 'All Episodes|1 - Pilot|2 - Cat\'s in the Bag...', 'episodes with All Episodes first: ' + eps.join(' | '));
  check($('episodes').selectedIndex === 1 && $('media-title').textContent === 'Pilot', 'first real episode is the default');
  $('episodes').value = 'all'; change('episodes');
  check(/Download All Episodes from Season 1/.test($('media-title').textContent), 'All-episodes notice: ' + $('media-title').textContent);
  click('btn-download');
  check(await until(() => /Download Completed|already existed|Completed: 2 of 2/.test($('dl-title').textContent)), 'season download completes: ' + $('dl-title').textContent);
  $('seasons').value = 'all'; change('seasons');
  check(await until(() => /All Seasons/.test($('media-title').textContent)), 'All seasons notice shown');
  check([...$('episodes').options].map((o) => o.text).join('|') === 'All Episodes', 'All Seasons -> Episode shows "All Episodes"');
  check(!$('btn-download').disabled, 'download enabled for all seasons');

  console.log('[music]');
  w.document.querySelector('input[value="artist"]').checked = true;
  w.document.querySelector('input[value="artist"]').dispatchEvent(new w.Event('change', { bubbles: true }));
  check($('season-label').textContent === 'Album:' && $('episode-label').textContent === 'Track:', 'Album/Track labels');
  $('search').value = 'daft'; click('btn-search');
  check(await until(() => $('episodes').options.length > 0), 'albums and tracks populated');
  check([...$('seasons').options].map((o) => o.text).join('|') === 'All Albums|Discovery|Homework', 'albums + All Albums');
  check([...$('episodes').options].map((o) => o.text).join('|') === 'All Tracks|One More Time|Aerodynamic', 'All Tracks first, then the tracks');
  check($('episodes').selectedIndex === 1 && $('media-title').textContent === 'One More Time', 'first real track is the default');

  console.log('[pause / cancel UI]');
  w.document.querySelector('input[value="movie"]').checked = true;
  w.document.querySelector('input[value="movie"]').dispatchEvent(new w.Event('change', { bubbles: true }));
  $('search').value = 'slow'; click('btn-search');
  await until(() => $('results').options.length === 1 && !$('results').disabled);
  click('btn-download');
  check(await until(() => !$('bar').hidden && !$('btn-pause').hidden), 'progress bar + pause button shown');
  check(await until(() => /\(\d+%\)/.test($('dl-progress').textContent)), 'progress text: ' + $('dl-progress').textContent);
  check($('btn-download').disabled, 'download button disabled while active');
  click('btn-pause');
  check(await until(() => $('btn-pause').textContent === 'Resume' && /Paused/.test($('dl-progress').textContent)), 'pause shows Resume + "Download Paused!"');
  click('btn-pause');
  check(await until(() => $('btn-pause').textContent === 'Pause' && !/Paused/.test($('dl-progress').textContent)), 'resume restores Pause');
  click('btn-cancel');
  check(await until(() => /Download Cancelled!/.test($('dl-title').textContent)), 'cancel shows "Download Cancelled!"');
  check($('btn-cancel').hidden && $('btn-pause').hidden, 'buttons hidden after cancel');

  console.log('[settings dialog]');
  w.HTMLDialogElement.prototype.showModal = function () { this.setAttribute('open', ''); };
  click('btn-settings');
  check(await until(() => $('path-movie').value !== ''), 'settings loaded');
  check($('path-movie').value.endsWith('/movies') && $('path-show').value.endsWith('/tv-shows') && $('path-artist').value.endsWith('/albums'),
    'every box shows its real folder: ' + [$('path-movie').value, $('path-show').value, $('path-artist').value].join(', '));
  check($('path-movie').placeholder === $('path-movie').value, 'placeholder is the default folder');
  check($('folders').querySelector('summary').textContent === 'Folders per media type' && !$('folders').open, 'collapsible "Folders per media type" section, closed while on defaults');
  check(/do not need to change anything/i.test($('folders').textContent), 'section says no input is required');
  check(!/incomplete/i.test($('settings').textContent), 'incomplete folder is not mentioned in the UI');
  check(!$('open-warning').hidden && /Local sign-in is disabled/.test($('open-warning').textContent), 'local bypass banner shown');
  check($('opt-insecure-row').hidden && !$('opt-ssl').checked, 'self-signed option hidden while HTTPS is off');
  $('opt-ssl').checked = true; change('opt-ssl');
  check(!$('opt-insecure-row').hidden, 'self-signed option appears when HTTPS is ticked');
  $('opt-ssl').checked = false; change('opt-ssl');
  await sleep(200);
  check(/Use HTTPS/.test($('opt-ssl').parentElement.textContent) && !/SSL required/.test($('settings').textContent), 'HTTPS option labelled clearly');
  check(/Log errors and download actions to a file/.test($('opt-log').parentElement.textContent), 'log option labelled clearly');
  check($('settings').querySelector('footer a').href === 'https://github.com/txlhilly/saverr', 'Help link points at this project');
  $('manual-server').value = '10.9.9.9:32400'; $('manual-token').value = '';
  click('btn-manual');
  check(await until(() => /access token/i.test($('server-status').textContent)), 'manual server needs its own token: ' + $('server-status').textContent);
  $('path-show').value = '../escape';
  click('btn-folders');
  check(await until(() => /must be inside|cannot contain/i.test($('folders-status').textContent)), 'bad folder rejected: ' + $('folders-status').textContent);
  $('path-show').value = '';
  click('btn-folders');
  check(await until(() => /Folders Saved/.test($('folders-status').textContent)), 'folders saved');
  check($('path-show').value.endsWith('/tv-shows'), 'clearing a box restores its default: ' + $('path-show').value);
  $('path-show').value = 'series';
  click('btn-folders');
  check(await until(() => $('path-show').value.endsWith('/series')), 'relative name expanded to a full path: ' + $('path-show').value);
  await sleep(200);
  $('settings').dispatchEvent(new w.Event('close'));
  check(await until(() => $('folders').open), 'section opens when a folder differs from the default');

  console.log('[xss]');
  check(!/<script(?![^>]*\ssrc=)/i.test(html) && !/\son[a-z]+\s*=/i.test(html) && !/\sstyle\s*=/i.test(html),
    'no inline scripts, handlers or style attributes in index.html (CSP-safe)');

  console.log(`\n${total - failed}/${total} UI checks passed`);
  process.exit(failed ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(1); });

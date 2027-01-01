'use strict';
// Saverr web UI. Plain JS, no build step. All server-supplied text is inserted with
// textContent / option.text so Plex metadata can never inject markup.

const $ = (id) => document.getElementById(id);

const TYPES = {
  movie:  { searchLabel: 'Search Movie:',     hint: "Type the beginning of the title. The first letter must match; a leading 'The' or 'A' is ignored", found: 'Movies' },
  show:   { searchLabel: 'Search TV Show:',   hint: "Type the beginning of the title. The first letter must match; a leading 'The' or 'A' is ignored", found: 'TV Shows', parent: 'Season:', child: 'Episode:' },
  artist: { searchLabel: 'Search Artist:',    hint: 'Searches by artist name', found: 'Artists', parent: 'Album:', child: 'Track:' },
};

const S = {
  type: 'movie',
  results: [],     // search hits
  item: null,      // selected movie / show / artist
  parents: [],     // seasons or albums
  children: [],    // episodes or tracks
  configured: false,
  job: null,       // last download snapshot
  timer: null,
  selection: 0,
  submitting: false,
  polling: false,
  failures: 0,
  restoredTimer: null,
  statusVersion: 0,
};

// ---------- helpers ----------

async function api(path, opts = {}) {
  const init = { method: opts.method || 'GET', headers: {} };
  if (opts.signal) init.signal = opts.signal;
  // Required by the server on every state-changing request (blocks requests forged by other websites).
  if (init.method !== 'GET') init.headers['X-Saverr-Request'] = '1';
  if (opts.body !== undefined) {
    init.headers['Content-Type'] = 'application/json';
    init.body = JSON.stringify(opts.body);
  }
  let resp;
  try {
    resp = await fetch('/api' + path, init);
  } catch (e) {
    throw new Error('Cannot reach the Saverr server');
  }
  let data = null;
  try { data = await resp.json(); } catch (_) { /* non-JSON error body */ }
  if (resp.status === 401 && !$('workspace').hidden) {
    $('workspace').hidden = true;
    location.reload();
  }
  if (!resp.ok) throw new Error((data && data.error) || `Request failed (${resp.status})`);
  return data;
}

function byteSize(n) {
  const sfx = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];
  let i = 0;
  while (n >= 1024 && i < sfx.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(1)} ${sfx[i]}`;
}

function eta(secs) {
  if (secs == null) return '';
  if (secs < 60) return ' - less than a minute remaining';
  const m = Math.round(secs / 60);
  if (m < 120) return ` - approx. ${m} minute${m === 1 ? '' : 's'} remaining`;
  return ` - approx. ${(m / 60).toFixed(1)} hours remaining`;
}

function setOptions(select, options, selectedIndex = 0) {
  select.replaceChildren();
  options.forEach((o) => select.add(new Option(o.label, o.value)));
  if (options.length) select.selectedIndex = Math.min(selectedIndex, options.length - 1);
}

function clearInfo() {
  $('media-title').textContent = '';
  $('media-title').classList.remove('error');
  $('media-rating').textContent = '';
  $('media-score').textContent = '';
  $('media-summary').textContent = '';
  $('thumb').hidden = true;
}

function showInfo({ title, rating, score, summary }) {
  $('media-title').classList.remove('error');
  $('media-title').textContent = title || '';
  $('media-rating').textContent = rating || '';
  $('media-score').textContent = score || '';
  $('media-summary').textContent = summary || '';
}

function showBanner(text, isError) {
  clearInfo();
  $('media-title').textContent = isError ? text : '';
  $('media-title').classList.toggle('error', !!isError);
  $('media-summary').textContent = isError ? '' : text;
}

function describe(item) {
  const t = item.year ? `${item.title} (${item.year})` : item.title;
  const out = { title: t, summary: item.summary || '' };
  if (item.kind !== 'artist') out.rating = item.content_rating || 'No Rating';
  if (item.rating != null) out.score = String(item.rating);
  return out;
}

function jobIsActive() { return !!(S.job && S.job.active); }

function refreshDownloadButton() {
  const ready = !S.submitting && !jobIsActive() && buildDownloadRequest();
  $('btn-download').disabled = !ready;
}

// ---------- media type / search ----------

function selectType(type) {
  S.type = type;
  const t = TYPES[type];
  $('search').value = '';
  $('search-label').textContent = t.searchLabel;
  $('search-label').title = t.hint;
  $('pickers').hidden = type === 'movie';
  if (t.parent) {
    $('season-label').textContent = t.parent;
    $('episode-label').textContent = t.child;
  }
  resetResults();
  hideFinishedJob();
}

function resetResults() {
  S.selection++;
  S.results = []; S.item = null; S.parents = []; S.children = [];
  setOptions($('results'), []);
  $('results').disabled = true;
  setOptions($('seasons'), []);
  setOptions($('episodes'), []);
  clearInfo();
  refreshDownloadButton();
}

async function doSearch() {
  const q = $('search').value.trim();
  resetResults();
  hideFinishedJob();
  if (!q) { setOptions($('results'), [{ label: 'Enter something to search for', value: '' }]); return; }
  const selection = S.selection;
  setOptions($('results'), [{ label: 'Searching ...', value: '' }]);
  try {
    const data = await api(`/search?type=${encodeURIComponent(S.type)}&q=${encodeURIComponent(q)}`);
    if (selection !== S.selection) return;
    S.results = data.items;
    if (!S.results.length) {
      setOptions($('results'), [{ label: 'No results found!', value: '' }]);
      return;
    }
    const opts = S.results.map((r, i) => ({ label: r.year ? `${r.title} (${r.year})` : r.title, value: String(i) }));
    const head = { label: `${S.results.length} ${TYPES[S.type].found} found!`, value: '' };
    // With a single hit, select it straight away.
    setOptions($('results'), S.results.length === 1 ? opts : [head, ...opts]);
    $('results').disabled = false;
    if (S.results.length === 1) onResultChange();
  } catch (e) {
    if (selection !== S.selection) return;
    setOptions($('results'), [{ label: 'Error! Check settings/token/server status?', value: '' }]);
    showBanner(e.message, true);
  }
}

async function onResultChange() {
  hideFinishedJob();
  const selection = ++S.selection;
  const v = $('results').value;
  const item = v === '' ? null : S.results[Number(v)];
  S.item = item;
  S.parents = []; S.children = [];
  setOptions($('seasons'), []);
  setOptions($('episodes'), []);
  clearInfo();
  refreshDownloadButton();
  if (!item) return;
  showInfo(describe(item));
  const thumb = $('thumb');
  thumb.src = item.has_thumb ? `/api/thumb?id=${encodeURIComponent(item.id)}` : '/img/loading.png';
  thumb.hidden = false;
  refreshDownloadButton();

  if (S.type === 'movie') return;
  try {
    const data = await api(`/children?id=${encodeURIComponent(item.id)}`);
    if (selection !== S.selection) return;
    S.parents = data.items;
    const opts = S.parents.map((p, i) => ({ label: p.title, value: String(i) }));
    if (S.parents.length >= 2) {
      opts.unshift({ label: S.type === 'show' ? 'All Seasons' : 'All Albums', value: 'all' });
    }
    setOptions($('seasons'), opts, S.parents.length >= 2 ? 1 : 0);
    await onParentChange();
  } catch (e) {
    if (selection === S.selection) showBanner(e.message, true);
  }
}

async function onParentChange() {
  const selection = ++S.selection;
  hideFinishedJob();
  const item = S.item;
  const v = $('seasons').value;
  const isShow = S.type === 'show';
  S.children = [];
  setOptions($('episodes'), []);
  clearInfo();
  refreshDownloadButton();
  if (!item || v === '') return;
  if (v === 'all') {
    setOptions($('episodes'), [{ label: isShow ? 'All Episodes' : 'All Tracks', value: 'all' }]);
    showInfo({
      title: isShow ? 'Download All Episodes from All Seasons' : 'Download All Albums',
      summary: `Notice: This may take a very long time depending on number of ${isShow ? 'seasons/episodes' : 'albums/tracks'}.`,
    });
    $('thumb').hidden = true;
    refreshDownloadButton();
    return;
  }
  const parent = S.parents[Number(v)];
  if (!parent) { setOptions($('episodes'), []); refreshDownloadButton(); return; }
  try {
    const data = await api(`/children?id=${encodeURIComponent(parent.id)}`);
    if (selection !== S.selection) return;
    S.children = data.items;
    const opts = S.children.map((c, i) => ({
      label: isShow ? `${c.index ?? i + 1} - ${c.title}` : c.title,
      value: String(i),
    }));
    let preselect = 0;
    if (S.children.length >= 2) {
      // "All Episodes" / "All Tracks" go first, but the first real item stays the default (like Season).
      opts.unshift({ label: isShow ? 'All Episodes' : 'All Tracks', value: 'all' });
      preselect = 1;
    }
    setOptions($('episodes'), opts, preselect);
    $('thumb').hidden = !item.has_thumb;
    onChildChange();
  } catch (e) {
    if (selection === S.selection) showBanner(e.message, true);
  }
}

function onChildChange() {
  hideFinishedJob();
  const v = $('episodes').value;
  const isShow = S.type === 'show';
  if (v === 'all') {
    const parent = S.parents[Number($('seasons').value)];
    showInfo({
      title: `Download All ${isShow ? 'Episodes' : 'Tracks'} from ${parent ? parent.title : ''}`,
      summary: `Notice: This may take a very long time depending on number of ${isShow ? 'episodes' : 'tracks'}.`,
    });
  } else if (S.children[Number(v)]) {
    showInfo(describe(S.children[Number(v)]));
  }
  refreshDownloadButton();
}

// ---------- downloads ----------

function buildDownloadRequest() {
  if (!S.item || $('results').value === '' || S.results[Number($('results').value)] !== S.item) return null;
  if (S.type === 'movie') return { media_type: 'movie', scope: 'item', id: S.item.id };
  const parentVal = $('seasons').value;
  const childVal = $('episodes').value;
  if (!parentVal || !childVal) return null;
  if (parentVal === 'all' && childVal === 'all' && S.parents.length >= 2) return { media_type: S.type, scope: 'all', id: S.item.id };
  const parent = S.parents[Number(parentVal)];
  if (!parent || !S.children.length) return null;
  if (childVal === 'all' && S.children.length >= 2) return { media_type: S.type, scope: 'season', id: parent.id };
  if (!S.children[Number(childVal)]) return null;
  return { media_type: S.type, scope: 'item', id: S.children[Number(childVal)].id };
}

async function startDownload() {
  const body = buildDownloadRequest();
  if (!body || S.submitting || jobIsActive()) return;
  S.submitting = true;
  S.statusVersion++;
  const dlTitle = $('dl-title');
  $('dl').hidden = false;
  dlTitle.className = 'dl-title';
  dlTitle.textContent = 'Preparing download';
  $('dl-progress').className = 'dl-progress';
  $('dl-progress').textContent = 'Creating missing folders and checking write permissions…';
  $('btn-recover').hidden = $('btn-cancel-recovery').hidden = true;
  $('bar').hidden = $('btn-pause').hidden = $('btn-cancel').hidden = true;
  $('btn-download').disabled = true;
  try {
    await api('/download', { method: 'POST', body });
    S.job = { active: true, state: 'preparing' };
    S.submitting = false;
    startPolling();
  } catch (e) {
    dlTitle.className = 'dl-title bad';
    dlTitle.textContent = e.message;
    $('dl-progress').textContent = '';
  } finally {
    S.submitting = false;
    refreshDownloadButton();
  }
}

function startPolling() {
  if (S.timer) return;
  S.timer = setInterval(pollStatus, 1000);
  return pollStatus();
}

// Do not poll the server while the tab is in the background; catch up as soon as it is shown again.
document.addEventListener('visibilitychange', () => { if (!document.hidden && S.timer) pollStatus(); });

async function pollStatus() {
  if (document.hidden || S.polling || S.submitting) return;
  S.polling = true;
  const version = S.statusVersion;
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 10000);
  try {
    const j = await api('/download/status', { signal: controller.signal });
    if (!j || !j.state) throw new Error('Missing download status');
    if (version !== S.statusVersion) return;
    if (S.failures >= 3) {
      const notice = $('dl-connection');
      notice.className = 'status ok';
      notice.textContent = 'Reconnected to Saverr.';
      S.restoredTimer = setTimeout(() => { notice.hidden = true; }, 3000);
    }
    S.failures = 0;
    S.job = j;
    renderJob(j);
    if (!j.active && S.timer) { clearInterval(S.timer); S.timer = null; }
  } catch (_) {
    if (version === S.statusVersion && ++S.failures === 3) {
      clearTimeout(S.restoredTimer);
      const notice = $('dl-connection');
      notice.className = 'status bad';
      notice.textContent = 'Connection to Saverr lost. Retrying… A download may still be running.';
      notice.hidden = false;
    }
  } finally {
    clearTimeout(timeout);
    S.polling = false;
  }
}

function renderJob(j) {
  const panel = $('dl');
  const title = $('dl-title');
  const prog = $('dl-progress');
  const bar = $('bar');
  const pause = $('btn-pause');
  const cancel = $('btn-cancel');

  $('btn-recover').hidden = $('btn-cancel-recovery').hidden = !j.recovery;
  if (j.recovery) {
    const { title: name, file, size, state } = j.recovery;
    const label = name && name !== file ? name + ' — ' + file : file;
    panel.hidden = false;
    title.className = 'dl-title';
    title.textContent = (state === 'paused' ? 'Paused' : 'Incomplete') + ' download: ' + label;
    prog.className = 'dl-progress';
    const reason = j.message || (state === 'interrupted' ? 'Saverr stopped before this download finished.' :
      state === 'failed' ? 'The last download failed.' : 'This download was paused.');
    prog.textContent = reason + (size ? ' File size: ' + byteSize(size) + '.' : '') +
      ' Resume this download? Cancel deletes the partial file and keeps completed files.';
    bar.hidden = pause.hidden = cancel.hidden = true;
    refreshDownloadButton();
    return;
  }
  if (j.state === 'idle') { panel.hidden = true; refreshDownloadButton(); return; }
  panel.hidden = false;
  title.className = 'dl-title';
  prog.className = 'dl-progress';
  const multi = j.kind !== 'one';
  const skipped = j.skipped ? ` (${j.skipped} already existed)` : '';

  switch (j.state) {
    case 'preparing':
      title.textContent = 'Preparing download';
      prog.textContent = j.message || 'Requesting file details from Plex…';
      bar.hidden = true;
      pause.hidden = true;
      cancel.hidden = false;
      break;
    case 'finalizing':
      title.textContent = j.moving
        ? `Moving to final folder: ${j.current_file}`
        : `Finalizing download: ${j.current_file}`;
      prog.textContent = j.moving ? 'Copying to the destination disk…' : 'Saving remaining data to disk…';
      bar.hidden = false;
      bar.value = j.percent;
      pause.hidden = true;
      cancel.hidden = true;
      break;
    case 'transferring':
    case 'paused': {
      title.textContent = multi
        ? `Completed: ${j.files_done} of ${j.files_total} ${j.unit}${skipped}`
        : `Downloading: ${j.current_file}`;
      if (j.state === 'paused') {
        prog.textContent = 'Download Paused!';
        prog.className = 'dl-progress paused';
      } else if (j.message) {
        prog.textContent = j.message;
      } else {
        const speed = j.speed_bps ? ` at ${byteSize(j.speed_bps)}/s` : '';
        prog.textContent = `${byteSize(j.bytes_done)} of ${byteSize(j.bytes_total)} (${j.percent}%)${speed}${eta(j.eta_secs)}`;
      }
      bar.hidden = false;
      bar.value = j.percent;
      pause.hidden = false;
      pause.textContent = j.state === 'paused' ? 'Resume' : 'Pause';
      cancel.hidden = false;
      break;
    }
    case 'completed': {
      const minutes = Math.floor(j.elapsed_secs / 60);
      const seconds = j.elapsed_secs % 60;
      const t = [minutes && `${minutes} minute${minutes === 1 ? '' : 's'}`,
        (!minutes || seconds) && `${seconds} second${seconds === 1 ? '' : 's'}`].filter(Boolean).join(', ');
      title.className = 'dl-title ok';
      title.textContent = j.message || `Download Completed in ${t}${j.skipped ? skipped : ''}`;
      prog.textContent = '';
      bar.hidden = true; pause.hidden = true; cancel.hidden = true;
      break;
    }
    case 'cancelled':
      title.className = 'dl-title bad';
      title.textContent = 'Download Cancelled!';
      prog.textContent = j.message || '';
      bar.hidden = true; pause.hidden = true; cancel.hidden = true;
      break;
    case 'failed':
      title.className = 'dl-title bad';
      title.textContent = `Download Failed! ${j.message || ''}`.trim();
      prog.textContent = '';
      bar.hidden = true; pause.hidden = true; cancel.hidden = true;
      break;
  }
  refreshDownloadButton();
}

// Like the desktop app, finished/failed messages disappear once you pick something else.
function hideFinishedJob() {
  if (S.job && !S.job.recovery && !S.job.active && S.job.state !== 'idle') {
    $('dl').hidden = true;
    S.job = { active: false, state: 'idle' };
  }
}

async function recoverDownload(action) {
  const pending = S.job?.recovery;
  if (!pending || S.submitting) return;
  if (action === 'cancel' && !confirm('Cancel this download and delete its partial file? Completed files will be kept.')) return;
  S.submitting = true;
  refreshDownloadButton();
  $('btn-recover').disabled = $('btn-cancel-recovery').disabled = true;
  try {
    await api('/download/recover', { method: 'POST', body: { ticket: pending.ticket, action } });
    if (action === 'cancel') {
      S.job = { active: false, state: 'cancelled' };
      renderJob(S.job);
    } else {
      S.job = { active: true, state: 'preparing' };
      renderJob(S.job);
      S.submitting = false;
      startPolling();
    }
  } catch (e) { $('dl-progress').textContent = e.message; }
  finally {
    S.submitting = false;
    $('btn-recover').disabled = $('btn-cancel-recovery').disabled = false;
    refreshDownloadButton();
  }
}

async function togglePause() {
  try {
    await api(S.job && S.job.state === 'paused' ? '/download/resume' : '/download/pause', { method: 'POST' });
    pollStatus();
  } catch (e) { $('dl-progress').textContent = e.message; }
}

async function cancelDownload() {
  if (!confirm('Are you sure you want to cancel the download?\nCompleted files are kept. Saverr will remove the partial file if it matches this transfer.')) return;
  try {
    await api('/download/cancel', { method: 'POST' });
    pollStatus();
  } catch (e) { $('dl-progress').textContent = e.message; }
}

// ---------- settings dialog ----------

function status(el, text, kind) {
  el.textContent = text;
  el.className = 'status' + (kind ? ' ' + kind : '');
}

let savedLocal = false;

function resetLocalAccess() {
  $('opt-local').checked = savedLocal;
  $('local-confirm').hidden = true;
  $('local-password').value = '';
  status($('local-status'), '', '');
}

async function saveLocalAccess() {
  const enabled = $('opt-local').checked;
  const password = $('local-password').value;
  const feedback = $('local-status');
  if (!password) {
    status(feedback, 'Enter your current Saverr password.', 'bad');
    $('local-password').focus();
    return;
  }
  $('opt-local').disabled = $('local-save').disabled = $('local-reset').disabled = true;
  status(feedback, 'Verifying password…', '');
  try {
    const session = await api('/auth/local-access', {
      method: 'POST', body: { local_bypass: enabled, password },
    });
    savedLocal = enabled;
    resetLocalAccess();
    if (!session.local && !session.signed_in) {
      location.reload();
      return;
    }
    $('open-warning').hidden = !session.local;
    $('btn-logout').hidden = session.local || !session.signed_in;
    status(feedback, enabled ? 'Local devices can now skip sign-in.' : 'Sign-in required on all networks.', 'ok');
  } catch (e) {
    status(feedback, e.message, 'bad');
  } finally {
    $('local-password').value = '';
    $('opt-local').disabled = $('local-save').disabled = $('local-reset').disabled = false;
  }
}

async function copyReport() {
  const report = $('timing-report');
  const feedback = $('timing-status');
  report.focus();
  report.select();
  report.setSelectionRange(0, report.value.length);
  // Plain HTTP on a LAN typically lacks the secure-context Clipboard API.
  // Keep the fallback synchronous within the user's click.
  let copied = false;
  if (globalThis.navigator?.clipboard?.writeText) {
    try {
      await navigator.clipboard.writeText(report.value);
      copied = true;
    } catch (_) { /* Try the selected-text command below. */ }
  }
  if (!copied) {
    try { copied = document.execCommand('copy'); } catch (_) { /* Browser blocked copying. */ }
  }
  feedback.textContent = copied ? 'Copied to clipboard.' : 'Browser blocked copying. Use Copy on the selected text.';
}

async function loadSettings() {
  const s = await api('/settings');
  savedLocal = s.local_bypass;
  $('credential-source').textContent = s.credential_source || 'Unknown';
  resetLocalAccess();
  $('opt-local').disabled = false;
  S.configured = s.configured;
  $('current-server').textContent = s.configured ? `${s.name || s.server} (${s.server})` : 'none';
  $('dl-dir').value = s.download_dir;
  for (const t of ['movie', 'show', 'artist']) {
    const el = $('path-' + t);
    el.value = s.paths[t];
    el.placeholder = s.defaults[t];
  }
  // Open the section only when something has been changed from the defaults.
  $('folders').open = ['movie', 'show', 'artist'].some((t) => s.paths[t] !== s.defaults[t]);
  $('opt-ssl').checked = s.ssl;
  $('opt-insecure').checked = s.allow_insecure;
  $('opt-insecure-row').hidden = !s.ssl;
  $('opt-log').checked = s.logging;
  $('opt-resume').checked = !!s.auto_resume;
  $('settings-version').textContent = `Ver. ${s.version}`;
  status($('link-status'), s.has_user_token ? 'Plex account linked' : 'Not linked', s.has_user_token ? 'ok' : '');
  return s;
}

async function openSettings() {
  $('local-access').open = false;
  $('opt-local').disabled = true;
  $('timing').open = false;
  $('timing-status').textContent = '';
  try { await loadSettings(); } catch (e) { status($('test-status'), e.message, 'bad'); }
  if (!$('settings').open) $('settings').showModal();
}

let pinTimer = null;
let linkAttempt = 0;
function stopPinPolling() {
  linkAttempt++;
  clearTimeout(pinTimer);
  pinTimer = null;
  $('link-box').hidden = true;
  $('link-url').removeAttribute('href');
}

async function linkPlex() {
  stopPinPolling();
  const attempt = linkAttempt;
  const st = $('link-status');
  status(st, 'Connecting to Plex…');
  try {
    const pin = await api('/auth/pin', { method: 'POST' });
    if (attempt !== linkAttempt) return;
    if (!pin.auth_url.startsWith('https://app.plex.tv/auth#')) throw new Error('Unexpected link from the server');
    $('link-url').href = pin.auth_url;
    $('link-box').hidden = false;
    status(st, 'Waiting for authorization…');
    const expires = Date.now() + 5 * 60 * 1000;
    async function checkApproval() {
      if (attempt !== linkAttempt) return;
      if (Date.now() >= expires) {
        stopPinPolling();
        status(st, 'Authorization expired. Try again.', 'bad');
        return;
      }
      try {
        const r = await api('/auth/pin/check', { method: 'POST', body: { id: pin.id, code: pin.code } });
        if (attempt !== linkAttempt) return;
        if (!r.linked) {
          pinTimer = setTimeout(checkApproval, 2000);
          return;
        }
        stopPinPolling();
        status(st, r.user ? `Linked as ${r.user}` : 'Plex account linked', 'ok');
      } catch (e) {
        if (attempt !== linkAttempt) return;
        stopPinPolling();
        status(st, e.message, 'bad');
      }
    }
    pinTimer = setTimeout(checkApproval, 2000);
  } catch (e) {
    if (attempt === linkAttempt) status(st, e.message, 'bad');
  }
}

async function saveToken() {
  stopPinPolling();
  const st = $('link-status');
  status(st, 'Checking token ...');
  try {
    const r = await api('/auth/token', { method: 'POST', body: { token: $('token-input').value } });
    $('token-input').value = '';
    status(st, `Linked as ${r.user}`, 'ok');
  } catch (e) { status(st, e.message, 'bad'); }
}

async function listServers() {
  const st = $('server-status');
  status(st, 'Searching ...');
  $('server-picker').hidden = true;
  try {
    const serverList = (await api('/servers')).servers;
    if (!serverList.length) { status(st, 'No Plex servers found! Got token?', 'bad'); return; }
    const opts = [];
    serverList.forEach(srv => srv.connections.forEach(c => {
      const tags = [c.local ? 'local' : 'remote', c.relay ? 'relay' : null, c.protocol === 'https' ? 'https' : null]
        .filter(Boolean).join(', ');
      opts.push({
        label: `${srv.name} - ${c.address}:${c.port} (${tags})`,
        value: JSON.stringify({ id: srv.id, connection: c }),
        sort: (c.relay ? 2 : 0) + (c.local ? 0 : 1),
      });
    }));
    if (!opts.length) { status(st, 'No Plex connections found. Click List Servers to retry.', 'bad'); return; }
    opts.sort((a, b) => a.sort - b.sort);
    setOptions($('server-select'), opts);
    $('server-picker').hidden = false;
    status(st, `${serverList.length} Plex server${serverList.length === 1 ? '' : 's'} found!`, 'ok');
  } catch (e) { status(st, e.message, 'bad'); }
}

async function useServer() {
  const st = $('server-status');
  try {
    const selection = JSON.parse($('server-select').value);
    await api('/servers/select', { method: 'POST', body: selection });
    await loadSettings();
    status(st, 'Server Saved!', 'ok');
  } catch (e) { status(st, 'Error saving! ' + e.message, 'bad'); }
}

async function saveManual() {
  const st = $('server-status');
  try {
    const token = $('manual-token').value.trim();
    if (!token) throw new Error('Enter the server access token.');
    await api('/settings', { method: 'POST', body: { server: $('manual-server').value, server_token: token } });
    $('manual-token').value = '';
    await loadSettings();
    status(st, 'Server Saved!', 'ok');
  } catch (e) { status(st, e.message, 'bad'); }
}

async function saveOption(body) {
  try { await api('/settings', { method: 'POST', body }); } catch (e) { status($('test-status'), e.message, 'bad'); }
}

async function saveFolders() {
  const st = $('folders-status');
  try {
    const s = await api('/settings', {
      method: 'POST',
      body: { movie_path: $('path-movie').value, show_path: $('path-show').value, artist_path: $('path-artist').value },
    });
    for (const t of ['movie', 'show', 'artist']) $('path-' + t).value = s.paths[t]; // show the normalised path
    status(st, 'Folders Saved!', 'ok');
  } catch (e) { status(st, e.message, 'bad'); }
}

async function testConnection() {
  const st = $('test-status');
  status(st, 'Testing ...');
  try {
    const r = await api('/servers/test', { method: 'POST' });
    status(st, `Connected: ${r.server}`, 'ok');
  } catch (e) { status(st, e.message, 'bad'); }
}

async function onSettingsClosed() {
  resetLocalAccess();
  stopPinPolling();
  try {
    const s = await loadSettings();
    resetResults();
    $('search').value = '';
    if (!s.configured) showBanner('Settings are not fully configured.\nPlease click the gear icon before searching.', false);
  } catch (_) { /* ignore */ }
}

// ---------- init ----------

async function startWorkspace() {
  $('opt-local').onchange = () => {
    const dirty = $('opt-local').checked !== savedLocal;
    $('local-confirm').hidden = !dirty;
    $('local-password').value = '';
    status($('local-status'), '', '');
    if (dirty) $('local-password').focus();
  };
  $('local-password').onkeydown = (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      if (!$('local-save').disabled) saveLocalAccess();
    }
  };
  $('local-save').onclick = saveLocalAccess;
  $('local-reset').onclick = resetLocalAccess;
  document.querySelectorAll('input[name="type"]').forEach((r) =>
    r.addEventListener('change', () => r.checked && selectType(r.value)));
  $('btn-search').addEventListener('click', doSearch);
  $('search').addEventListener('keyup', (e) => { if (e.key === 'Enter') doSearch(); });
  $('results').addEventListener('change', onResultChange);
  $('seasons').addEventListener('change', onParentChange);
  $('episodes').addEventListener('change', onChildChange);
  $('btn-download').addEventListener('click', startDownload);
  $('btn-pause').addEventListener('click', togglePause);
  $('btn-cancel').addEventListener('click', cancelDownload);
  $('btn-recover').addEventListener('click', () => recoverDownload('resume'));
  $('btn-cancel-recovery').addEventListener('click', () => recoverDownload('cancel'));
  $('thumb').addEventListener('error', () => { $('thumb').src = '/img/loading.png'; });

  $('btn-settings').addEventListener('click', openSettings);
  $('btn-link').addEventListener('click', linkPlex);
  $('btn-token').addEventListener('click', saveToken);
  $('btn-servers').addEventListener('click', listServers);
  $('btn-server-use').addEventListener('click', useServer);
  $('btn-manual').addEventListener('click', saveManual);
  $('btn-test').addEventListener('click', testConnection);
  $('btn-folders').addEventListener('click', saveFolders);
  $('opt-ssl').addEventListener('change', (e) => {
    $('opt-insecure-row').hidden = !e.target.checked;
    saveOption({ ssl: e.target.checked });
  });
  $('opt-insecure').addEventListener('change', (e) => saveOption({ allow_insecure: e.target.checked }));
  $('opt-log').addEventListener('change', (e) => saveOption({ logging: e.target.checked }));
  $('opt-resume').addEventListener('change', async (e) => {
    const box = e.target;
    box.disabled = true;
    try { await api('/settings', { method: 'POST', body: { auto_resume: box.checked } }); }
    catch (error) { box.checked = !box.checked; status($('test-status'), error.message, 'bad'); }
    finally { box.disabled = false; }
  });
  $('settings').addEventListener('close', onSettingsClosed);

  try {
    const s = await api('/status');
    if (!s.configured) {
      showBanner(s.message, false);
      await openSettings();
    }
  } catch (e) { showBanner(e.message, true); }

  // Pick up a download that is already running (for example after a page refresh).
  await startPolling();
}

async function init() {
  const error = $('access-error');
  $('access-retry').onclick = () => location.reload();
  let session;
  try {
    session = await api('/auth/session');
  } catch (e) {
    $('access-title').textContent = 'Cannot connect to Saverr';
    error.textContent = e.message;
    $('access-retry').hidden = false;
    return;
  }
  if (session.signed_in || session.local) {
    $('access').hidden = true;
    $('workspace').hidden = false;
    $('open-warning').hidden = !session.local;
    $('btn-logout').hidden = session.local || !session.signed_in;
    $('btn-logout').onclick = async () => {
      try {
        await api('/auth/logout', { method: 'POST' });
        location.reload();
      } catch (e) { showBanner(e.message, true); }
    };
    $('timing').ontoggle = async () => {
      $('timing-status').textContent = '';
      if (!$('timing').open) return;
      const report = $('timing-report');
      report.value = 'Loading…';
      $('timing-copy').disabled = true;
      try {
        const metrics = (await api('/download/status')).timing;
        report.value = metrics ? JSON.stringify(metrics, null, 2) : 'No completed file in this job yet.';
        $('timing-copy').disabled = !metrics;
      } catch (e) { report.value = e.message; }
    };
    $('timing-copy').onclick = copyReport;
    return startWorkspace();
  }
  const setup = session.setup;
  $('access-title').textContent = setup ? 'Create your Saverr account' : 'Sign in to Saverr';
  if (setup && !session.can_setup) {
    $('access-note').textContent = 'Open Saverr directly from a device on your local network to finish setup.';
    $('access-retry').hidden = false;
    return;
  }
  $('access-note').textContent = setup
    ? 'Choose a separate password for Saverr with at least 12 characters. You’ll link Plex after setup.'
    : 'Use your Saverr username and password.';
  $('access-form').hidden = false;
  $('setup-fields').hidden = !setup;
  $('access-confirm').disabled = !setup;
  $('access-confirm').required = setup;
  $('access-password').autocomplete = setup ? 'new-password' : 'current-password';
  $('access-submit').textContent = setup ? 'Create account' : 'Sign in';
  $('access-user').focus();
  $('access-form').onsubmit = async (event) => {
    event.preventDefault();
    error.textContent = '';
    const username = $('access-user').value.trim();
    const password = $('access-password').value;
    if (setup && password !== $('access-confirm').value) {
      error.textContent = 'Passwords do not match.';
      $('access-confirm').focus();
      return;
    }
    $('access-submit').disabled = true;
    try {
      const body = { username, password };
      if (setup) body.local_bypass = $('access-local').checked;
      await api(setup ? '/auth/setup' : '/auth/login', { method: 'POST', body });
      location.reload();
    } catch (e) {
      error.textContent = e.message;
      $('access-submit').disabled = false;
    }
  };
}

init();

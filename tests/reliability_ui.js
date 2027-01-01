// Run with node tests/reliability_ui.js. No network or dependencies required.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const elements = {};
function element(id) {
  return elements[id] ??= {
    options: [], value: '', hidden: true,
    classList: { remove() {}, toggle() {} },
    replaceChildren() { this.options = []; this.value = ''; },
    add(option) { this.options.push(option); },
    set selectedIndex(i) { this.value = this.options[i].value; },
  };
}
const pending = [];
let hideRestored;
const ui = {
  document: { getElementById: element, addEventListener() {} },
  Option: class { constructor(text, value) { Object.assign(this, { text, value }); } },
  AbortController, clearTimeout,
  setTimeout(fn, ms) {
    if (ms === 3000) { hideRestored = fn; return; }
    return setTimeout(fn, ms);
  },
  fetch(url, init) {
    return new Promise((resolve, reject) => pending.push({
      url, init, fail: () => reject(new Error('offline')),
      reply: data => resolve({ ok: true, json: async () => data }),
    }));
  },
};
const source = fs.readFileSync(require.resolve('../static/app.js'), 'utf8');
vm.runInNewContext(source.replace(/init\(\);\s*$/, ''), ui);
const item = id => ({ id, title: id });
const items = (...ids) => ({ items: ids.map(item) });
const tick = () => new Promise(resolve => setImmediate(resolve));

(async () => {
  element('search').value = 'old';
  const first = ui.doSearch();
  element('search').value = 'new';
  const second = ui.doSearch();
  pending.pop().reply(items('new'));
  await second;
  pending.pop().reply(items('old'));
  await first;
  assert.equal(ui.buildDownloadRequest().id, 'new');
  const stale = ui.doSearch();
  ui.selectType('artist');
  pending.pop().fail();
  await stale;
  assert.equal(element('media-title').textContent, '');
  assert.equal(ui.buildDownloadRequest(), null);

  for (const type of ['show', 'artist']) {
    ui.selectType(type);
    element('search').value = 'example';
    const search = ui.doSearch();
    pending.shift().reply(items('example'));
    await search;
    pending.shift().reply(items('a', 'b'));
    await tick();
    pending.shift().reply(items('a1', 'a2'));
    await tick();
    element('episodes').value = 'all';
    assert.equal(ui.buildDownloadRequest().scope, 'season');
    element('seasons').value = '1';
    const slow = ui.onParentChange();
    assert.equal(element('episodes').options.length, 0);
    assert.ok(element('btn-download').disabled);
    await ui.startDownload();
    assert.equal(pending.length, 1, 'no request submitted while loading');
    element('seasons').value = '0';
    const older = ui.onParentChange();
    element('seasons').value = '1';
    const latest = ui.onParentChange();
    pending.pop().reply(items('b1'));
    await latest;
    pending.pop().fail();
    pending.pop().reply(items('stale'));
    await Promise.all([slow, older]);
    assert.equal(ui.buildDownloadRequest().id, 'b1');
    assert.equal(element('media-title').textContent, 'b1');
    element('seasons').value = 'all';
    await ui.onParentChange();
    assert.equal(ui.buildDownloadRequest().scope, 'all');
    element('results').value = '';
    await ui.onResultChange();
    assert.ok(element('btn-download').disabled);
  }

  const interrupted = ui.pollStatus();
  pending.shift().reply({ state: 'idle', recovery: { file: 'episode.mkv', ticket: 'test-ticket' } });
  await interrupted;
  assert.match(element('dl-progress').textContent, /Cancel deletes the partial file/);
  ui.confirm = () => false;
  await ui.recoverDownload('cancel');
  assert.equal(pending.length, 0);
  ui.confirm = () => true;
  const cancel = ui.recoverDownload('cancel');
  assert.ok(element('btn-recover').disabled);
  const request = pending.shift();
  assert.equal(request.url, '/api/download/recover');
  assert.deepEqual(JSON.parse(request.init.body), { ticket: 'test-ticket', action: 'cancel' });
  request.reply({ cancelled: true });
  await cancel;
  assert.ok(element('btn-cancel-recovery').hidden);
  assert.equal(element('dl-title').textContent, 'Download Cancelled!');

  for (let count = 1; count <= 3; count++) {
    const poll = ui.pollStatus();
    await ui.pollStatus();
    assert.equal(pending.length, 1, 'status requests never overlap');
    pending.shift().fail();
    await poll;
    assert.equal(element('dl-connection').hidden, count < 3);
  }
  assert.match(element('dl-connection').textContent, /lost/);
  const recovery = ui.pollStatus();
  pending.shift().reply({ state: 'preparing', active: true });
  await recovery;
  assert.match(element('dl-connection').textContent, /Reconnected/);
  hideRestored();
  assert.ok(element('dl-connection').hidden);
  assert.equal(element('dl-title').textContent, 'Preparing download');
  console.log('Search, media selection and connection recovery checks passed');
})().catch(error => { console.error(error); process.exitCode = 1; });

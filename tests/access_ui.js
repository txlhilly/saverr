// Run with node tests/access_ui.js. No running server or external packages needed.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(require.resolve('../static/index.html'), 'utf8');
const source = fs.readFileSync(require.resolve('../static/app.js'), 'utf8');
const submit = { preventDefault() {} };

async function open(session, configured = true) {
  const elements = {};
  for (const [, tag, id] of html.matchAll(/<([^>]*?\bid="([^"]+)"[^>]*)>/g)) {
    elements[id] = { hidden: /\bhidden\b/.test(tag), checked: /\bchecked\b/.test(tag),
      value: '', removeAttribute(key) { delete this[key]; }, focus() {}, addEventListener() {}, select() { this.selected = true; },
      classList: { remove() {}, toggle() {} }, replaceChildren() {},
      setSelectionRange(start, end) { this.range = [start, end]; } };
  }
  const requests = [];
  elements.settings.showModal = function () {
    assert.ok(!this.open);
    this.open = true;
  };
  let reloads = 0;
  const document = { querySelectorAll: () => [], addEventListener() {}, getElementById: id => elements[id] };
  const context = {
    document, AbortController, setTimeout, clearTimeout, setInterval, clearInterval, location: { reload() { reloads++; } },
    fetch: async (url, init) => {
      requests.push({ url, ...init });
      const payload = {
        '/api/auth/session': session,
        '/api/auth/local-access': { signed_in: session.signed_in, local: init.body && JSON.parse(init.body).local_bypass },
        '/api/status': { configured, message: 'Connect to Plex' },
        '/api/settings': { configured, paths: {}, defaults: {}, version: 'test' },
        '/api/download/status': { state: 'idle', timing: { sync_ms: 500 } },
      }[url];
      const denied = init.body && JSON.parse(init.body).password === 'wrong';
      const failure = url === '/api/auth/local-access' ? 403 : 401;
      return { ok: !denied, status: denied ? failure : 200, json: async () => denied ? {error:'Incorrect password'} : payload || {} };
    },
  };
  await vm.runInNewContext(source, context);
  return { elements, requests, context, reloads: () => reloads };
}

(async () => {
  const setup = await open({ setup: true, can_setup: true });
  const el = setup.elements;
  assert.ok(el.workspace.hidden && !el['setup-fields'].hidden && !el['access-local'].checked);
  assert.equal(setup.requests.length, 1);
  el['access-user'].value = 'owner';
  el['access-password'].value = 'example phrase';
  await el['access-form'].onsubmit(submit);
  assert.equal(setup.requests.length, 1);
  el['access-confirm'].value = 'example phrase';
  el['access-local'].checked = true;
  await el['access-form'].onsubmit(submit);
  const post = setup.requests.at(-1);
  assert.equal(post.url, '/api/auth/setup');
  assert.equal(post.method, 'POST');
  assert.equal(post.headers['X-Saverr-Request'], '1');
  assert.equal(JSON.parse(post.body).local_bypass, true);
  assert.equal(setup.reloads(), 1);
  const remote = await open({ setup: true, can_setup: false });
  assert.ok(remote.elements['access-form'].hidden && remote.elements.workspace.hidden);
  const signIn = await open({ setup: false });
  assert.ok(signIn.elements['setup-fields'].hidden);
  signIn.elements['access-user'].value = 'owner';
  signIn.elements['access-password'].value = 'wrong';
  await signIn.elements['access-form'].onsubmit(submit);
  assert.equal(signIn.reloads(), 0);
  assert.equal(signIn.elements['access-error'].textContent, 'Incorrect password');
  signIn.elements['access-password'].value = 'example phrase';
  await signIn.elements['access-form'].onsubmit(submit);
  assert.equal(signIn.requests.at(-1).url, '/api/auth/login');
  assert.equal(signIn.reloads(), 1);
  for (const session of [{ signed_in: true }, { local: true }]) {
    const first = await open(session, false);
    assert.equal(first.elements.settings.open, true);
    assert.equal(first.elements['current-server'].textContent, 'none');
    first.elements.settings.open = false;
    await first.context.onSettingsClosed();
    assert.equal(first.elements.settings.open, false, 'dismissing setup must leave it closed');
  }
  const signed = await open({ signed_in: true, local: false });
  assert.ok(!signed.elements.settings.open, 'configured installations open on search');
  assert.ok(!signed.elements.workspace.hidden && !signed.elements['btn-logout'].hidden);
  signed.elements.timing.open = true;
  await signed.elements.timing.ontoggle();
  assert.equal(JSON.parse(signed.elements['timing-report'].value).sync_ms, 500);
  const report = signed.elements['timing-report'];
  const copy = signed.elements['timing-copy'].onclick;
  let contents = '';
  signed.context.document.execCommand = command => {
    if (command !== 'copy' || !report.selected) return false;
    contents = report.value.slice(...report.range);
    return true;
  };
  await copy();
  assert.equal(contents, report.value);
  assert.equal(signed.elements['timing-status'].textContent, 'Copied to clipboard.');
  contents = '';
  signed.context.navigator = { clipboard: { writeText: async text => { contents = text; } } };
  signed.context.document.execCommand = () => false;
  await copy();
  assert.equal(contents, report.value);
  signed.context.navigator.clipboard.writeText = async () => { throw new Error('blocked'); };
  await copy();
  assert.match(signed.elements['timing-status'].textContent, /blocked/);
  const fields = signed.elements;
  fields['opt-local'].checked = true;
  fields['opt-local'].onchange();
  assert.equal(fields['local-confirm'].hidden, false);
  fields['local-password'].value = 'wrong';
  await fields['local-save'].onclick();
  assert.equal(signed.reloads(), 0);
  assert.equal(fields['local-password'].value, '');
  assert.equal(fields['local-status'].textContent, 'Incorrect password');
  fields['local-password'].value = 'example phrase';
  await fields['local-save'].onclick();
  assert.equal(signed.requests.at(-1).url, '/api/auth/local-access');
  assert.ok(fields['local-confirm'].hidden && !fields['open-warning'].hidden);
  fields['opt-local'].checked = false;
  fields['opt-local'].onchange();
  fields['local-reset'].onclick();
  assert.ok(fields['opt-local'].checked);
  await signed.elements['btn-logout'].onclick();
  assert.equal(signed.requests.at(-1).url, '/api/auth/logout');
  const local = await open({ local: true });
  assert.ok(!local.elements.workspace.hidden && !local.elements['open-warning'].hidden);
  local.elements['local-password'].value = 'example phrase';
  local.elements['opt-local'].checked = false;
  await local.elements['local-save'].onclick();
  assert.equal(local.reloads(), 1);
  const { context, elements } = await open({ local: true });
  // Sorting local connections first must keep the selected server and endpoint together.
  const distant = { protocol: 'https', host: 'distant.plex.direct:443', address: '192.0.2.1', port: 443, local: false, relay: false };
  const nearby = { protocol: 'http', host: '127.0.0.1:32400', address: '127.0.0.1', port: 32400, local: true, relay: false };
  const servers = [
    { name: 'Plex', id: 'first', connections: [distant] },
    { name: 'Plex', id: 'second', connections: [distant, nearby] },
  ];
  const options = [];
  context.Option = function (label, value) { this.label = label; this.value = value; };
  elements['server-select'].add = option => options.push(option);
  let selection;
  context.fetch = async (url, init) => {
    if (url === '/api/servers') return { ok: true, json: async () => ({ servers }) };
    assert.equal(url, '/api/servers/select');
    selection = JSON.parse(init.body);
    return { ok: false, status: 409, json: async () => ({ error: 'Click List Servers again.' }) };
  };
  await context.listServers();
  assert.match(options[0].label, /127\.0\.0\.1:32400/);
  elements['server-select'].value = options[0].value;
  await context.useServer();
  assert.deepEqual(selection, { id: 'second', connection: nearby });
  assert.match(elements['server-status'].textContent, /List Servers/);
  assert.ok(!html.includes('id="link-code"'));
  const pin = { id: 5, code: 'TEST-PIN', auth_url: 'https://app.plex.tv/auth#?code=TEST-PIN' };
  let poll;
  context.setTimeout = fn => { poll = fn; return 1; };
  context.clearTimeout = () => { poll = null; };
  let approved = false;
  context.fetch = async (url, init) => {
    assert.equal(init.method, 'POST');
    if (url === '/api/auth/pin') return { ok: true, json: async () => pin };
    assert.equal(url, '/api/auth/pin/check');
    assert.deepEqual(JSON.parse(init.body), { id: pin.id, code: pin.code });
    return { ok: true, json: async () => ({ linked: approved, user: 'tester' }) };
  };
  await context.linkPlex();
  assert.equal(elements['link-url'].href, pin.auth_url);
  assert.equal(elements['link-status'].textContent, 'Waiting for authorization…');
  assert.ok(!elements['link-box'].hidden);
  assert.ok(!Object.values(elements).some(el => el.textContent?.includes(pin.code)));
  await poll();
  assert.ok(!elements['link-box'].hidden);
  approved = true;
  await poll();
  assert.equal(elements['link-status'].textContent, 'Linked as tester');
  assert.ok(elements['link-box'].hidden && !elements['link-url'].href && !poll);
  await context.linkPlex();
  context.stopPinPolling();
  assert.ok(elements['link-box'].hidden && !elements['link-url'].href && !poll);
  console.log('Saverr access, Plex linking and diagnostic UI checks passed');
})().catch(error => { console.error(error); process.exitCode = 1; });

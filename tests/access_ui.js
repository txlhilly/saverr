// Run with node tests/access_ui.js. No running server or external packages needed.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const html = fs.readFileSync(require.resolve('../static/index.html'), 'utf8');
const source = fs.readFileSync(require.resolve('../static/app.js'), 'utf8');
const submit = { preventDefault() {} };

async function open(session) {
  const elements = {};
  for (const [, tag, id] of html.matchAll(/<([^>]*?\bid="([^"]+)"[^>]*)>/g)) {
    elements[id] = { hidden: /\bhidden\b/.test(tag), checked: /\bchecked\b/.test(tag),
      value: '', focus() {}, addEventListener() {} };
  }
  const requests = [];
  let reloads = 0;
  const document = { querySelectorAll: () => [], addEventListener() {}, getElementById: id => elements[id] };
  const context = {
    document, location: { reload() { reloads++; } },
    fetch: async (url, init) => {
      requests.push({ url, ...init });
      const payload = {
        '/api/auth/session': session,
        '/api/status': { configured: true },
        '/api/download/status': { state: 'idle', timing: { sync_ms: 500 } },
      }[url];
      const denied = init.body && JSON.parse(init.body).password === 'wrong';
      return { ok: !denied, status: denied ? 401 : 200, json: async () => denied ? {error:'Incorrect password'} : payload || {} };
    },
  };
  await vm.runInNewContext(source, context);
  return { elements, requests, reloads: () => reloads };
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
  const signed = await open({ signed_in: true, local: false });
  assert.ok(!signed.elements.workspace.hidden && !signed.elements['btn-logout'].hidden);
  signed.elements.timing.open = true;
  await signed.elements.timing.ontoggle();
  assert.equal(JSON.parse(signed.elements['timing-report'].value).sync_ms, 500);
  await signed.elements['btn-logout'].onclick();
  assert.equal(signed.requests.at(-1).url, '/api/auth/logout');
  const local = await open({ local: true });
  assert.ok(!local.elements.workspace.hidden && !local.elements['open-warning'].hidden);
  console.log('Saverr access and diagnostic UI checks passed');
})().catch(error => { console.error(error); process.exitCode = 1; });

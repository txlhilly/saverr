// Run with node tests/finalizing_ui.js. No Plex, DOM package or server required.
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const elements = {};
const document = {
  addEventListener() {},
  getElementById(id) { return elements[id] ??= {}; },
};
const context = { document };
const source = fs.readFileSync(require.resolve('../static/app.js'), 'utf8');
vm.runInNewContext(source.replace(/init\(\);\s*$/, ''), context);
const job = {
  current_file: 'movie.mkv', kind: 'one', state: 'transferring',
  bytes_done: 1000, bytes_total: 1000, percent: 100, speed_bps: 1234,
};
context.renderJob({ ...job, state: 'preparing', message: 'Checking available disk space…' });
assert.equal(elements['dl-progress'].textContent, 'Checking available disk space…');
assert.ok(elements.bar.hidden && elements['btn-pause'].hidden);
context.renderJob({ ...job, message: 'Waiting for Plex…' });
assert.equal(elements['dl-progress'].textContent, 'Waiting for Plex…');
context.renderJob(job);
assert.match(elements['dl-progress'].textContent, /\/s/);
job.state = 'finalizing';
context.renderJob(job);
assert.match(elements['dl-title'].textContent, /Finalizing download: movie/);
assert.doesNotMatch(elements['dl-progress'].textContent, /\/s|remaining time/);
assert.ok(elements['btn-pause'].hidden && elements['btn-cancel'].hidden);
assert.equal(elements.bar.value, 100);
context.renderJob({ ...job, moving: true });
assert.match(elements['dl-title'].textContent, /Moving to final folder/);
context.renderJob({ ...job, state: 'transferring', kind: 'season' });
assert.ok(!elements['btn-pause'].hidden && !elements['btn-cancel'].hidden);
context.renderJob({ ...job, state: 'completed', elapsed_secs: 252 });
assert.match(elements['dl-title'].textContent, /4 minutes, 12 seconds/);
context.renderJob({ state: 'idle', recovery: {
  title: 'Example', file: 'episode.mkv', state: 'interrupted', size: 1000,
} });
assert.match(elements['dl-title'].textContent, /Incomplete download: Example — episode.mkv/);
assert.match(elements['dl-progress'].textContent, /Resume this download/);
assert.ok(!elements['btn-recover'].hidden && !elements['btn-cancel-recovery'].hidden);
context.renderJob(job);
assert.ok(elements['btn-recover'].hidden && elements['btn-cancel-recovery'].hidden);
context.renderJob({ state: 'cancelled', message: 'Could not verify the partial download.' });
assert.match(elements['dl-progress'].textContent, /Could not verify/);
context.renderJob({ state: 'cancelled' });
assert.equal(elements['dl-progress'].textContent, '');
console.log('Finalization and recovery UI checks passed');

import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { before, test } from 'node:test';
import { compileModule, parse } from 'svelte/compiler';
import ts from 'typescript';
import { createTestServer } from './test-server.mjs';

globalThis.location = new URL('http://localhost/');
globalThis.window = new EventTarget();

let render, controlModule, tracesModule;
before(async () => {
  const server = await createTestServer();
  ({ render } = await server.ssrLoadModule('svelte/server'));
  controlModule = await server.ssrLoadModule('/src/components/overview/PrivacyCurtainControl.svelte');
  tracesModule = await server.ssrLoadModule('/src/components/overview/TelemetrySparklines.svelte');
});

const source = path => readFileSync(new URL('./src/' + path + '.svelte', import.meta.url), 'utf8');

// Exercise the actual lifecycle callbacks with a fake clock and document.
// SSR alone skips onMount and effects.
function instanceCallback(path, name, contains, bindings) {
  const text = source(path);
  const statement = parse(text, { modern: true }).instance.content.body.find(node =>
    node.type === 'ExpressionStatement' && node.expression.callee?.name === name &&
    text.slice(node.start, node.end).includes(contains));
  assert.ok(statement, name + ' containing ' + contains);
  const callback = statement.expression.arguments[0];
  const js = ts.transpileModule('const callback = ' + text.slice(callback.start, callback.end), {
    compilerOptions: { target: ts.ScriptTarget.ES2022 },
  }).outputText;
  return Function(...Object.keys(bindings), js + '\nreturn callback();')(...Object.values(bindings));
}

for (const work of [true, false]) {
  test((work ? 'Workstations while ready' : 'MCP status') + ' polls only while visible and resumes immediately', async () => {
    const document = Object.assign(new EventTarget(), { hidden: false });
    const timers = new Set();
    let calls = 0;
    const poll = async () => { calls++; };
    const register = cb => { timers.add(cb); return cb; };
    const stop = instanceCallback(
      work ? 'pages/Workstations' : 'components/settings/McpSetupCard',
      work ? '$effect' : 'onMount', 'visibilitychange', {
        document, setTimeout: register, clearTimeout: id => timers.delete(id),
        poll: task => {
          task();
          register(task);
          return () => timers.delete(task);
        },
        status: { setup_state: 'ready' }, isTransitionalSetupState: () => false,
        marked: task => task(), load: poll, pollTick: 0, unmounted: false, stale: false,
        mutating: false, refreshing: false, pollTimer: undefined, pollErrorCount: 0,
        transitionalPollDelayMs: () => 1500, initialAgent: undefined, alive: true,
        busy: null, refreshStatus: poll,
      });
    assert.equal(timers.size, 1);
    const before = calls;
    const [tick] = timers;
    tick();
    await Promise.resolve();
    assert.equal(calls, before + 1);
    document.hidden = true;
    document.dispatchEvent(new Event('visibilitychange'));
    assert.equal(timers.size, 0);
    tick();
    assert.equal(calls, before + 1);
    document.hidden = false;
    document.dispatchEvent(new Event('visibilitychange'));
    assert.equal(calls, before + 2);
    stop();
    document.dispatchEvent(new Event('visibilitychange'));
    assert.equal(timers.size, 0);
    assert.equal(calls, before + 2);
  });
}

test('failed curtain coverage stays unselected and the same mode can be retried', async () => {
  const path = 'components/overview/PrivacyCurtainControl';
  const { default: Control, confirmedMode } = controlModule;
  const text = source(path);
  const method = parse(text, { modern: true }).instance.content.body.find(n => n.id?.name === 'setMode');
  const js = ts.transpileModule(text.slice(method.start, method.end), {
    compilerOptions: { target: ts.ScriptTarget.ES2022 },
  }).outputText;
  for (const mode of ['blank', 'poster']) {
    for (const [active, monitors_covered] of [[false, 1], [true, 0], [false, 0]]) {
      const curtain = { mode, active, monitors_covered, can_toggle: true };
      const html = render(Control, { props: { curtain } }).body;
      assert.doesNotMatch(html, /aria-pressed="true"|disabled/);
      const alerts = [];
      let attempts = 0;
      const api = { privacyCurtain: { setMode: async () => { attempts++; return curtain; } } };
      const setMode = Function('shown', 'confirmedMode', 'api', 'notify',
        'let busy = null, override, onchange, selected = confirmedMode(shown);\n' + js + '\nreturn setMode;'
      )(curtain, confirmedMode, api, (...args) => alerts.push(args));
      await setMode(mode);
      await setMode(mode);
      assert.equal(attempts, 2);
      assert.match(alerts[0][0], /failed/i);
      assert.equal(alerts[0][1], 'danger');
    }
    assert.equal(confirmedMode({ mode, active: true, monitors_covered: 1 }), mode);
  }
  assert.equal(confirmedMode({ mode: 'off', active: false }), 'off');
  assert.equal(confirmedMode({ mode: 'off', active: true }), null);
});

test('one stationary inspection follows new values and sample age as history advances', async () => {
  const path = 'components/overview/TelemetrySparklines';
  const { inspectedSample } = tracesModule;
  // Compile the actual readout expressions as client-side derived state.
  // Change only the history after the initial pointer selection.
  const text = source(path);
  const probe = text.match(/\{@const probe = (.*)\}/)[1];
  const value = text.match(/<strong class="num">\{(.*)\}<\/strong>/)[1];
  const age = text.match(/<span class="probe-ago num">\{(.*)\}<\/span>/)[1];
  const format = parse(text, { modern: true }).instance.content.body.find(n => n.id?.name === 'formatSample');
  const js = ts.transpileModule(text.slice(format.start, format.end), {
    compilerOptions: { target: ts.ScriptTarget.ES2022 },
  }).outputText;
  const compiled = compileModule(`
    ${js}
    export function inspect(inspectedSample) {
      const trace = $state({ id: 'fps', values: [10, 20, 30], now: '30' });
      const inspected = $state({ fps: 1 });
      const probe = $derived(${probe});
      const figure = $derived(${value});
      const elapsed = $derived(probe ? (${age}) : null);
      return {
        advance(values) { trace.values = values; },
        read() { return [figure, elapsed]; },
      };
    }
  `, { filename: 'inspection.svelte.js', generate: 'client' });
  const url = new URL('./node_modules/svelte/src/internal/client/index.js', import.meta.url).href;
  const code = compiled.js.code.replaceAll("'svelte/internal/client'", JSON.stringify(url));
  const { inspect } = await import('data:text/javascript;base64,' + Buffer.from(code).toString('base64'));
  const cursor = inspect(inspectedSample);
  assert.deepEqual(cursor.read(), ['20', '-1s']);
  cursor.advance([20, 30, 40, 50]);
  assert.deepEqual(cursor.read(), ['30', '-2s']);
  cursor.advance(Array.from({ length: 122 }, (_, i) => i));
  assert.deepEqual(cursor.read(), ['3', '-118s']);
  cursor.advance([]);
  assert.deepEqual(cursor.read(), ['30', null]);
});

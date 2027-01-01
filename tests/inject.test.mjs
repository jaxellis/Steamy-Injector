import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';

const source = readFileSync(new URL('../src/inject.js', import.meta.url), 'utf8');
const popup = 'about:blank?createflags=274&pid=0';
const client = 'https://steamloopback.host/index.html?IN_CLIENT=true';

function inject(href, expected = popup, web = false, origin = new URL(href).origin) {
  const added = [];
  const run = runInNewContext(source, {
    location: new URL(href),
    self: { origin },
    document: {
      head: { append: el => added.push(el) },
      getElementById: () => null,
      createElement: tag => ({ tag }),
    },
  });
  run('test', true, 'https://steamloopback.host/libraryroot.custom.css', web, expected);
  return added.map(el => el.tag);
}

test('Steam popup accepts its creation URL and inherited client document', () => {
  assert.deepEqual(inject(popup), ['link']);
  assert.deepEqual(inject(client), ['link']);
});

test('popup exception excludes other documents, origins and web patches', () => {
  assert.deepEqual(inject('https://steamloopback.host.example/index.html'), []);
  assert.deepEqual(inject('https://steamloopback.host/other.html'), []);
  assert.deepEqual(inject(client, popup, false, 'null'), []);
  assert.deepEqual(inject(client, popup, true), []);
  assert.deepEqual(inject(client, 'https://steamloopback.host/index.html'), []);
  assert.deepEqual(inject(popup, popup, false, 'https://example.org'), []);
});

function page(loading = false) {
  const elements = new Map();
  const listeners = [];
  const appended = [];
  const head = {
    append(el) {
      appended.push(el);
      elements.set(el.id, el);
    },
    dataset: {},
  };
  const document = {
    readyState: loading ? 'loading' : 'complete',
    head: loading ? null : head,
    getElementById: id => elements.get(id),
    createElement: tag => ({
      tagName: tag.toUpperCase(),
      remove() {
        if (elements.get(this.id) === this) elements.delete(this.id);
      },
    }),
  };
  const location = new URL(client);
  const run = runInNewContext(source, {
    document, location, self: { origin: location.origin },
    addEventListener(name, fn, options) {
      assert.equal(name, 'DOMContentLoaded');
      assert.equal(options.once, true);
      listeners.push(fn);
    },
    removeEventListener(name, fn) {
      assert.equal(name, 'DOMContentLoaded');
      const i = listeners.indexOf(fn);
      if (i !== -1) listeners.splice(i, 1);
    },
  });
  return {
    appended, elements, run, location,
    headAvailable() { document.head = head; },
    ready() {
      document.head = head;
      document.readyState = 'interactive';
      for (const fn of listeners.splice(0)) fn();
    },
  };
}

test('startup waits for the head, retries failed assets and leaves loaded assets alone', () => {
  for (const css of [true, false]) {
    const p = page(true);
    const url = 'https://steamloopback.host/libraryroot.custom.' + (css ? 'css' : 'js');
    const apply = () => p.run('asset', css, url, false, client);
    apply();
    assert.equal(p.elements.size, 0);
    p.ready();
    const first = p.elements.get('asset');
    assert.equal(first.tagName, css ? 'LINK' : 'SCRIPT');
    assert.equal(css ? first.href : first.src, url);
    first.onerror();
    assert.equal(p.elements.size, 0);
    apply();
    const second = p.elements.get('asset');
    assert.ok(second && second !== first);
    apply();
    assert.equal(p.elements.get('asset'), second);
  }
});

test('folder CSS and module text are installed once and replaced after edits', () => {
  const p = page();
  for (const css of [true, false]) {
    const id = css ? 'css' : 'js';
    const text = css ? 'body { color: red }' : 'export const text = "</script>";';
    const apply = content => p.run(id, css, null, false, client, content);
    apply(text);
    const first = p.elements.get(id);
    assert.equal(first.tagName, css ? 'STYLE' : 'SCRIPT');
    assert.equal(first.textContent, text);
    if (!css) assert.equal(first.type, 'module');
    apply(text);
    assert.equal(p.elements.get(id), first);
    apply(text + ' /*edited*/');
    assert.notEqual(p.elements.get(id), first);
  }
  assert.equal(p.elements.size, 2);
});

test('a delayed folder module cannot run after navigation', () => {
  const p = page(true);
  p.run('js', false, null, false, client, 'export const example = 1;');
  p.location.href = 'https://example.org/';
  p.ready();
  assert.equal(p.elements.size, 0);
});

test('the latest request wins when the head appears before DOMContentLoaded', () => {
  const p = page(true);
  p.run('js', false, null, false, client, 'old');
  p.headAvailable();
  p.run('js', false, null, false, client, 'new');
  p.ready();
  assert.equal(p.elements.get('js').textContent, 'new');
  assert.equal(p.appended.length, 1);
});

test('an external module is distinct from an empty inline module', () => {
  const p = page();
  p.run('js', false, 'https://steamloopback.host/a.js', false, client);
  p.elements.get('js').textContent = '';
  p.run('js', false, null, false, client, '');
  assert.equal(p.elements.get('js').src, undefined);
});

test('an obsolete page request cannot cancel a pending install on the current page', () => {
  const p = page(true);
  p.run('css', true, null, true, client, 'current');
  p.run('css', true, null, true, 'https://example.org/', 'obsolete');
  p.ready();
  assert.equal(p.elements.get('css').textContent, 'current');
});

test('only the last deferred request per resource runs, for every source pair', () => {
  for (const css of [false, true]) {
    for (const web of [false, true]) {
      for (const first of [undefined, '', 'original']) {
        for (const last of [undefined, '', 'edited']) {
          const p = page(true);
          const url = 'https://steamloopback.host/' + (css ? 'a.css' : 'a.js');
          const apply = text => p.run('asset', css, text === undefined ? url : null, web, client, text);
          apply(first);
          apply(last);
          p.ready();
          apply(last);
          assert.equal(p.appended.length, 1);
          const el = p.elements.get('asset');
          assert.equal(el.textContent, last);
          assert.equal(css ? el.href : el.src, last === undefined ? url : undefined);
        }
      }
    }
  }
});

test('failed inline modules may be retried', () => {
  const p = page();
  const apply = () => p.run('js', false, null, false, client, 'import "./dependency.js"');
  apply();
  const first = p.elements.get('js');
  first.onerror();
  apply();
  assert.ok(p.elements.has('js'));
  assert.notEqual(p.elements.get('js'), first);
});

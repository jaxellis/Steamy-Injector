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
  const head = { append: el => elements.set(el.id, el), dataset: {} };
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
  });
  return {
    elements, run, location,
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

const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { join } = require('node:path');
const { setImmediate: flush } = require('node:timers/promises');
const { test } = require('node:test');
const { Script } = require('node:vm');

const html = readFileSync(join(__dirname, '../web/receiver.html'), 'utf8');
const receiver = new Script(html.match(/<script>([\s\S]*?)<\/script>/)[1]);

class WakeLock extends EventTarget {
  released = false;

  async release() {
    this.released = true;
    this.dispatchEvent(new Event('release'));
  }
}

function openReceiver({ protocol = 'https:', secure = true, request } = {}) {
  const elements = new Map();
  const locks = [];
  const document = new EventTarget();
  document.visibilityState = 'visible';
  document.getElementById = (id) => {
    if (!elements.has(id)) {
      elements.set(id, Object.assign(new EventTarget(), {
        style: {},
        classList: { add() {}, remove() {}, toggle() {} },
        querySelectorAll: () => [],
      }));
    }
    return elements.get(id);
  };

  const audioNode = () => ({ gain: {}, connect() {}, disconnect() {} });
  class AudioContext {
    state = 'running';
    sampleRate = 48000;
    createScriptProcessor = audioNode;
    createMediaStreamSource = audioNode;
    createGain = audioNode;
    async resume() {}
    async suspend() {}
    async close() {}
  }

  receiver.runInNewContext({
    document,
    window: { isSecureContext: secure, AudioContext },
    location: { protocol, search: '', host: 'speaker.test:8766' },
    localStorage: { getItem: () => 'test-device' },
    navigator: {
      mediaDevices: { getUserMedia: async () => ({ getTracks: () => [] }) },
      wakeLock: request === null ? undefined : {
        request: async (type) => {
          assert.equal(type, 'screen');
          const lock = new WakeLock();
          locks.push(lock);
          if (request) await request();
          return lock;
        },
      },
    },
    URLSearchParams,
    WebSocket: class { readyState = 0; },
    setInterval() {},
  });

  return {
    elements,
    locks,
    async click(id) {
      elements.get(id).dispatchEvent(new Event('click'));
      await flush();
    },
    async setVisibility(value) {
      document.visibilityState = value;
      document.dispatchEvent(new Event('visibilitychange'));
      await flush();
    },
  };
}

test('mic alone requests a lock and both modes share it until the last one stops', async () => {
  const page = openReceiver();
  await page.click('micBtn');
  assert.equal(page.locks.length, 1);
  assert.match(page.elements.get('wakeLockHint').textContent, /已开启/);
  await page.click('powerBtn');
  assert.equal(page.locks.length, 1);
  await page.click('powerBtn');
  assert.equal(page.locks[0].released, false);
  await page.click('micBtn');
  assert.equal(page.locks[0].released, true);
  assert.equal(page.elements.get('wakeLockHint').hidden, true);
});

test('remaining playback keeps the lock after closing the mic', async () => {
  const page = openReceiver();
  await page.click('powerBtn');
  await page.click('micBtn');
  await page.click('micBtn');
  assert.equal(page.locks.length, 1);
  assert.equal(page.locks[0].released, false);
});

test('visibility changes reacquire a lock for a mic-only session', async () => {
  const page = openReceiver();
  await page.click('micBtn');
  await page.setVisibility('hidden');
  assert.equal(page.locks[0].released, true);
  await page.setVisibility('visible');
  assert.equal(page.locks.length, 2);
  await page.locks[1].release();
  assert.match(page.elements.get('wakeLockHint').textContent, /已被系统关闭/);
});

test('a request that settles after playback stops releases the lock', async () => {
  const pending = Promise.withResolvers();
  const page = openReceiver({ request: () => pending.promise });
  await page.click('powerBtn');
  await page.click('powerBtn');
  pending.resolve();
  await flush();
  assert.equal(page.locks[0].released, true);
  assert.equal(page.elements.get('wakeLockHint').hidden, true);
});

test('blocked, unsupported and insecure contexts display their status', async () => {
  const blocked = openReceiver({ request: async () => { throw new Error('blocked'); } });
  await blocked.click('powerBtn');
  assert.match(blocked.elements.get('wakeLockHint').textContent, /拒绝/);
  assert.equal(blocked.elements.get('powerTxt').textContent, '运行中');

  const unsupported = openReceiver({ request: null });
  await unsupported.click('powerBtn');
  assert.match(unsupported.elements.get('wakeLockHint').textContent, /不支持/);

  const http = openReceiver({ protocol: 'http:', secure: false });
  await http.click('powerBtn');
  assert.equal(http.locks.length, 0);
  assert.match(http.elements.get('wakeLockHint').textContent, /切换到 HTTPS/);

  const untrusted = openReceiver({ secure: false });
  await untrusted.click('powerBtn');
  assert.equal(untrusted.elements.get('goHttpsBtn').hidden, true);
  assert.match(untrusted.elements.get('wakeLockHint').textContent, /未认可/);
});

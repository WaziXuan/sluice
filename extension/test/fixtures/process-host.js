import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtemp, mkdir, rm } from 'node:fs/promises';
import { createServer } from 'node:http';
import { createConnection } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';

export async function startProcessHost(t, binaries, onFrame, extraRoute) {
  const home = await mkdtemp(join(tmpdir(), 'sluice-worker-'));
  const downloads = join(home, 'downloads');
  const pipe = `sluice-worker-${crypto.randomUUID()}`;
  const env = { ...process.env, SLUICE_HOME: home, SLUICE_PIPE: pipe, SLUICE_NO_AUTOSTART: '1' };
  delete env.SLUICE_NDM_PORT;
  const children = new Map();
  function start(name, args, stdio) {
    const child = spawn(join(binaries, name), args, { env, stdio, windowsHide: true });
    const completion = new Promise((resolve) => child.once('close', resolve));
    children.set(child, completion);
    child.on('error', () => {});
    child.once('close', () => children.delete(child));
    return child;
  }
  const server = createServer((request, response) => {
    if (extraRoute?.(request, response)) return;
    if (request.url !== '/relink.zip') {
      response.writeHead(404).end();
      return;
    }
    response.writeHead(200, { 'Content-Length': 32, 'Content-Type': 'application/zip' });
    response.end(request.method === 'HEAD' ? undefined : Buffer.alloc(32, 7));
  });
  t.after(async () => {
    const active = [...children];
    for (const [child] of active) child.kill();
    await Promise.all(active.map(([, done]) => done));
    server.closeAllConnections();
    if (server.listening) await new Promise((resolve) => server.close(resolve));
    await rm(home, { recursive: true, force: true });
  });
  await mkdir(downloads);
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const origin = `http://127.0.0.1:${server.address().port}`;
  start('sluice.exe', ['--no-tray', '--no-window'], 'ignore');

  async function ipc(frame) {
    const socket = createConnection(`\\\\.\\pipe\\${pipe}`);
    try {
      await once(socket, 'connect');
      socket.setEncoding('utf8');
      socket.setTimeout(3000, () => socket.destroy(new Error('IPC timeout')));
      socket.write(`${JSON.stringify({ seq: 0, cmd: 'hello', version: 1 })}\n`);
      let pending = '';
      for await (const chunk of socket) {
        pending += chunk;
        let newline;
        while ((newline = pending.indexOf('\n')) >= 0) {
          const reply = JSON.parse(pending.slice(0, newline));
          pending = pending.slice(newline + 1);
          if (reply.seq === 0 && reply.reply === 'hello') {
            if (frame.cmd === 'hello') return reply;
            socket.write(`${JSON.stringify({ ...frame, seq: 1 })}\n`);
          }
          if (reply.seq === 1) return reply;
        }
      }
      throw new Error('IPC closed before receipt');
    } finally {
      socket.destroy();
    }
  }
  for (let attempt = 0; ; attempt += 1) {
    try {
      await ipc({ cmd: 'hello' });
      break;
    } catch (error) {
      if (attempt === 80 || error.code !== 'ENOENT') throw error;
      await delay(30);
    }
  }
  const settings = { download_dir: downloads, capture: 'ask', capture_min_bytes: 0 };
  assert.equal((await ipc({ cmd: 'set_settings', settings })).reply, 'ok');
  const { task } = await ipc({ cmd: 'add', task: {
    request: { url: `${origin}/relink.zip`, headers: [['Referer', `${origin}/page`]] },
    paused: true,
  } });
  assert.equal(task.state, 'paused');

  function connectNative() {
    const child = start('sluice-host.exe', ['chrome-extension://lbccoeajhedfilhindjbnkmnjecnhfhl/'], ['pipe', 'pipe', 'ignore']);
    let buffer = Buffer.alloc(0);
    let message;
    let disconnect;
    child.stdin.on('error', () => {});
    child.on('close', () => disconnect?.());
    child.stdout.on('data', (chunk) => {
      buffer = Buffer.concat([buffer, chunk]);
      while (buffer.length >= 4 && buffer.length >= buffer.readUInt32LE() + 4) {
        const end = buffer.readUInt32LE() + 4;
        const reply = JSON.parse(buffer.subarray(4, end).toString('utf8'));
        buffer = buffer.subarray(end);
        message?.(reply);
      }
    });
    return {
      onMessage: { addListener: (listener) => { message = listener; } },
      onDisconnect: { addListener: (listener) => { disconnect = listener; } },
      disconnect: () => child.stdin.end(),
      postMessage(frame) {
        onFrame(frame);
        const payload = Buffer.from(JSON.stringify(frame));
        const header = Buffer.alloc(4);
        header.writeUInt32LE(payload.length);
        child.stdin.write(Buffer.concat([header, payload]));
      },
    };
  }
  return { connectNative, ipc, origin, task };
}

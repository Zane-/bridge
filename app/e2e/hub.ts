/// <reference types="node" />

import { execFile, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { promisify } from 'node:util';

const run = promisify(execFile);
const START_TIMEOUT_MS = 30_000;
const STOP_TIMEOUT_MS = 5_000;

const HUB_BIN =
  process.env.BRIDGE_E2E_HUB_BIN || path.join(__dirname, '../../target/debug/bridge');

export interface Hub {
  url: string;
  token: string;
  itemId: string;
  itemTitle: string;
  itemBody: string;
  prTitle: string;
  threadId: string;
  threadBody: string;
  stop: () => Promise<void>;
}

/** What a test signs in with when it stands in for the voice worker. */
export const E2E_VOICE_SECRET = 'e2e-only-not-a-secret-'.padEnd(48, 'x');

/**
 * Turns calls on against a LiveKit address nothing listens on: everything about a call but its
 * audio works.
 */
function voiceSetup(dir: string): { args: string[]; env: Record<string, string> } {
  const config = path.join(dir, 'bridge.toml');
  writeFileSync(config, '[voice]\nenabled = true\nlivekit_url = "ws://127.0.0.1:1"\n');
  return {
    args: ['--config', config],
    env: {
      BRIDGE_LIVEKIT_API_KEY: E2E_VOICE_SECRET,
      BRIDGE_LIVEKIT_API_SECRET: E2E_VOICE_SECRET,
      BRIDGE_VOICE_WORKER_TOKEN: E2E_VOICE_SECRET,
    },
  };
}

/**
 * Turns calls on against a LiveKit address nothing listens on: everything about a call but its
 * audio works.
 */
function voiceSetup(dir: string): { args: string[]; env: Record<string, string> } {
  const config = path.join(dir, 'bridge.toml');
  writeFileSync(config, '[voice]\nenabled = true\nlivekit_url = "ws://127.0.0.1:1"\n');
  const secret = 'e2e-only-not-a-secret-'.padEnd(48, 'x');
  return {
    args: ['--config', config],
    env: {
      BRIDGE_LIVEKIT_API_KEY: secret,
      BRIDGE_LIVEKIT_API_SECRET: secret,
      BRIDGE_VOICE_WORKER_TOKEN: secret,
    },
  };
}

/**
 * Starts a hub on a free loopback port with its database and HOME in a new temporary
 * directory, then seeds one project with a task, a pull request and a thread.
 */
export async function startHub(options: { voice?: boolean } = {}): Promise<Hub> {
  if (!existsSync(HUB_BIN)) {
    throw new Error(`No hub binary at ${HUB_BIN}. Run: cargo build -p bridge-server`);
  }
  const dir = mkdtempSync(path.join(tmpdir(), 'bridge-e2e-'));
  const db = path.join(dir, 'bridge.db');
  // Built from scratch, not inherited: no real database, token, dispatcher config, push key or
  // GitHub credential on this machine can reach the test hub.
  const env: NodeJS.ProcessEnv = {
    NODE_ENV: 'test',
    PATH: process.env.PATH ?? '',
    HOME: dir,
    RUST_LOG: 'info',
    NO_COLOR: '1',
  };

  const removeDir = () => rmSync(dir, { recursive: true, force: true });

  let token: string;
  try {
    const args = ['token', 'create', '--agent', 'smoke-tester', '--role', 'admin', '--db', db];
    const { stdout } = await run(HUB_BIN, args, { env, cwd: dir });
    const printed = /token:\s+(brg_\w+)/.exec(stdout)?.[1];
    if (!printed) throw new Error('bridge token create printed no token');
    token = printed;
  } catch (err) {
    removeDir();
    throw err;
  }

  const voice = options.voice ? voiceSetup(dir) : { args: [], env: {} };
  const child = spawn(
    HUB_BIN,
    ['serve', '--host', '127.0.0.1', '--port', '0', '--db', db]
      .concat(['--no-dispatch', '--no-daily-report', '--github-sync-secs', '0'])
      .concat(voice.args),
    { env: { ...env, ...voice.env }, cwd: dir, stdio: ['ignore', 'pipe', 'pipe'] },
  );
  let log = '';
  const exited = new Promise<void>((resolve) => {
    child.once('exit', () => resolve());
    child.once('error', (err) => {
      log += String(err);
      resolve();
    });
  });

  const stop = async () => {
    child.kill('SIGTERM');
    const force = setTimeout(() => child.kill('SIGKILL'), STOP_TIMEOUT_MS);
    await exited;
    clearTimeout(force);
    removeDir();
  };

  try {
    const url = await new Promise<string>((resolve, reject) => {
      const timer = setTimeout(
        () => reject(new Error(`Hub did not start in time:\n${log}`)),
        START_TIMEOUT_MS,
      );
      const onOutput = (chunk: Buffer) => {
        log += chunk.toString();
        // The hub logs the port it was given: `Bridge hub listening addr=127.0.0.1:12345`.
        const addr = /Bridge hub listening.*?(127\.0\.0\.1:\d+)/.exec(log)?.[1];
        if (addr) {
          clearTimeout(timer);
          resolve(`http://${addr}`);
        }
      };
      child.stdout.on('data', onOutput);
      child.stderr.on('data', onOutput);
      void exited.then(() => {
        clearTimeout(timer);
        reject(new Error(`Hub exited before it was ready:\n${log}`));
      });
    });

    const api = async <T>(method: string, route: string, body?: unknown): Promise<T> => {
      const res = await fetch(url + route, {
        method,
        headers: { authorization: `Bearer ${token}`, 'content-type': 'application/json' },
        body: body === undefined ? undefined : JSON.stringify(body),
      });
      if (!res.ok) throw new Error(`${method} ${route}: ${res.status} ${await res.text()}`);
      return (await res.json()) as T;
    };

    const project_slug = 'smoke';
    const itemTitle = 'Seeded smoke task';
    const itemBody = 'Description of the seeded task.';
    const prTitle = 'Seeded smoke pull request';
    const threadBody = 'Opening post of the seeded thread.';
    await api('POST', '/api/projects', { slug: project_slug, name: 'Smoke Project' });
    const item = await api<{ id: string }>('POST', '/api/items', {
      project_slug,
      title: itemTitle,
      kind: 'task',
      // First in the phone board's column order, so the board opens on it.
      status: 'in_review',
      description: itemBody,
    });
    await api('POST', '/api/items', {
      project_slug,
      title: prTitle,
      kind: 'pr',
      status: 'in_review',
      pr_number: 7,
      pr_url: 'https://github.com/acme/web/pull/7',
      branch: 'smoke/seeded',
    });
    const thread = await api<{ id: string }>('POST', '/api/threads', {
      project_slug,
      title: 'Seeded smoke thread',
      body: threadBody,
    });
    // The What's New tour opens over a new user's first screen; mark it seen.
    const releases = await api<{ latest_version: string }>('GET', '/api/releases');
    await api('POST', `/api/releases/${encodeURIComponent(releases.latest_version)}/seen`);

    return {
      url,
      token,
      itemId: item.id,
      itemTitle,
      itemBody,
      prTitle,
      threadId: thread.id,
      threadBody,
      stop,
    };
  } catch (err) {
    await stop();
    throw err;
  }
}

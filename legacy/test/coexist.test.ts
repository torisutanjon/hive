import { execFileSync, spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, realpathSync, rmSync, writeFileSync } from 'node:fs';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StreamableHTTPClientTransport } from '@modelcontextprotocol/sdk/client/streamableHttp.js';
import { afterAll, beforeAll, describe, expect, test } from 'vitest';
import { loadConfig } from '../src/config.ts';
import { createHiveServer } from '../src/server.ts';
import { startRust, type RustServer } from './rust-server.ts';

const ROOT = join(import.meta.dirname, '..');
const BIN = process.env.HIVE_RUST_BIN;
const TOKEN = 'c'.repeat(40);
const DEV = { name: 'Ada', email: 'ada@example.com' };
const TOKENS = JSON.stringify({ [TOKEN]: DEV });
const SEED_ID = ['-c', 'user.name=Seed', '-c', 'user.email=seed@x', '-c', 'commit.gpgsign=false'];

const git = (cwd: string, ...args: string[]): string =>
  execFileSync('git', args, { cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();

const savedEnv: Record<string, string | undefined> = {};
beforeAll(() => {
  for (const [k, v] of Object.entries({ GIT_CONFIG_GLOBAL: '/dev/null', GIT_CONFIG_NOSYSTEM: '1' })) {
    savedEnv[k] = process.env[k];
    process.env[k] = v;
  }
});
afterAll(() => {
  for (const [k, v] of Object.entries(savedEnv)) {
    if (v === undefined) Reflect.deleteProperty(process.env, k);
    else process.env[k] = v;
  }
});

/** Calls a tool and parses its JSON text; a tool error throws. */
async function call(c: Client, name: string, args: Record<string, string>): Promise<unknown> {
  const r = (await c.callTool({ name, arguments: args })) as { isError?: boolean; content: { text: string }[] };
  const text = r.content[0]?.text ?? '';
  if (r.isError) throw new Error(`${name}: ${text}`);
  return JSON.parse(text);
}

describe.skipIf(!BIN)('v1 and Rust share one context repo', () => {
  test('rust writes, v1 reads and writes, rust reads v1, v1 CLI still runs', async () => {
    if (!BIN) throw new Error('HIVE_RUST_BIN is unset');
    const tmp = realpathSync(mkdtempSync(join(tmpdir(), 'hive-coexist-')));
    const ctx = join(tmp, 'ctx');
    const app = join(tmp, 'app');
    const home = join(tmp, 'home');
    mkdirSync(ctx);
    mkdirSync(app);
    mkdirSync(home);
    const clients: Client[] = [];
    let rust: RustServer | undefined;
    let v1: ReturnType<typeof createHiveServer> | undefined;
    try {
      git(ctx, 'init', '-q', '-b', 'main');
      writeFileSync(join(ctx, 'project.md'), '---\nticket_key: "HIVE"\n---\n');
      git(ctx, ...SEED_ID, 'add', '-A');
      git(ctx, ...SEED_ID, 'commit', '-qm', 'seed');
      git(app, 'init', '-q', '-b', 'main');

      const env: NodeJS.ProcessEnv = { ...process.env, HOME: home };
      for (const k of Object.keys(env)) if (k.startsWith('HIVE_') || k === 'PORT') Reflect.deleteProperty(env, k);
      rust = await startRust(BIN, app, { ...env, HIVE_CONTEXT_DIR: ctx, HIVE_TOKENS: TOKENS });

      v1 = createHiveServer(loadConfig({ HIVE_CONTEXT_DIR: ctx, HIVE_TOKENS: TOKENS, PORT: '4000' }));
      await new Promise<void>((r) => v1?.listen(0, '127.0.0.1', r));
      const v1Url = `http://127.0.0.1:${(v1.address() as AddressInfo).port}`;

      const connect = async (url: string): Promise<Client> => {
        const c = new Client({ name: 'coexist', version: '0.0.0' });
        await c.connect(new StreamableHTTPClientTransport(new URL('/mcp', url), { requestInit: { headers: { Authorization: `Bearer ${TOKEN}` } } }));
        clients.push(c);
        return c;
      };
      const cRust = await connect(rust.url);
      const cV1 = await connect(v1Url);

      const wR = (await call(cRust, 'hive_write', { path: 'notes/r.md', content: 'R\n', message: 'rust write' })) as { version: string };
      expect(await call(cV1, 'hive_read', { path: 'notes/r.md' })).toEqual({ content: 'R\n', version: wR.version });

      const wV = (await call(cV1, 'hive_write', { path: 'notes/v.md', content: 'V\n', message: 'v1 write' })) as { version: string };
      expect(await call(cRust, 'hive_read', { path: 'notes/v.md' })).toEqual({ content: 'V\n', version: wV.version });

      expect(git(ctx, 'log', '--format=%s').split('\n')).toEqual(['v1 write', 'rust write', 'seed']);

      const cli = spawnSync(process.execPath, [join(ROOT, 'src/cli.ts'), '--help'], { cwd: ROOT, encoding: 'utf8', env });
      expect(cli.status).toBe(0);
    } finally {
      for (const c of clients) await c.close();
      await rust?.close();
      await new Promise<void>((r) => (v1 ? v1.close(() => r()) : r()));
      rmSync(tmp, { recursive: true, force: true });
    }
  }, 30_000);
});

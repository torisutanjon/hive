import { execFileSync, spawnSync } from 'node:child_process';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, statSync, symlinkSync, writeFileSync } from 'node:fs';
import { request, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StreamableHTTPClientTransport } from '@modelcontextprotocol/sdk/client/streamableHttp.js';
import { afterAll, beforeAll, describe, expect, test } from 'vitest';
import { loadConfig } from '../src/config.ts';
import { createHiveServer } from '../src/server.ts';
import { startRust, type RustServer } from './rust-server.ts';

// Language-neutral JSON contract cases (see migration/fixtures/README.md) replayed against v1 over real HTTP and real child processes.

type Json = null | boolean | number | string | Json[] | { [k: string]: Json };
type Step = { kind: string; [k: string]: Json | undefined };
type Case = {
  id: string;
  area: string;
  contract: string;
  pinned_sha: string;
  requires?: string[];
  setup: { context: 'none' | 'local' | 'basic' | 'empty_origin'; files: Record<string, string | null>; symlinks?: Record<string, string>; env: Record<string, string> };
  steps: Step[];
  expect: {
    result?: Json;
    error?: { code: string; message?: string; message_match?: string };
    exit?: number;
    stdout_match?: string;
    stderr_match?: string;
    stdout_not_match?: string;
    files?: Record<string, string | null | { contains?: string[]; not_contains?: string[] }>;
    git?: { commits_added?: number; origin_commits_added?: number; author?: string; committer?: string; message?: string; log?: string[] };
  };
  expect_v2?: Case['expect'];
  normalize: string[];
};
type Outcome = { result?: Json; error?: { code: string; message: string }; exit?: number; stdout?: string; stderr?: string };

const ROOT = join(import.meta.dirname, '..');
const REPO = join(ROOT, '..');
const TOKENS = { ada: 'a'.repeat(40), bob: 'b'.repeat(40) } as const;
const DEV = { ada: { name: 'Ada', email: 'ada@example.com' }, bob: { name: 'Bob', email: 'bob@example.com' } };
const SSH_URL = 'git@github.com:acme/ctx.git';
const SEED_ID = ['-c', 'user.name=Seed', '-c', 'user.email=seed@x', '-c', 'commit.gpgsign=false'];
const BASE_FILES: Record<string, string> = { 'project.md': '---\nticket_key: "HIVE"\n---\n', 'notes/a.md': 'Hello World\n' };
// Set to a `hive` binary to replay the MCP, git and server-start cases against the Rust server.
const RUST_BIN = process.env.HIVE_RUST_BIN;
const RUST_CLI = new Set(['CFG-ENV-001', 'CFG-TOKENS-001', 'CFG-TICKETKEY-001', 'RUN-ORIGIN-001']);

const walk = (dir: string): string[] =>
  (existsSync(dir) ? readdirSync(dir) : []).flatMap((n) => {
    const p = join(dir, n);
    return statSync(p).isDirectory() ? walk(p) : [p];
  });
const cases = (): Case[] =>
  walk(join(REPO, 'migration/fixtures'))
    .filter((p) => p.endsWith('.json'))
    .sort()
    .map((p) => ({ p, c: JSON.parse(readFileSync(p, 'utf8')) as Case }))
    .filter(({ p, c }) => !RUST_BIN || p.includes('/mcp/') || p.includes('/git/') || p.includes('/provider/') || RUST_CLI.has(c.id))
    .map(({ c }) => c);

const git = (cwd: string, ...args: string[]): string =>
  execFileSync('git', args, { cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
const put = (file: string, content: string): void => {
  mkdirSync(dirname(file), { recursive: true });
  writeFileSync(file, content);
};
const hasScript = spawnSync('script', ['--version']).error === undefined;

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

class World {
  readonly tmp = realpathSync(mkdtempSync(join(tmpdir(), 'hive-contract-')));
  readonly home = join(this.tmp, 'home');
  readonly project = join(this.tmp, 'project');
  readonly bin = join(this.tmp, 'bin');
  readonly origin = join(this.tmp, 'origin.git');
  readonly ctx = join(this.tmp, 'ctx');
  private server: Server | undefined;
  private port = 0;
  private rust: RustServer | undefined;
  private clients = new Map<string, Client>();
  private vars = new Map<string, string>();
  private headBefore = 0;
  private originBefore = 0;

  private readonly c: Case;
  constructor(c: Case) {
    this.c = c;
  }

  /** Fixed placeholders first, then saved `{{name}}` values. */
  sub(s: string): string {
    let out = s
      .replaceAll('$REPO', ROOT)
      .replaceAll('$HOME', this.home)
      .replaceAll('$PROJECT', this.project)
      .replaceAll('$CONTEXT', this.ctx)
      .replaceAll('$ORIGIN', this.origin);
    for (const [k, v] of this.vars) out = out.replaceAll(`{{${k}}}`, v);
    return out;
  }
  private subJson<T extends Json>(v: T): T {
    if (typeof v === 'string') return this.sub(v) as T;
    if (Array.isArray(v)) return v.map((x) => this.subJson(x)) as T;
    if (v !== null && typeof v === 'object') return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, this.subJson(x)])) as T;
    return v;
  }

  setup(): void {
    for (const d of [this.home, this.project, this.bin]) mkdirSync(d, { recursive: true });
    git(this.project, 'init', '-q', '-b', 'main');
    for (const [k, v] of [['user.name', 'Ada'], ['user.email', 'ada@example.com'], ['commit.gpgsign', 'false']] as const) git(this.project, 'config', k, v);
    put(join(this.project, 'a.txt'), 'a');
    git(this.project, 'add', '.');
    git(this.project, 'commit', '-qm', 'init');
    this.stubAgents();
    const kind = this.c.setup.context;
    if (kind === 'empty_origin') git(this.tmp, 'init', '-q', '--bare', '-b', 'main', this.origin);
    else if (kind !== 'none') {
      const files: Record<string, string | null> = { ...BASE_FILES };
      for (const [k, v] of Object.entries(this.c.setup.files)) if (!k.startsWith('$')) files[k] = v;
      mkdirSync(this.ctx);
      git(this.ctx, 'init', '-q', '-b', 'main');
      for (const [k, v] of Object.entries(files)) if (v !== null) put(join(this.ctx, k), v);
      for (const [from, to] of Object.entries(this.c.setup.symlinks ?? {})) symlinkSync(to, join(this.ctx, from));
      git(this.ctx, ...SEED_ID, 'add', '-A');
      git(this.ctx, ...SEED_ID, 'commit', '-qm', 'seed');
      if (kind === 'basic') {
        git(this.tmp, 'init', '-q', '--bare', '-b', 'main', this.origin);
        git(this.ctx, 'remote', 'add', 'origin', this.origin);
        git(this.ctx, 'push', '-q', '-u', 'origin', 'main');
      }
    }
    for (const [k, v] of Object.entries(this.c.setup.files)) if (k.startsWith('$') && v !== null) put(this.sub(k), v);
    this.headBefore = this.count(this.ctx, 'HEAD');
    this.originBefore = existsSync(this.origin) ? this.count(this.origin, 'main') : 0;
  }

  /** Same stand-ins install.test.ts uses for the `claude` and `codex` binaries. */
  private stubAgents(): void {
    const log = join(this.home, 'calls.log');
    const state = join(this.tmp, 'claude.state');
    const script = (body: string): string => `#!/bin/sh\nprintf '%s %s\\n' "$(basename "$0")" "$*" >> '${log}'\n${body}\n`;
    writeFileSync(join(this.bin, 'claude'), script(`case "$1 $2" in\n"mcp get") [ -f '${state}' ] && { cat '${state}'; exit 0; }; exit 1;;\n"mcp add") printf '%s\\n' "$*" > '${state}';;\n"mcp remove") rm -f '${state}';;\nesac`));
    writeFileSync(join(this.bin, 'codex'), script(`[ "$1 $2 $3" = "mcp add --help" ] && echo '  --url <URL>'; exit 0`));
    chmodSync(join(this.bin, 'claude'), 0o755);
    chmodSync(join(this.bin, 'codex'), 0o755);
  }

  private count(cwd: string, rev: string): number {
    try {
      return Number(git(cwd, 'rev-list', '--count', rev));
    } catch {
      return 0;
    }
  }

  private childEnv(extra: Record<string, string>): NodeJS.ProcessEnv {
    const env: NodeJS.ProcessEnv = { ...process.env, HOME: this.home, PATH: `${this.bin}:${process.env.PATH}` };
    for (const k of Object.keys(env)) if (k.startsWith('HIVE_') || k === 'PORT') Reflect.deleteProperty(env, k);
    if (this.c.setup.context === 'basic' || this.c.setup.context === 'empty_origin') Object.assign(env, { GIT_CONFIG_COUNT: '1', GIT_CONFIG_KEY_0: `url.${this.origin}.insteadOf`, GIT_CONFIG_VALUE_0: SSH_URL });
    for (const [k, v] of Object.entries({ ...this.c.setup.env, ...extra })) env[k] = this.sub(v);
    return env;
  }

  private async serverUrl(): Promise<string> {
    if (RUST_BIN) {
      this.rust ??= await startRust(RUST_BIN, this.project, this.childEnv({ HIVE_CONTEXT_DIR: this.ctx, HIVE_TOKENS: JSON.stringify({ [TOKENS.ada]: DEV.ada, [TOKENS.bob]: DEV.bob }) }));
      return this.rust.url;
    }
    if (!this.server) {
      const config = loadConfig({
        HIVE_CONTEXT_DIR: this.ctx,
        HIVE_TOKENS: JSON.stringify({ [TOKENS.ada]: DEV.ada, [TOKENS.bob]: DEV.bob }),
        PORT: '4000',
      });
      this.server = createHiveServer(config);
      await new Promise<void>((r) => this.server?.listen(0, '127.0.0.1', r));
      this.port = (this.server.address() as AddressInfo).port;
    }
    return `http://127.0.0.1:${this.port}`;
  }

  private async client(as: string): Promise<Client> {
    const have = this.clients.get(as);
    if (have) return have;
    const c = new Client({ name: 'contract', version: '0.0.0' });
    const t = new StreamableHTTPClientTransport(new URL('/mcp', await this.serverUrl()), { requestInit: { headers: { Authorization: `Bearer ${TOKENS[as as 'ada' | 'bob']}` } } });
    await c.connect(t);
    this.clients.set(as, c);
    return c;
  }

  private async http(s: Step): Promise<Outcome> {
    const base = new URL(await this.serverUrl());
    const headers: Record<string, string> = { ...((s.headers as Record<string, string> | undefined) ?? {}) };
    const as = (s.as as string | undefined) ?? 'none';
    if (as === 'ada' || as === 'bob') headers.Authorization = `Bearer ${TOKENS[as]}`;
    else if (as !== 'none') headers.Authorization = `Bearer ${as}`;
    return new Promise((resolve, reject) => {
      const req = request({ host: base.hostname, port: base.port, path: s.path as string, method: (s.method as string | undefined) ?? 'GET', headers }, (res) => {
        let body = '';
        res.on('data', (d: Buffer) => (body += d.toString()));
        res.on('end', () => {
          const h: Record<string, Json> = {};
          for (const k of ['allow', 'www-authenticate']) if (res.headers[k] !== undefined) h[k] = String(res.headers[k]);
          let parsed: Json = body;
          try {
            parsed = JSON.parse(body) as Json;
          } catch {
            // keep raw text
          }
          resolve({ result: { status: res.statusCode ?? 0, headers: h, body: parsed } });
        });
      });
      req.on('error', reject);
      req.end(s.body === undefined ? undefined : (s.body as string));
    });
  }

  private exec(s: Step): Outcome {
    const raw = s.argv as string[];
    const argv = RUST_BIN && raw.join(' ') === 'node $REPO/src/index.ts' ? [RUST_BIN, 'serve'] : raw.map((a) => this.sub(a));
    const env = this.childEnv((s.env as Record<string, string> | undefined) ?? {});
    const cwd = this.sub((s.cwd as string | undefined) ?? '$PROJECT');
    const stdin = this.sub((s.stdin as string | undefined) ?? '');
    const q = (a: string): string => `'${a.replaceAll("'", `'\\''`)}'`;
    const [cmd, args] = s.tty === true ? ['script', ['-qec', argv.map(q).join(' '), '/dev/null']] : [argv[0] as string, argv.slice(1)];
    const r = spawnSync(cmd, args, { cwd, env, input: stdin, encoding: 'utf8', timeout: 30_000 });
    return { exit: r.status ?? -1, stdout: r.stdout, stderr: r.stderr };
  }

  private async mcp(s: Step): Promise<Outcome> {
    const c = await this.client((s.as as string | undefined) ?? 'ada');
    if (s.kind === 'mcp_list_tools') return { result: (await c.listTools()).tools.map((t) => t.name).sort() };
    if (s.kind === 'mcp_list_tools_full') {
      const tools = (await c.listTools()).tools.map(({ name, description, inputSchema }) => ({ name, description, inputSchema }));
      return { result: tools.sort((a, b) => a.name.localeCompare(b.name)) as Json };
    }
    if (s.kind === 'mcp_list_prompts') return { result: (await c.listPrompts()).prompts.sort((a, b) => a.name.localeCompare(b.name)) as Json };
    if (s.kind === 'mcp_server_info') return { result: { ...(c.getServerVersion() as { name: string; version: string }) } as Json };
    if (s.kind === 'mcp_prompt') {
      const r = await c.getPrompt({ name: s.name as string, arguments: this.subJson((s.args as Record<string, string> | undefined) ?? {}) });
      return { result: r.messages.map((m) => (m.content.type === 'text' ? m.content.text : '')) };
    }
    const r = (await c.callTool({ name: s.tool as string, arguments: this.subJson((s.args as Record<string, Json> | undefined) ?? {}) })) as { isError?: boolean; content: { text: string }[] };
    const text = r.content[0]?.text ?? '';
    if (r.isError) return { error: { code: 'tool_error', message: text } };
    try {
      return { result: JSON.parse(text) as Json };
    } catch {
      return { result: text };
    }
  }

  async run(): Promise<Outcome> {
    let last: Outcome = {};
    // Rust serve checks the context at startup, so it must be up before a step edits the tree.
    if (RUST_BIN && this.c.steps.some((s) => s.kind === 'http' || s.kind.startsWith('mcp_'))) await this.serverUrl();
    for (const s of this.c.steps) {
      if (s.kind === 'exec') last = this.exec(s);
      else if (s.kind === 'http') last = await this.http(s);
      else if (s.kind === 'fs_write') put(this.sub(s.path as string), this.sub(s.content as string));
      else last = await this.mcp(s);
      const save = s.save as Record<string, string> | undefined;
      for (const [name, path] of Object.entries(save ?? {})) {
        const v = path.split('.').reduce<unknown>((o, k) => (o as Record<string, unknown>)[k], last.result);
        this.vars.set(name, String(v));
      }
    }
    return last;
  }

  norm(v: Json): Json {
    const n = this.c.normalize;
    const fix = (s: string): string => {
      let out = s;
      if (n.includes('abs_paths')) out = out.replaceAll(this.tmp, '<TMP>');
      if (n.includes('timestamps')) out = out.replace(/\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:\d\d)/g, '<TS>');
      if (n.includes('sha')) out = out.replace(/\b[0-9a-f]{40}\b/g, '<SHA>').replace(/(?<=revert of )[0-9a-f]{7}\b/g, '<SHA7>');
      return out;
    };
    const walkJ = (x: Json): Json => {
      if (typeof x === 'string') return fix(x);
      if (Array.isArray(x)) return x.map(walkJ);
      if (x !== null && typeof x === 'object') return Object.fromEntries(Object.entries(x).map(([k, y]) => [k, walkJ(y)]));
      return x;
    };
    return walkJ(v);
  }

  verify(out: Outcome): void {
    const e = (RUST_BIN && this.c.expect_v2) || this.c.expect;
    const where = this.c.id;
    if (e.error) {
      expect(out.error, `${where}: expected a tool error`).toBeDefined();
      const msg = this.norm(out.error?.message ?? '') as string;
      expect(out.error?.code, where).toBe(e.error.code);
      if (e.error.message !== undefined) expect(msg, where).toBe(e.error.message);
      if (e.error.message_match !== undefined) expect(msg, where).toMatch(new RegExp(e.error.message_match));
    } else {
      expect(out.error?.message, `${where}: unexpected tool error`).toBeUndefined();
      if (e.result !== undefined) expect(this.norm(out.result as Json), where).toEqual(e.result);
    }
    if (e.exit !== undefined) expect(out.exit, `${where}: exit (stderr: ${out.stderr})`).toBe(e.exit);
    if (e.stdout_match !== undefined) expect(this.norm(out.stdout ?? '') as string, where).toMatch(new RegExp(e.stdout_match));
    if (e.stderr_match !== undefined) expect(this.norm(out.stderr ?? '') as string, where).toMatch(new RegExp(e.stderr_match));
    if (e.stdout_not_match !== undefined) expect(this.norm(out.stdout ?? '') as string, where).not.toMatch(new RegExp(e.stdout_not_match));
    for (const [rel, want] of Object.entries(e.files ?? {})) {
      const file = rel.startsWith('$') ? this.sub(rel) : join(this.ctx, rel);
      const got = existsSync(file) ? (this.norm(readFileSync(file, 'utf8')) as string) : null;
      if (want === null || typeof want === 'string') expect(got, `${where}: ${rel}`).toBe(want);
      else {
        expect(got, `${where}: ${rel} exists`).not.toBeNull();
        for (const t of want.contains ?? []) expect(got, `${where}: ${rel}`).toContain(t);
        for (const t of want.not_contains ?? []) expect(got, `${where}: ${rel}`).not.toContain(t);
      }
    }
    const g = e.git;
    if (g?.commits_added !== undefined) expect(this.count(this.ctx, 'HEAD') - this.headBefore, `${where}: commits_added`).toBe(g.commits_added);
    if (g?.origin_commits_added !== undefined) expect(this.count(this.origin, 'main') - this.originBefore, `${where}: origin_commits_added`).toBe(g.origin_commits_added);
    if (g?.author !== undefined) expect(git(this.ctx, 'log', '-1', '--format=%an <%ae>'), where).toBe(g.author);
    if (g?.committer !== undefined) expect(git(this.ctx, 'log', '-1', '--format=%cn <%ce>'), where).toBe(g.committer);
    if (g?.log !== undefined) expect(git(this.ctx, 'log', `-${g.log.length}`, '--format=%s|%an').split('\n'), where).toEqual(g.log);
    if (g?.message !== undefined) expect(git(this.ctx, 'log', '-1', '--format=%s'), where).toBe(g.message);
  }

  async close(): Promise<void> {
    for (const c of this.clients.values()) await c.close();
    await this.rust?.close();
    await new Promise<void>((r) => (this.server ? this.server.close(() => r()) : r()));
    rmSync(this.tmp, { recursive: true, force: true });
  }
}

const PIN = /^Pinned SHA: ([0-9a-f]{40})\s*$/m.exec(readFileSync(join(REPO, 'migration/baseline.md'), 'utf8'))?.[1];

describe(`contract fixtures replay against ${RUST_BIN ? 'the Rust server' : 'v1'}`, () => {
  test('there are fixtures', () => {
    expect(cases().length).toBeGreaterThan(0);
  });

  for (const c of cases()) {
    const skip = (c.requires ?? []).includes('script') && !hasScript;
    test.skipIf(skip)(`${c.id} ${c.contract}`, async () => {
      expect(c.pinned_sha).toBe(PIN);
      const w = new World(c);
      try {
        w.setup();
        w.verify(await w.run());
      } finally {
        await w.close();
      }
    });
  }
});

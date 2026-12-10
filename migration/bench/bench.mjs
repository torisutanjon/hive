// Hive v1 benchmarks (HIVE-024 G4). Node built-ins only. Temp dirs only. Run from anywhere: node migration/bench/bench.mjs
// Writes migration/bench/results.json. Builds dist/ (gitignored) with the repo's own tsc. Never touches the real ~/.hive.
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { request } from 'node:http';
import { createServer as netServer } from 'node:net';
import { cpus, platform, release, tmpdir, totalmem } from 'node:os';
import { dirname, join } from 'node:path';
import process from 'node:process';
import { setTimeout, clearTimeout } from 'node:timers';
import console from 'node:console';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '../..');
const N = 30;
const RSS_SETTLE_MS = 10_000;
const RSS_PARALLEL = 6;
const TOKEN = 'b'.repeat(40);
const GUARD_ARGS = ['hooks/guard.mjs', 'claude', 'hands-careful,hands-mechanical'];
const PAYLOADS = { allow: '{"tool_name":"Read"}', deny: '{"tool_name":"Edit"}' };
const FIXED = { GIT_AUTHOR_DATE: '2026-01-01T00:00:00Z', GIT_COMMITTER_DATE: '2026-01-01T00:00:00Z' };

const tmps = [];
const mk = (p) => {
  const d = mkdtempSync(join(tmpdir(), `hive-bench-${p}-`));
  tmps.push(d);
  return d;
};
const cleanEnv = (extra = {}) => {
  const kept = Object.entries(process.env).filter(([k]) => !k.startsWith('HIVE_') && k !== 'PORT');
  return { ...Object.fromEntries(kept), GIT_CONFIG_GLOBAL: '/dev/null', GIT_CONFIG_NOSYSTEM: '1', ...extra };
};
const git = (cwd, args, env = {}) =>
  execFileSync('git', ['-c', 'user.name=Seed', '-c', 'user.email=seed@x', '-c', 'commit.gpgsign=false', ...args], { cwd, env: cleanEnv(env), encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
const ms = (t0) => Number(process.hrtime.bigint() - t0) / 1e6;
const median = (a) => {
  const s = [...a].sort((x, y) => x - y);
  return s.length % 2 ? s[(s.length - 1) / 2] : (s[s.length / 2 - 1] + s[s.length / 2]) / 2;
};
const p95 = (a) => [...a].sort((x, y) => x - y)[Math.ceil(0.95 * a.length) - 1]; // nearest rank
const stats = (raw, unit) => ({ unit, n: raw.length, median: round(median(raw)), p95: round(p95(raw)), min: round(Math.min(...raw)), max: round(Math.max(...raw)), raw: raw.map(round) });
const round = (x) => Math.round(x * 1000) / 1000;

function timeRun(argv, opts) {
  const t0 = process.hrtime.bigint();
  const r = spawnSync(argv[0], argv.slice(1), { encoding: 'utf8', ...opts });
  const t = ms(t0);
  if (r.status !== 0 && !(opts.okExit ?? []).includes(r.status)) throw new Error(`${argv.join(' ')} exited ${r.status}: ${r.stderr}`);
  return t;
}

const build = () => {
  rmSync(join(ROOT, 'dist'), { recursive: true, force: true });
  execFileSync(join(ROOT, 'node_modules/.bin/tsc'), ['-p', 'tsconfig.build.json'], { cwd: ROOT, stdio: 'ignore' });
};

// 1. CLI --help: cold = first run in a new HOME/cwd after a fresh build; warm = runs 2..31 of the same command, same HOME.
function benchCli(entry, rebuild) {
  const cold = [];
  for (let i = 0; i < N; i++) {
    if (rebuild) build();
    const home = mk('home');
    cold.push(timeRun(['node', join(ROOT, entry), '--help'], { cwd: home, env: cleanEnv({ HOME: home }) }));
  }
  if (rebuild) build();
  const home = mk('home');
  const run = () => timeRun(['node', join(ROOT, entry), '--help'], { cwd: home, env: cleanEnv({ HOME: home }) });
  run(); // run 1 of the warm series is discarded
  const warm = Array.from({ length: N }, run);
  return { cold: stats(cold, 'ms'), warm: stats(warm, 'ms') };
}

// 2. guard decision: wall time of `node hooks/guard.mjs` per payload, one discarded warm-up run.
function benchGuard() {
  const out = {};
  for (const [name, input] of Object.entries(PAYLOADS)) {
    const run = () => timeRun(['node', ...GUARD_ARGS], { cwd: ROOT, input, env: cleanEnv(), okExit: [2] });
    run();
    out[name] = stats(Array.from({ length: N }, run), 'ms');
  }
  return out;
}

// Fixture: bare origin + clone with one fixed-date seed commit; returns the clone, the origin and the seed commit id.
function fixture() {
  const base = mk('ctx');
  const origin = join(base, 'origin.git');
  const ctx = join(base, 'ctx');
  git(base, ['init', '-q', '--bare', '-b', 'main', origin]);
  mkdirSync(ctx);
  git(ctx, ['init', '-q', '-b', 'main']);
  writeFileSync(join(ctx, 'project.md'), '---\nticket_key: "HIVE"\n---\n');
  mkdirSync(join(ctx, 'notes'));
  writeFileSync(join(ctx, 'notes/a.md'), 'Hello World\n');
  git(ctx, ['add', '-A']);
  git(ctx, ['commit', '-qm', 'seed'], FIXED);
  git(ctx, ['remote', 'add', 'origin', origin]);
  git(ctx, ['push', '-q', '-u', 'origin', 'main']);
  return { ctx, origin, seed: git(ctx, ['rev-parse', 'HEAD']) };
}

const freePort = () =>
  new Promise((res) => {
    const s = netServer();
    s.listen(0, '127.0.0.1', () => {
      const { port } = s.address();
      s.close(() => res(port));
    });
  });

async function startServer() {
  const f = fixture();
  const port = await freePort();
  const env = cleanEnv({ HIVE_CONTEXT_DIR: f.ctx, HIVE_TOKENS: JSON.stringify({ [TOKEN]: { name: 'Ada', email: 'ada@example.com' } }), PORT: String(port) });
  const child = spawn('node', ['dist/index.js'], { cwd: ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] });
  let err = '';
  child.stderr.on('data', (d) => (err += d));
  await new Promise((res, rej) => {
    const t = setTimeout(() => rej(new Error('server did not become ready')), 20_000);
    child.stdout.on('data', (d) => {
      if (String(d).includes('hive listening')) {
        clearTimeout(t);
        res();
      }
    });
    child.on('exit', (c) => rej(new Error(`server exited ${c}: ${err}`)));
  });
  return { child, port, ...f };
}

const rssMiB = (pid) => Number(/VmRSS:\s+(\d+) kB/.exec(readFileSync(`/proc/${pid}/status`, 'utf8'))[1]) / 1024;

// 3. idle RSS of the MCP server RSS_SETTLE_MS after the ready line (VmRSS of the node process itself).
async function benchRss() {
  const raw = [];
  for (let i = 0; i < N; i += RSS_PARALLEL) {
    const servers = [];
    for (let j = 0; j < Math.min(RSS_PARALLEL, N - i); j++) servers.push(await startServer()); // started one by one, settled together
    await new Promise((r) => setTimeout(r, RSS_SETTLE_MS));
    for (const s of servers) {
      raw.push(rssMiB(s.child.pid));
      s.child.kill();
    }
  }
  return stats(raw, 'MiB');
}

function post(port, body) {
  return new Promise((resolve, reject) => {
    const req = request({ host: '127.0.0.1', port, path: '/mcp', method: 'POST', headers: { 'content-type': 'application/json', accept: 'application/json, text/event-stream', authorization: `Bearer ${TOKEN}` } }, (res) => {
      let b = '';
      res.on('data', (d) => (b += d));
      res.on('end', () => resolve({ status: res.statusCode, body: b }));
    });
    req.on('error', reject);
    req.end(JSON.stringify(body));
  });
}

// 4. hive_write: tool-call request sent -> response fully received, one new file per call, pull+commit+push to a local bare origin.
async function benchWrite() {
  const s = await startServer();
  const raw = [];
  try {
    for (let i = 0; i < N; i++) {
      const body = { jsonrpc: '2.0', id: i + 1, method: 'tools/call', params: { name: 'hive_write', arguments: { path: `bench/f${i}.md`, content: `file ${i}\n`, message: `bench ${i}` } } };
      const t0 = process.hrtime.bigint();
      const r = await post(s.port, body);
      raw.push(ms(t0));
      if (r.status !== 200 || r.body.includes('"isError":true')) throw new Error(`hive_write failed: ${r.status} ${r.body}`);
    }
    const onOrigin = Number(git(s.ctx, ['--git-dir', s.origin, 'rev-list', '--count', 'main']));
    if (onOrigin !== N + 1) throw new Error(`origin has ${onOrigin} commits, expected ${N + 1}`);
  } finally {
    s.child.kill();
  }
  return { ...stats(raw, 'ms'), fixture_seed_commit: s.seed };
}

const sh = (c) => spawnSync('sh', ['-c', c], { encoding: 'utf8' }).stdout.trim();
const env = {
  os: `${platform()} ${release()}`,
  kernel_uname: sh('uname -sr'),
  cpu: cpus()[0]?.model,
  cpu_threads: cpus().length,
  ram_gib: round(totalmem() / 2 ** 30),
  node: process.version,
  yarn: sh('yarn -v'),
  git: sh('git --version'),
  tsc: sh(`${join(ROOT, 'node_modules/.bin/tsc')} -v`),
  note: 'WSL2 reference machine; page cache cannot be dropped without root, so "cold" means first run for a fresh HOME after a fresh build, not a cold disk',
};

build();
const results = {
  generated: new Date().toISOString(),
  v1_head: git(ROOT, ['rev-parse', 'HEAD']),
  pinned_sha: /^Pinned SHA: ([0-9a-f]{40})/m.exec(readFileSync(join(ROOT, 'migration/baseline.md'), 'utf8'))[1],
  src_matches_pin: git(ROOT, ['diff', '--stat', /^Pinned SHA: ([0-9a-f]{40})/m.exec(readFileSync(join(ROOT, 'migration/baseline.md'), 'utf8'))[1], '--', 'src', 'hooks', 'seed']) === '',
  samples_per_metric: N,
  env,
  metrics: {
    cli_help_dist: benchCli('dist/cli.js', true),
    cli_help_src: benchCli('src/cli.ts', false),
    guard_decision: benchGuard(),
    mcp_idle_rss: await benchRss(),
    hive_write_roundtrip: await benchWrite(),
  },
};
build();
writeFileSync(join(ROOT, 'migration/bench/results.json'), JSON.stringify(results, null, 2) + '\n');
for (const d of tmps) rmSync(d, { recursive: true, force: true });
console.log(JSON.stringify(Object.fromEntries(Object.entries(results.metrics).map(([k, v]) => [k, v.median !== undefined ? { median: v.median, p95: v.p95, unit: v.unit } : Object.fromEntries(Object.entries(v).map(([a, b]) => [a, { median: b.median, p95: b.p95, unit: b.unit }]))])), null, 2));

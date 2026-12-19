// Hive v1 vs v2 benchmarks (HIVE-034 G2). Node built-ins only. Temp dirs only. Run from anywhere:
// HIVE_V2_BIN=<hive binary> HIVE_V2_COMMIT=<40-hex> node migration/bench/bench.mjs
// Writes migration/bench/results.json and the table in migration/benchmarks.md. Builds dist/ (gitignored) with the repo's own tsc.
// Needs the network (npm install for the v1 installed size). Never touches the real ~/.hive.
import { execFileSync, spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { request } from 'node:http';
import { createServer as netServer } from 'node:net';
import { cpus, platform, release, tmpdir, totalmem } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import process from 'node:process';
import { setTimeout, clearTimeout } from 'node:timers';
import console from 'node:console';
import { fileURLToPath } from 'node:url';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '../..');
const V1 = join(ROOT, 'legacy');
const N = 30;
const RSS_SETTLE_MS = 10_000;
const RSS_PARALLEL = 6;
const TOKEN = 'b'.repeat(40);
const METRICS = ['cli_cold', 'cli_warm', 'mcp_init', 'context_lookup', 'mutation', 'hook_allow', 'hook_deny', 'idle_rss', 'peak_rss', 'idle_cpu', 'binary_size', 'installed_size'];
// The schema-2 manifest of tests/cli.rs (MANIFEST), its ids, and its GUARD_POLICY.
const PROJECT_ID = '8caa9d62-963a-4d9b-8f13-16b7f10c7b80';
const REMOTE = 'git@github.com:example/app-context.git';
const MANIFEST = `schema_version: 2\nproject_id: ${PROJECT_ID}\nproject_key: APP\ncontext:\n  remote: ${REMOTE}\n  branch: main\nruntime:\n  minimum_version: 2.0.0\nworkflow:\n  profile: standard\n  policy_ref: policy/PROJECT.md\n`;
const GUARD_POLICY = 'version: 1\nmode: strict\nhands: ["hands-careful", "hands-mechanical"]\nhandlers:\n  - id: "guard"\n    builtin: "guard_tool"\n    blocking: true\n';

const V2_BIN = process.env.HIVE_V2_BIN && resolve(process.env.HIVE_V2_BIN);
const V2_COMMIT = process.env.HIVE_V2_COMMIT;
if (!V2_BIN || !/^[0-9a-f]{40}$/.test(V2_COMMIT ?? '')) {
  console.error('usage: HIVE_V2_BIN=<hive binary> HIVE_V2_COMMIT=<40-hex commit> node migration/bench/bench.mjs');
  process.exit(1);
}
const GUARD_ARGS = ['hooks/guard.mjs', 'claude', 'hands-careful,hands-mechanical'];
const PAYLOADS = { allow: '{"tool_name":"Read"}', deny: '{"tool_name":"Edit"}' };
const FIXED = { GIT_AUTHOR_DATE: '2026-01-01T00:00:00Z', GIT_COMMITTER_DATE: '2026-01-01T00:00:00Z' };

const tmps = [];
const children = new Set();
process.on('exit', () => {
  for (const c of children) c.kill();
  for (const d of tmps) rmSync(d, { recursive: true, force: true });
});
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
const stats = (raw, unit) => ({ unit, n: raw.length, median: round(median(raw)), p95: round(p95(raw)) });
const round = (x) => Math.round(x * 1000) / 1000;

function timeRun(argv, opts) {
  const t0 = process.hrtime.bigint();
  const r = spawnSync(argv[0], argv.slice(1), { encoding: 'utf8', ...opts });
  const t = ms(t0);
  if (r.status !== 0 && !(opts.okExit ?? []).includes(r.status)) throw new Error(`${argv.join(' ')} exited ${r.status}: ${r.stderr}`);
  return t;
}

const build = () => {
  rmSync(join(V1, 'dist'), { recursive: true, force: true });
  execFileSync(join(V1, 'node_modules/.bin/tsc'), ['-p', 'tsconfig.build.json'], { cwd: V1, stdio: 'ignore' });
};

const IMPLS = {
  v1: { cli: ['node', join(V1, 'dist/cli.js')], serve: ['node', 'dist/index.js'], rebuild: true },
  v2: { cli: [V2_BIN], serve: [V2_BIN, 'serve'], rebuild: false },
};

// CLI --help: cold = first run in a new HOME/cwd (v1: after a fresh build); warm = runs 2..31 of the same command, same HOME.
function benchCli(impl) {
  const run = (home) => timeRun([...impl.cli, '--help'], { cwd: home, env: cleanEnv({ HOME: home }) });
  const cold = [];
  for (let i = 0; i < N; i++) {
    if (impl.rebuild) build();
    cold.push(run(mk('home')));
  }
  if (impl.rebuild) build();
  const home = mk('home');
  run(home); // run 1 of the warm series is discarded
  const warm = Array.from({ length: N }, () => run(home));
  return { cli_cold: stats(cold, 'ms'), cli_warm: stats(warm, 'ms') };
}

// Hook decision, one discarded warm-up run, then N.
function sample(run) {
  run(0);
  return stats(Array.from({ length: N }, (_, i) => run(i + 1)), 'ms');
}

// v1: wall time of `node hooks/guard.mjs` per payload.
function benchGuard() {
  const run = (input) => () => timeRun(['node', ...GUARD_ARGS], { cwd: V1, input, env: cleanEnv(), okExit: [2] });
  return { hook_allow: sample(run(PAYLOADS.allow)), hook_deny: sample(run(PAYLOADS.deny)) };
}

const appRepo = () => {
  const app = mk('app');
  git(app, ['init', '-q', '-b', 'main']);
  return app;
};

// v2: wall time of `hive hook dispatch --adapter claude` in a trusted schema-2 project.
function benchDispatch() {
  const f = fixture({ 'hooks/policy.yaml': GUARD_POLICY });
  const app = appRepo();
  mkdirSync(join(app, '.hive'));
  writeFileSync(join(app, '.hive/project.yaml'), MANIFEST);
  const state = mk('state');
  const home = mk('home');
  const env = cleanEnv({ HOME: home, XDG_CONFIG_HOME: home, HIVE_CONTEXT_DIR: f.ctx, HIVE_STATE_DIR: state });
  const preview = execFileSync(V2_BIN, ['setup', '--dry-run'], { cwd: app, env, encoding: 'utf8' });
  const hash = /^bundle:\s*(\S+)/m.exec(preview)?.[1];
  if (!hash) throw new Error('setup --dry-run printed no bundle hash');
  const trust = join(state, 'trust');
  mkdirSync(trust);
  chmodSync(trust, 0o700);
  const receipt = join(trust, `${PROJECT_ID}.json`);
  writeFileSync(receipt, JSON.stringify({ project_id: PROJECT_ID, context_remote: REMOTE, context_branch: 'main', bundle_hash: hash }));
  chmodSync(receipt, 0o600);

  const run = (file, id, denies) => {
    const payload = readFileSync(join(ROOT, 'tests/fixtures/hooks', file), 'utf8');
    return (i) => {
      const input = payload.replace(id, `${id}_${i}`); // verdicts are cached per tool_use_id
      const t0 = process.hrtime.bigint();
      const r = spawnSync(V2_BIN, ['hook', 'dispatch', '--adapter', 'claude'], { cwd: app, env, input, encoding: 'utf8' });
      const t = ms(t0);
      const ok = denies ? r.status === 2 && r.stderr.includes('the brain plans') : r.status === 0 && r.stdout === '';
      if (!ok || `${r.stdout}${r.stderr}`.includes('trust receipt required')) throw new Error(`hook dispatch ${file}: exit ${r.status}: ${r.stdout}${r.stderr}`);
      return t;
    };
  };
  return { hook_allow: sample(run('claude-read.json', 'toolu_01', false)), hook_deny: sample(run('claude-edit.json', 'toolu_02', true)) };
}

// Fixture: bare origin + clone with one fixed-date seed commit; returns the clone, the origin and the seed commit id.
function fixture(files = {}) {
  const base = mk('ctx');
  const origin = join(base, 'origin.git');
  const ctx = join(base, 'ctx');
  git(base, ['init', '-q', '--bare', '-b', 'main', origin]);
  mkdirSync(ctx);
  git(ctx, ['init', '-q', '-b', 'main']);
  writeFileSync(join(ctx, 'project.md'), '---\nticket_key: "HIVE"\n---\n');
  mkdirSync(join(ctx, 'notes'));
  writeFileSync(join(ctx, 'notes/a.md'), 'Hello World\n');
  for (const [path, text] of Object.entries(files)) {
    mkdirSync(dirname(join(ctx, path)), { recursive: true });
    writeFileSync(join(ctx, path), text);
  }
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

// Returns once the server has printed its ready line. `t0` is taken just before spawn.
async function startServer(impl, f = fixture()) {
  const port = await freePort();
  const home = mk('home');
  const cwd = impl === IMPLS.v1 ? V1 : appRepo();
  const env = cleanEnv({ HOME: home, HIVE_STATE_DIR: join(home, 'state'), HIVE_CONTEXT_DIR: f.ctx, HIVE_TOKENS: JSON.stringify({ [TOKEN]: { name: 'Ada', email: 'ada@example.com' } }), PORT: String(port) });
  const t0 = process.hrtime.bigint();
  const child = spawn(impl.serve[0], impl.serve.slice(1), { cwd, env, stdio: ['ignore', 'pipe', 'pipe'] });
  children.add(child);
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
  return { child, port, t0, ...f };
}

const stop = (s) => {
  s.child.kill();
  children.delete(s.child);
};

const statusMiB = (pid, key) => Number(new RegExp(`${key}:\\s+(\\d+) kB`).exec(readFileSync(`/proc/${pid}/status`, 'utf8'))[1]) / 1024;
const CLK_TCK = Number(execFileSync('getconf', ['CLK_TCK'], { encoding: 'utf8' }));
// utime + stime (fields 14 and 15), counted after the parenthesised command name.
const cpuMs = (pid) => {
  const fields = readFileSync(`/proc/${pid}/stat`, 'utf8').split(') ').pop().split(' ');
  return ((Number(fields[11]) + Number(fields[12])) * 1000) / CLK_TCK;
};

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

async function rpc(port, method, params, id = 1) {
  const r = await post(port, { jsonrpc: '2.0', id, method, params });
  if (r.status !== 200 || r.body.includes('"isError":true') || !r.body.includes('"result"')) throw new Error(`${method} failed: ${r.status} ${r.body}`);
}
const call = (port, name, args, id) => rpc(port, 'tools/call', { name, arguments: args }, id);
const read = (port, id) => call(port, 'hive_read', { path: 'notes/a.md' }, id);
const write = (port, name, id) => call(port, 'hive_write', { path: `bench/${name}.md`, content: `file ${name}\n`, message: `bench ${name}` }, id);

// N servers in batches: start to initialize response, then RSS and CPU after each server's own settle, then VmHWM after a read and a write.
async function benchServers(impl) {
  const init = [];
  const idle = [];
  const cpu = [];
  const peak = [];
  for (let i = 0; i < N; i += RSS_PARALLEL) {
    const fixtures = Array.from({ length: Math.min(RSS_PARALLEL, N - i) }, () => fixture()); // made first: git calls block the timers
    const servers = [];
    const settled = [];
    for (const f of fixtures) {
      const s = await startServer(impl, f);
      await rpc(s.port, 'initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'bench', version: '0' } });
      init.push(ms(s.t0));
      servers.push(s);
      const before = cpuMs(s.child.pid);
      settled.push(
        new Promise((r) => setTimeout(r, RSS_SETTLE_MS)).then(() => {
          idle.push(statusMiB(s.child.pid, 'VmRSS'));
          cpu.push(cpuMs(s.child.pid) - before);
        }),
      );
    }
    await Promise.all(settled);
    for (const s of servers) {
      await read(s.port, 2);
      await write(s.port, 'peak', 3);
      peak.push(statusMiB(s.child.pid, 'VmHWM'));
      stop(s);
    }
  }
  return { mcp_init: stats(init, 'ms'), idle_rss: stats(idle, 'MiB'), idle_cpu: stats(cpu, 'ms'), peak_rss: stats(peak, 'MiB') };
}

// One long-lived server: N hive_read round trips, then N hive_write (new file; pull+commit+push to a local bare origin).
async function benchCalls(impl) {
  const s = await startServer(impl);
  const lookup = [];
  const mutation = [];
  try {
    const time = async (into, request) => {
      const t0 = process.hrtime.bigint();
      await request();
      into.push(ms(t0));
    };
    for (let i = 0; i < N; i++) await time(lookup, () => read(s.port, i + 1));
    for (let i = 0; i < N; i++) await time(mutation, () => write(s.port, `f${i}`, N + i + 1));
    const onOrigin = Number(git(s.ctx, ['--git-dir', s.origin, 'rev-list', '--count', 'main']));
    if (onOrigin !== N + 1) throw new Error(`origin has ${onOrigin} commits, expected ${N + 1}`);
  } finally {
    stop(s);
  }
  return { context_lookup: stats(lookup, 'ms'), mutation: stats(mutation, 'ms') };
}

// Download size and on-disk size. v1: the packed tarball and a production npm install of it. v2: install.sh installs one file.
function sizes() {
  const dir = mk('pack');
  const home = mk('home');
  const opts = { env: cleanEnv({ HOME: home }), encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] };
  const [pack] = JSON.parse(execFileSync('npm', ['pack', '--json', '--ignore-scripts', '--pack-destination', dir], { ...opts, cwd: V1 }));
  const prefix = mk('prefix');
  execFileSync('npm', ['install', '--omit=dev', '--ignore-scripts', '--no-audit', '--no-fund', '--prefix', prefix, join(dir, pack.filename)], { ...opts, cwd: prefix });
  const installed = Number(execFileSync('du', ['-sb', prefix], opts).split('\t')[0]);
  const v2 = statSync(V2_BIN).size;
  return {
    v1: { binary_size: stats([pack.size], 'bytes'), installed_size: stats([installed], 'bytes') },
    v2: { binary_size: stats([v2], 'bytes'), installed_size: stats([v2], 'bytes') },
  };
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
  tsc: execFileSync(join(V1, 'node_modules/.bin/tsc'), ['-v'], { encoding: 'utf8' }).trim(),
  v2_version: execFileSync(V2_BIN, ['--version'], { encoding: 'utf8', env: cleanEnv({ HOME: mk('home') }) }).trim(),
  note: 'WSL2 reference machine; page cache cannot be dropped without root, so "cold" means first run for a fresh HOME (v1: also after a fresh build), not a cold disk',
};

build();
const metrics = sizes();
for (const [version, impl] of Object.entries(IMPLS)) {
  Object.assign(metrics[version], benchCli(impl), version === 'v1' ? benchGuard() : benchDispatch(), await benchServers(impl), await benchCalls(impl));
  metrics[version] = Object.fromEntries(METRICS.map((m) => [m, metrics[version][m]]));
}
build();
const results = {
  generated: new Date().toISOString(),
  v1_commit: git(ROOT, ['rev-parse', 'HEAD']),
  v2_commit: V2_COMMIT,
  v2_sha256: createHash('sha256').update(readFileSync(V2_BIN)).digest('hex'),
  env,
  fixture_seed_commit: fixture().seed,
  samples_per_metric: N,
  metrics,
};
writeFileSync(join(ROOT, 'migration/bench/results.json'), JSON.stringify(results, null, 2) + '\n');

const table = METRICS.map((m) => {
  const a = metrics.v1[m];
  const b = metrics.v2[m];
  return `| ${m} | ${a.median} | ${a.p95} | ${b.median} | ${b.p95} | ${b.median > 1.2 * a.median ? 'over 20%' : 'ok'} |`;
});
const block = [
  `Generated ${results.generated}.`,
  '',
  `- v1 commit: \`${results.v1_commit}\``,
  `- v2 commit: \`${results.v2_commit}\``,
  `- v2 binary sha256: \`${results.v2_sha256}\`, \`--version\`: \`${env.v2_version}\``,
  '',
  '| Metric | v1 median | v1 p95 | v2 median | v2 p95 | Flag |',
  '|--------|-----------|--------|-----------|--------|------|',
  ...table,
].join('\n');
const report = join(ROOT, 'migration/benchmarks.md');
writeFileSync(report, readFileSync(report, 'utf8').replace(/(<!-- bench:start -->)[\s\S]*?(<!-- bench:end -->)/, (_, a, b) => `${a}\n${block}\n${b}`));
console.log(table.join('\n'));

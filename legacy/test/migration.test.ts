import { spawnSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { basename, join } from 'node:path';
import { describe, expect, it } from 'vitest';

const ROOT = join(import.meta.dirname, '../..');
const POLICIES = ['preserve', 'migrate', 'retire'];

interface Row {
  id: string;
  legacy: string;
  target: string;
  policy: string;
  test: string;
  status: string;
}
interface Fixture {
  id: string;
  pinned_sha: string;
  file: string;
}

const read = (rel: string): string => readFileSync(join(ROOT, rel), 'utf8');

const pin = (): string => /^Pinned SHA: ([0-9a-f]{40})\s*$/m.exec(read('migration/baseline.md'))?.[1] ?? '';

const rows = (): Row[] =>
  read('migration/compatibility.md')
    .split('\n')
    .filter((l) => l.trim().startsWith('|'))
    .slice(2)
    .map((l) => l.trim().replace(/^\||\|$/g, '').split('|').map((c) => c.trim()))
    .map(([id = '', legacy = '', target = '', policy = '', test = '', status = '']) => ({
      id,
      legacy,
      target,
      policy,
      test,
      status,
    }));

const tools = (): string[] =>
  [...read('legacy/src/mcp.ts').matchAll(/registerTool\(\s*'(hive_\w+)'/g)].map((m) => m[1] as string);

const walk = (dir: string): string[] =>
  existsSync(dir)
    ? readdirSync(dir).flatMap((n) => {
        const p = join(dir, n);
        return statSync(p).isDirectory() ? walk(p) : [p];
      })
    : [];

const fixtures = (): Fixture[] =>
  walk(join(ROOT, 'migration/fixtures'))
    .filter((p) => p.endsWith('.json'))
    .map((file) => ({ ...(JSON.parse(readFileSync(file, 'utf8')) as Omit<Fixture, 'file'>), file }));

describe('baseline', () => {
  it('pins a 40-hex SHA', () => {
    expect(pin()).toMatch(/^[0-9a-f]{40}$/);
  });

  it('pins a commit that exists', () => {
    const r = spawnSync('git', ['cat-file', '-e', `${pin()}^{commit}`], {
      cwd: ROOT,
      env: { ...process.env, GIT_LITERAL_PATHSPECS: '1' },
    });
    expect(r.status).toBe(0);
  });

  it('has the required headings', () => {
    const t = read('migration/baseline.md');
    for (const h of ['Pin', 'Environment', 'Gates', 'Install channels', 'License', 'Proposed tags']) {
      expect(t).toMatch(new RegExp(`^## ${h}\\s*$`, 'm'));
    }
  });

  it('records every gate with an exit value', () => {
    const gates = /^## Gates\s*$([\s\S]*?)(?=^## |(?![\s\S]))/m.exec(read('migration/baseline.md'))?.[1] ?? '';
    for (const g of ['yarn type-check', 'yarn lint', 'yarn test', 'yarn build']) {
      expect(gates).toContain(g);
    }
    expect(gates.match(/\bexit\s+\d+/g)?.length ?? 0).toBeGreaterThanOrEqual(4);
  });
});

describe('compatibility', () => {
  it('has at least one row', () => {
    expect(rows().length).toBeGreaterThan(0);
  });

  it('uses a known policy on every row', () => {
    for (const r of rows()) expect(POLICIES, r.id).toContain(r.policy);
  });

  it('has a row for every registered tool', () => {
    const t = tools();
    expect(t.length).toBeGreaterThan(0);
    const legacy = rows().map((r) => r.legacy);
    for (const name of t) expect(legacy.some((l) => l.includes(name)), name).toBe(true);
  });

  it('has unique, well-formed ids', () => {
    const ids = rows().map((r) => r.id);
    expect(new Set(ids).size).toBe(ids.length);
    for (const id of ids) expect(id).toMatch(/^[A-Z]+-[A-Z0-9-]+-\d{3}$/);
  });
});

describe('fixtures', () => {
  it('has at least one fixture', () => {
    expect(fixtures().length).toBeGreaterThan(0);
  });

  it('links every row to an existing fixture or a stated reason', () => {
    const have = new Set(fixtures().map((f) => f.id));
    for (const r of rows()) {
      expect(have.has(r.test) || r.test.startsWith('none — '), r.id).toBe(true);
    }
  });

  it('pins every fixture to the baseline SHA and its filename', () => {
    const p = pin();
    for (const f of fixtures()) {
      expect(f.pinned_sha, f.file).toBe(p);
      expect(f.id, f.file).toBe(basename(f.file, '.json'));
    }
  });
});

describe('citations', () => {
  const git = (...args: string[]): { status: number | null; stdout: string } => {
    const r = spawnSync('git', args, { cwd: ROOT, encoding: 'utf8', maxBuffer: 1 << 26, env: { ...process.env, GIT_LITERAL_PATHSPECS: '1' } });
    return { status: r.status, stdout: r.stdout };
  };
  const docs = (): string[] => [
    ...readdirSync(join(ROOT, 'migration')).filter((f) => f.endsWith('.md')).map((f) => `migration/${f}`),
    ...readdirSync(join(ROOT, 'docs/adr')).filter((f) => f.endsWith('.md')).map((f) => `docs/adr/${f}`),
  ];

  it('keeps every file:line citation inside the file at the pin', () => {
    const p = pin();
    const lines = new Map<string, number | null>();
    const count = (path: string): number | null => {
      if (!lines.has(path)) {
        const { status, stdout: text } = git('show', `${p}:${path}`);
        lines.set(path, status === 0 ? text.split('\n').length - (text.endsWith('\n') ? 1 : 0) : null);
      }
      return lines.get(path) ?? null;
    };
    const bad: string[] = [];
    for (const doc of docs()) {
      for (const m of read(doc).matchAll(/(?<![\w./-])((?:src|hooks|seed|test|docs)\/[\w./-]*\w|package\.json|LICENSE):(\d+(?:[-,]\d+)*)/g)) {
        const max = count(m[1] as string);
        if (max === null) {
          bad.push(`${doc}: ${m[0]} (not readable at the pin)`);
          continue;
        }
        for (const n of (m[2] as string).split(/[-,]/).map(Number)) if (n < 1 || n > max) bad.push(`${doc}: ${m[0]} (file has ${max} lines)`);
      }
    }
    expect(bad).toEqual([]);
  });
});

describe('benchmarks', () => {
  interface Stat {
    unit: string;
    n: number;
    median: number;
    p95: number;
  }
  interface Results {
    v1_commit: string;
    v2_commit: string;
    env: { cpu?: string; os?: string };
    fixture_seed_commit: string;
    metrics: Record<string, Record<string, Stat | undefined> | undefined>;
  }
  const METRICS = ['cli_cold', 'cli_warm', 'mcp_init', 'context_lookup', 'mutation', 'hook_allow', 'hook_deny', 'idle_rss', 'peak_rss', 'idle_cpu', 'binary_size', 'installed_size'];
  const results = (): Results => JSON.parse(read('migration/bench/results.json')) as Results;
  const stat = (version: string, m: string): Stat => {
    const s = results().metrics[version]?.[m];
    expect(s, `${version}.${m}`).toBeDefined();
    return s as Stat;
  };

  it('results name both commits, the machine and the fixture', () => {
    const r = results();
    for (const id of [r.v1_commit, r.v2_commit, r.fixture_seed_commit]) expect(id).toMatch(/^[0-9a-f]{40}$/);
    expect(r.env.cpu).toBeTruthy();
    expect(r.env.os).toBeTruthy();
  });

  it('has every metric for both versions', () => {
    for (const version of ['v1', 'v2']) {
      for (const m of METRICS) {
        const s = stat(version, m);
        expect(s.n, `${version}.${m}`).toBeGreaterThan(0);
        expect(Number.isFinite(s.median) && Number.isFinite(s.p95), `${version}.${m}`).toBe(true);
        if (m.endsWith('_size')) expect(s.median, `${version}.${m}`).toBe(s.p95);
      }
    }
  });

  it('report rows match results and flag medians over 20%', () => {
    const report = read('migration/benchmarks.md');
    const block = /<!-- bench:start -->([\s\S]*?)<!-- bench:end -->/.exec(report)?.[1] ?? '';
    for (const m of METRICS) {
      const a = stat('v1', m);
      const b = stat('v2', m);
      const flag = b.median > 1.2 * a.median ? 'over 20%' : 'ok';
      const rows = block.split('\n').filter((l) => l.startsWith(`| ${m} |`));
      expect(rows, m).toEqual([`| ${m} | ${a.median} | ${a.p95} | ${b.median} | ${b.p95} | ${flag} |`]);
    }
    expect(report).toContain(results().v1_commit);
    expect(report).toContain(results().v2_commit);
  });
});

describe('compatibility links', () => {
  const exceptions = (): string[] => {
    const section = /^## Approved exceptions\s*$([\s\S]*?)(?=^## |(?![\s\S]))/m.exec(read('migration/compatibility.md'))?.[1] ?? '';
    return [...section.matchAll(/^- ([A-Z]+-[A-Z0-9-]+-\d{3}):/gm)].map((m) => m[1] as string);
  };
  const citedPaths = (r: Row): string[] => [...r.test.matchAll(/\b((?:test|tests|src)\/[\w./-]+\.(?:ts|rs))/g)].map((m) => (m[1] as string).replace(/^test\//, 'legacy/test/'));

  it('every row names a fixture, an existing test path or an approved exception', () => {
    const have = new Set(fixtures().map((f) => f.id));
    const ex = exceptions();
    for (const r of rows()) {
      const linked =
        have.has(r.test) || (r.test.startsWith('none — ') && citedPaths(r).some((p) => existsSync(join(ROOT, p))));
      expect(linked || ex.includes(r.id), r.id).toBe(true);
    }
  });

  it('every not-fixtured row is an approved exception', () => {
    const ex = exceptions();
    for (const r of rows().filter((x) => x.status === 'not fixtured')) expect(ex, r.id).toContain(r.id);
  });

  it('every exception id is a real row', () => {
    const ids = rows().map((r) => r.id);
    for (const id of exceptions()) expect(ids, id).toContain(id);
  });
});

describe('golden', () => {
  it('golden: no workflow reads secrets', () => {
    for (const f of ['.github/workflows/ci.yml', '.github/workflows/release.yml']) {
      expect(read(f), f).not.toMatch(/secrets\./);
    }
  });

  it('golden: checklist covers the runtime-spec steps and the claim race', () => {
    const t = read('migration/golden-scenario.md');
    for (let i = 1; i <= 8; i++) expect(t, `Step ${i}`).toMatch(new RegExp(`^### Step ${i}\\b`, 'm'));
    expect(t).toContain('claim-race.sh');
    expect(t).toContain('Authorization:');
  });
});

describe('rehearsal', () => {
  it('rehearsal log proves unchanged install, migration, rollback and a working legacy client', () => {
    const log = read('migration/evidence/rehearsal.log');
    const lines = log.trimEnd().split('\n').map((l) => l.replace(/^\[[^\]]+\] /, ''));
    for (const line of [
      'install: data unchanged',
      'migrate: context_version 2',
      'old client: WROTE (accepted risk R-17)',
      'rollback: tree restored',
      'legacy client: WROTE and pushed',
    ]) {
      expect(lines).toContain(line);
    }
    expect(lines.at(-1)).toBe('rehearsal: ok');
    expect(log).toMatch(/^\[[^\]]+\] install: hive \S+ sha256 [0-9a-f]{64}$/m);
    expect(log).toMatch(/^\[[^\]]+\] source commit [0-9a-f]{40}$/m);
    expect(log).toMatch(/^\[[^\]]+\] plan [0-9a-f]+$/m);
    expect(log).not.toMatch(/\/home\/|\/tmp\//);
  });
});

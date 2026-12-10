import { spawnSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { basename, join } from 'node:path';
import { describe, expect, it } from 'vitest';

const ROOT = join(import.meta.dirname, '..');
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
  [...read('src/mcp.ts').matchAll(/registerTool\(\s*'(hive_\w+)'/g)].map((m) => m[1] as string);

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

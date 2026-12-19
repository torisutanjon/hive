import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, existsSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, test } from 'vitest';
import { checkOrigin, createRepo, type Repo } from '../src/repo.ts';

const ada = { name: 'Ada', email: 'ada@example.com' };
const bob = { name: 'Bob', email: 'bob@example.com' };
const sha = (s: string): string => createHash('sha256').update(Buffer.from(s)).digest('hex');
const run = (cwd: string, ...args: string[]): string =>
  execFileSync('git', args, { cwd, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });

let tmp = '';
let remote = '';
let A = '';
let B = '';
let a: Repo;
let b: Repo;
const onOrigin = (...args: string[]): string => run(tmp, '--git-dir', remote, ...args);

beforeEach(() => {
  tmp = mkdtempSync(join(tmpdir(), 'hive-sync-'));
  const w = join(tmp, 'w');
  remote = join(tmp, 'remote.git');
  A = join(tmp, 'A');
  B = join(tmp, 'B');
  run(tmp, 'init', '-q', '-b', 'main', w);
  writeFileSync(join(w, 'a.md'), 'one\n');
  run(w, 'add', '-A');
  run(w, '-c', 'user.name=Seed', '-c', 'user.email=seed@x', '-c', 'commit.gpgsign=false', 'commit', '-qm', 'init');
  run(tmp, 'init', '-q', '--bare', '-b', 'main', remote);
  run(w, 'remote', 'add', 'origin', remote);
  run(w, 'push', '-q', 'origin', 'main');
  run(tmp, 'clone', '-q', remote, A);
  run(tmp, 'clone', '-q', remote, B);
  a = createRepo(A, { pullTtlMs: 0 });
  b = createRepo(B, { pullTtlMs: 0 });
});
afterEach(() => {
  rmSync(tmp, { recursive: true, force: true });
});

describe('sync with origin', () => {
  test('concurrent tickets from two clones get distinct numbers', async () => {
    const [x, y] = await Promise.all([a.newTicket('HIVE', 'one', ada), b.newTicket('HIVE', 'two', bob)]);
    expect([x.key, y.key].sort()).toEqual(['HIVE-001', 'HIVE-002']);
    const files = onOrigin('ls-tree', '--name-only', 'main', 'tickets/').split('\n').filter(Boolean);
    expect(files).toEqual(['tickets/HIVE-001.md', 'tickets/HIVE-002.md']);
  });

  test('concurrent creates of one path: exactly one wins', async () => {
    const res = await Promise.allSettled([
      a.write('claims/rollbar-7.md', 'by: ada\n', 'claim', ada),
      b.write('claims/rollbar-7.md', 'by: bob\n', 'claim', bob),
    ]);
    const won = res.filter((r) => r.status === 'fulfilled');
    const lost = res.filter((r): r is PromiseRejectedResult => r.status === 'rejected');
    expect(won).toHaveLength(1);
    expect(lost).toHaveLength(1);
    expect(String(lost[0].reason.message)).toMatch(/exists/);
    const winner = res[0].status === 'fulfilled' ? 'by: ada\n' : 'by: bob\n';
    expect(onOrigin('show', 'main:claims/rollbar-7.md')).toBe(winner);
  });

  test('stale base is rejected after pulling the other clone', async () => {
    await a.write('a.md', 'two\n', 'edit', ada, sha('one\n'));
    await expect(b.write('a.md', 'three\n', 'edit', bob, sha('one\n'))).rejects.toThrow(/changed since base/);
    expect(onOrigin('show', 'main:a.md')).toBe('two\n');
  });

  test('write lands on origin', async () => {
    await a.write('n.md', 'n\n', 'add', ada);
    expect(run(A, 'rev-parse', 'HEAD').trim()).toBe(onOrigin('rev-parse', 'main').trim());
  });

  test('unreachable origin leaves nothing written', async () => {
    const head = run(A, 'rev-parse', 'HEAD');
    run(A, 'remote', 'set-url', 'origin', join(tmp, 'nope.git'));
    await expect(a.write('x.md', 'x\n', 'm', ada)).rejects.toThrow(/can't reach origin/);
    expect(run(A, 'rev-parse', 'HEAD')).toBe(head);
    expect(existsSync(join(A, 'x.md'))).toBe(false);
  });

  test('always-rejected push gives busy and rolls back', async () => {
    const hook = join(remote, 'hooks', 'pre-receive');
    writeFileSync(hook, '#!/bin/sh\nexit 1\n');
    chmodSync(hook, 0o755);
    await expect(a.write('x.md', 'x\n', 'm', ada)).rejects.toThrow(/busy/);
    expect(run(A, 'rev-parse', 'HEAD')).toBe(run(A, 'rev-parse', 'origin/main'));
  });

  test('diverged clone is reported and rebase aborted', async () => {
    await b.write('a.md', 'bee\n', 'edit', bob, sha('one\n'));
    writeFileSync(join(A, 'a.md'), 'ay\n');
    await expect(a.write('y.md', 'y\n', 'm', ada)).rejects.toThrow(/diverged/);
    expect(existsSync(join(A, '.git', 'rebase-merge'))).toBe(false);
    expect(existsSync(join(A, '.git', 'rebase-apply'))).toBe(false);
  });

  test('shared reports whether there is an origin', async () => {
    expect(await a.shared()).toBe(true);
    const d = join(tmp, 'plain');
    run(tmp, 'init', '-q', d);
    expect(await createRepo(d).shared()).toBe(false);
  });

  test('refresh pulls other clones changes', async () => {
    await b.write('z.md', 'z\n', 'm', bob);
    await a.refresh();
    expect(existsSync(join(A, 'z.md'))).toBe(true);
  });

  test('default TTL skips a second pull', async () => {
    const c = createRepo(A);
    await b.write('z1.md', '1\n', 'm', bob);
    await c.refresh();
    expect(existsSync(join(A, 'z1.md'))).toBe(true);
    await b.write('z2.md', '2\n', 'm', bob);
    await c.refresh();
    expect(existsSync(join(A, 'z2.md'))).toBe(false);
  });
});

describe('checkOrigin', () => {
  test('reachable origin', async () => {
    expect(await checkOrigin(A)).toBeNull();
  });

  test('no remote', async () => {
    const d = join(tmp, 'plain');
    run(tmp, 'init', '-q', d);
    expect(await checkOrigin(d)).toBeNull();
  });

  test('unreachable origin', async () => {
    run(A, 'remote', 'set-url', 'origin', join(tmp, 'nope.git'));
    expect(await checkOrigin(A)).toMatch(/cannot reach/);
  });
});

describe('schema 2 guard (HIVE-033)', () => {
  const SCHEMA2 = 'context repo uses Hive schema 2; upgrade Hive';
  const mark = (dir: string): void => {
    writeFileSync(join(dir, 'schema.json'), '{"schema_version":2}\n');
    run(dir, 'add', '-A');
    run(dir, '-c', 'user.name=Mig', '-c', 'user.email=mig@x', '-c', 'commit.gpgsign=false', 'commit', '-qm', 'migrate');
  };
  const markOrigin = (): void => {
    mark(B);
    run(B, 'push', '-q', 'origin', 'main');
  };
  const local = (dir: string): string[] => [
    run(dir, 'rev-parse', 'HEAD'),
    run(dir, 'status', '--porcelain'),
    run(dir, 'for-each-ref', 'refs/heads'),
  ];
  // A has one uncommitted manual edit: a refused write must not commit it.
  const refusesEveryWrite = async (): Promise<void> => {
    writeFileSync(join(A, 'manual.md'), 'manual\n');
    const before = local(A);
    const tip = onOrigin('rev-parse', 'main');
    const head = run(A, 'rev-parse', 'HEAD').trim();
    for (const op of [
      () => a.write('b.md', 'b\n', 'add b', ada),
      () => a.delete('a.md', 'rm a', ada),
      () => a.newTicket('HIVE', 't', ada),
      () => a.revert(head, ada),
    ]) {
      await expect(op()).rejects.toThrow(SCHEMA2);
      expect(local(A)).toEqual(before);
      expect(onOrigin('rev-parse', 'main')).toBe(tip);
    }
  };

  test('a stale clone refuses every write over a schema-2 origin', async () => {
    markOrigin();
    await refusesEveryWrite();
  });

  test('a clone that already pulled the marker refuses', async () => {
    markOrigin();
    run(A, 'pull', '-q', '--rebase', 'origin', 'main');
    await refusesEveryWrite();
  });

  test('a local-only marked repo refuses', async () => {
    const solo = join(tmp, 'solo');
    run(tmp, 'init', '-q', '-b', 'main', solo);
    mark(solo);
    writeFileSync(join(solo, 'manual.md'), 'manual\n');
    const before = local(solo);
    await expect(createRepo(solo).write('b.md', 'b\n', 'add b', ada)).rejects.toThrow(SCHEMA2);
    expect(local(solo)).toEqual(before);
  });

  test('refresh skips a schema-2 origin and commits nothing', async () => {
    markOrigin();
    writeFileSync(join(A, 'manual.md'), 'manual\n');
    const before = local(A);
    const tip = onOrigin('rev-parse', 'main');
    await expect(a.refresh()).resolves.toBeUndefined();
    expect(local(A)).toEqual(before);
    expect(onOrigin('rev-parse', 'main')).toBe(tip);
  });
});

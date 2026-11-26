import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync } from 'node:fs';
import { expect, test } from 'vitest';

test('AC1 the package builds and the CLI prints usage', () => {
  execFileSync('yarn', ['build'], { encoding: 'utf8', stdio: 'pipe' });
  const out = execFileSync(process.execPath, ['dist/cli.js', '--help'], { encoding: 'utf8' });
  expect(out).toContain('hive-collab-context <ssh-url>');
  expect(out).toContain('start');
}, 120_000);

test('AC1 package.json publishes hive-collab-context', () => {
  const pkg = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8')) as { name: string; bin: Record<string, string>; files: string[] };
  expect(pkg.name).toBe('hive-collab-context');
  expect(pkg.bin['hive-collab-context']).toBe('dist/cli.js');
  expect(pkg.files).toEqual(expect.arrayContaining(['dist', 'seed']));
});

test('HIVE-018 the package ships the tier guard', () => {
  const pkg = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8')) as { files: string[] };
  expect(pkg.files).toContain('hooks');
  expect(existsSync(new URL('../hooks/guard.mjs', import.meta.url))).toBe(true);
});

test('HIVE-023 AC1 package.json carries MIT metadata and the repo LICENSE', () => {
  const pkg = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8')) as { license?: string; repository?: unknown; description?: string; keywords?: string[] };
  expect(pkg.license).toBe('MIT');
  expect(JSON.stringify(pkg.repository)).toContain('torisutanjon/hive');
  expect(typeof pkg.description === 'string' && pkg.description.length > 0).toBe(true);
  expect(Array.isArray(pkg.keywords) && pkg.keywords.length > 0).toBe(true);
  const license = readFileSync(new URL('../LICENSE', import.meta.url), 'utf8');
  expect(license).toContain('MIT License');
  expect(license).toContain('Copyright (c) 2026 Tristan John Girao');
});

test('HIVE-023 AC2 the tarball ships only the CLI, the tracked assets and the docs', () => {
  const out = execFileSync('npm', ['pack', '--dry-run', '--json', '--ignore-scripts'], { encoding: 'utf8', stdio: 'pipe' });
  const paths = (JSON.parse(out) as Array<{ files: Array<{ path: string }> }>)[0].files.map((f) => f.path).sort();
  expect(paths).toEqual(expect.arrayContaining(['dist/cli.js', 'hooks/guard.mjs', 'LICENSE', 'README.md', 'package.json']));
  const tracked = execFileSync('git', ['ls-files', 'hooks', 'seed'], { encoding: 'utf8' }).split('\n').map((s) => s.trim()).filter(Boolean).sort();
  expect(paths.filter((p) => /^(hooks|seed)\//.test(p))).toEqual(tracked);
  const built = execFileSync('git', ['ls-files', 'src'], { encoding: 'utf8' }).split('\n').map((s) => s.trim()).filter(Boolean).map((s) => s.replace(/^src\//, 'dist/').replace(/\.ts$/, '.js')).sort();
  expect(paths.filter((p) => p.startsWith('dist/'))).toEqual(built);
  expect(paths.filter((p) => /(^|\/)(\.env[^/]*|\.npmrc|id_[a-z0-9]+|[^/]*\.(pem|key|p12))$|credential/i.test(p))).toEqual([]);
  expect(paths.filter((p) => !/^(dist|hooks|seed)\//.test(p))).toEqual(['LICENSE', 'README.md', 'package.json']);
}, 120_000);

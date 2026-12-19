import { spawnSync } from 'node:child_process';
import { copyFileSync, mkdirSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { parse } from 'yaml';
import { describe, expect, test } from 'vitest';
import { DESC, ESCALATION_DESC, guardCommand, HANDS, PROVIDERS, TIER_RULES, type FileSpec, type Provider } from '../src/tiers.ts';

const [claude, codex] = PROVIDERS as [Provider, Provider];
const spec = (p: Provider, rel: string, guard: string | null = "node '/h/.hive/bin/guard.mjs' t", failClosed = false): FileSpec => {
  const f = p.files({ home: '/h', guard, failClosed }).find((x) => x.rel === rel);
  if (!f) throw new Error(`no ${rel}`);
  return f;
};

const GUARD = "node '/h/.hive/bin/guard.mjs' t";
const MATCHER = 'Edit|Write|NotebookEdit|MultiEdit|Bash|PowerShell|Monitor';
const OLD = 'Edit|Write|NotebookEdit|MultiEdit|Bash';

describe('claude files', () => {
  test('hands agents carry the aliases', () => {
    expect(spec(claude, '.claude/agents/hands-careful.md').next('')).toMatch(/^---\nname: hands-careful\ndescription: .+\nmodel: sonnet\n---\n/);
    expect(spec(claude, '.claude/agents/hands-mechanical.md').next('')).toContain('model: haiku');
    expect(spec(claude, '.claude/agents/hands-careful.md').owned?.('my own agent')).toBe(false);
  });

  test('front matter is valid YAML even with colons in the description', () => {
    for (const [t, m] of [['careful', 'sonnet'], ['mechanical', 'haiku']] as const) {
      const text = spec(claude, `.claude/agents/hands-${t}.md`).next('');
      const fm = parse(/^---\n([\s\S]*?)\n---\n/.exec(text)?.[1] ?? '') as Record<string, string>;
      expect(fm).toEqual({ name: `hands-${t}`, description: DESC[t], model: m });
    }
  });

  test('settings merge pins sonnet (overwrites a v1 opus), keeps other keys, no duplicate hook', () => {
    const f = spec(claude, '.claude/settings.local.json');
    const cur = JSON.stringify({ permissions: { allow: ['x'] }, model: 'opus', hooks: { PreToolUse: [{ matcher: 'Bash', hooks: [{ type: 'command', command: 'foreign' }] }] } });
    const out = JSON.parse(f.next(cur)) as { permissions: unknown; model: string; hooks: { PreToolUse: Array<{ hooks: Array<{ command: string }> }> } };
    expect(out.permissions).toEqual({ allow: ['x'] });
    expect(out.model).toBe('sonnet');
    expect(out.hooks.PreToolUse.map((e) => e.hooks[0]?.command)).toEqual(['foreign', "node '/h/.hive/bin/guard.mjs' t"]);
    const again = f.next(f.next(cur));
    expect(again).toBe(f.next(cur));
    expect(f.next('')).toContain('"model": "sonnet"');
  });

  test('generated hook has the full matcher, and onFailure block only when failClosed', () => {
    const hook = (failClosed: boolean): unknown => (JSON.parse(spec(claude, '.claude/settings.local.json', GUARD, failClosed).next('')) as { hooks: { PreToolUse: unknown[] } }).hooks.PreToolUse;
    expect(hook(true)).toEqual([{ matcher: MATCHER, hooks: [{ type: 'command', command: GUARD, onFailure: 'block' }] }]);
    expect(hook(false)).toEqual([{ matcher: MATCHER, hooks: [{ type: 'command', command: GUARD }] }]);
  });

  test('upgrade from the HIVE-036 state: one Hive hook, foreign kept in the shared entry, idempotent', () => {
    const f = spec(claude, '.claude/settings.local.json', GUARD, true);
    const foreign = { type: 'command', command: 'foreign' };
    const cur = JSON.stringify({ hooks: { PreToolUse: [{ matcher: OLD, hooks: [foreign, { type: 'command', command: GUARD }] }] } });
    const out = f.next(cur);
    expect((JSON.parse(out) as { hooks: { PreToolUse: unknown[] } }).hooks.PreToolUse).toEqual([
      { matcher: OLD, hooks: [foreign] },
      { matcher: MATCHER, hooks: [{ type: 'command', command: GUARD, onFailure: 'block' }] },
    ]);
    expect(f.next(out)).toBe(out);
  });

  test('same command and matcher but no onFailure gains it; failClosed false removes it', () => {
    const on = spec(claude, '.claude/settings.local.json', GUARD, true);
    const off = spec(claude, '.claude/settings.local.json', GUARD, false);
    const plain = JSON.stringify({ hooks: { PreToolUse: [{ matcher: MATCHER, hooks: [{ type: 'command', command: GUARD }] }] } });
    const gained = on.next(plain);
    expect(gained).toContain('"onFailure": "block"');
    expect(gained.match(/guard\.mjs/g)).toHaveLength(1);
    const dropped = off.next(gained);
    expect(dropped).not.toContain('onFailure');
    expect(dropped.match(/guard\.mjs/g)).toHaveLength(1);
  });

  test('no guard: model only; invalid JSON is not owned and stays unchanged', () => {
    const f = spec(claude, '.claude/settings.local.json', null);
    expect(JSON.parse(f.next(''))).toEqual({ model: 'sonnet' });
    expect(f.owned?.('{nope')).toBe(false);
    expect(f.next('{nope')).toBe('{nope');
  });
});

describe('codex files', () => {
  test('agents toml', () => {
    const t = spec(codex, '.codex/agents/hands-careful.toml').next('');
    expect(t.split('\n')[0]).toMatch(/^# hive:/);
    expect(t).toContain('name = "hands-careful"');
    expect(t).toContain('model = "gpt-6.1-terra"');
    expect(t).toContain('developer_instructions = """');
    expect(spec(codex, '.codex/agents/hands-mechanical.toml').next('')).toContain('model = "gpt-6-luna"');
    expect(spec(codex, '.codex/agents/hands-careful.toml').owned?.('name = "mine"\n')).toBe(false);
  });

  test('config.toml pins the brain model: replaces a top-level model line, else prepends', () => {
    const f = spec(codex, '.codex/config.toml');
    expect(f.next('')).toBe('model = "gpt-6.1-terra"\n');
    expect(f.next('[a]\nx = 1\n')).toBe('model = "gpt-6.1-terra"\n[a]\nx = 1\n');
    expect(f.next('a = 1\nmodel = "gpt-6.2-sol"\nb = 2\n[a]\n')).toBe('a = 1\nmodel = "gpt-6.1-terra"\nb = 2\n[a]\n');
    expect(f.next('[a]\nmodel = "x"\n')).toContain('model = "gpt-6.1-terra"\n[a]');
  });

  test('hooks.json merge keeps entries, no duplicate; absent without guard', () => {
    const f = spec(codex, '.codex/hooks.json');
    const cur = JSON.stringify({ hooks: { PreToolUse: [{ matcher: 'x', hooks: [] }], Stop: [] } });
    const out = JSON.parse(f.next(cur)) as { hooks: { PreToolUse: Array<{ matcher: string }>; Stop: unknown[] } };
    expect(out.hooks.PreToolUse.map((e) => e.matcher)).toEqual(['x', '^(Bash|apply_patch)$']);
    expect(out.hooks.Stop).toEqual([]);
    expect(f.next(f.next(cur))).toBe(f.next(cur));
    expect(codex.files({ home: '/h', guard: null, failClosed: false }).some((x) => x.rel === '.codex/hooks.json')).toBe(false);
  });
});

test('guard commands', () => {
  expect(guardCommand(claude, '/h')).toBe("node '/h/.hive/bin/guard.mjs' claude hands-careful,hands-mechanical");
  expect(guardCommand(codex, '/h')).toBe("node '/h/.hive/bin/guard.mjs' codex hands-careful,hands-mechanical");
  expect(guardCommand(claude, '/a b')).toBe("node '/a b/.hive/bin/guard.mjs' claude hands-careful,hands-mechanical");
  expect(HANDS).toEqual(['hands-careful', 'hands-mechanical']);
});

const NEW = "node '/h/.hive/bin/guard.mjs' codex hands-careful,hands-mechanical";
const V1 = "node '/h/.hive/bin/guard.mjs' codex gpt-6.1-terra,gpt-6-luna";
type Pre = { hooks: { PreToolUse: Array<{ matcher: string; hooks: Array<{ command: string }> }> } };
const staleInput = (stale: string): string =>
  JSON.stringify({ hooks: { PreToolUse: [{ matcher: 'm', hooks: [{ type: 'command', command: stale }] }, { matcher: 'x', hooks: [] }, { matcher: 'y', hooks: [{ type: 'command', command: 'foreign' }] }] } });
const checkSetGuard = (f: FileSpec, stale: string, cmd: string): void => {
  const out = JSON.parse(f.next(staleInput(stale))) as Pre;
  const cmds = out.hooks.PreToolUse.flatMap((e) => e.hooks.map((h) => h.command));
  expect(cmds).toEqual(['foreign', cmd]);
  expect(out.hooks.PreToolUse.some((e) => e.matcher === 'x')).toBe(true);
  expect(f.next(f.next(staleInput(stale)))).toBe(f.next(staleInput(stale)));
};

test('setGuard replaces a stale Hive guard once, keeps foreign and empty entries (codex)', () => {
  checkSetGuard(spec(codex, '.codex/hooks.json', NEW), V1, NEW);
});

test('setGuard replaces a stale Hive guard once, keeps foreign and empty entries (claude)', () => {
  const stale = "node '/h/.hive/bin/guard.mjs' claude old,list";
  const cmd = "node '/h/.hive/bin/guard.mjs' claude hands-careful,hands-mechanical";
  checkSetGuard(spec(claude, '.claude/settings.local.json', cmd), stale, cmd);
});

const hiveCmds = (f: FileSpec, input: unknown): Array<[string, string]> =>
  (JSON.parse(f.next(JSON.stringify(input))) as Pre).hooks.PreToolUse.flatMap((e) => e.hooks.map((h): [string, string] => [e.matcher, h.command]));
const hook = (command: string): object => ({ type: 'command', command });

describe.each([
  ['claude', claude, '.claude/settings.local.json', 'Edit|Write|NotebookEdit|MultiEdit|Bash|PowerShell|Monitor', "node '/h/.hive/bin/guard.mjs' claude hands-careful,hands-mechanical"],
  ['codex', codex, '.codex/hooks.json', '^(Bash|apply_patch)$', NEW],
] as const)('setGuard matcher and duplicates (%s)', (_n, p, rel, matcher, cmd) => {
  const f = spec(p, rel, cmd);
  test('a duplicate current command collapses to one; second run is a no-op', () => {
    const input = { hooks: { PreToolUse: [{ matcher, hooks: [hook(cmd)] }, { matcher, hooks: [hook(cmd)] }] } };
    expect(hiveCmds(f, input)).toEqual([[matcher, cmd]]);
    const once = f.next(JSON.stringify(input));
    expect(f.next(once)).toBe(once);
  });
  test('the current command under a narrower matcher is moved to the right one; foreign hook kept', () => {
    const input = { hooks: { PreToolUse: [{ matcher: 'Bash', hooks: [hook('foreign'), hook(cmd)] }] } };
    expect(hiveCmds(f, input)).toEqual([['Bash', 'foreign'], [matcher, cmd]]);
    const once = f.next(JSON.stringify(input));
    expect(f.next(once)).toBe(once);
  });
});

describe('escalation agents', () => {
  test('brain-opus.md', () => {
    const f = spec(claude, '.claude/agents/brain-opus.md');
    const text = f.next('');
    const fm = parse(/^---\n([\s\S]*?)\n---\n/.exec(text)?.[1] ?? '') as Record<string, string>;
    expect(fm).toEqual({ name: 'brain-opus', description: ESCALATION_DESC, model: 'opus' });
    expect(text).toContain('DO NOT');
    expect(text).toMatch(/edit/);
    expect(text).toContain('Dispatches');
    expect(f.owned?.('---\nname: brain-opus\n---\nmine')).toBe(false);
    expect(f.owned?.(text)).toBe(true);
  });

  test('brain-sol.toml', () => {
    const f = spec(codex, '.codex/agents/brain-sol.toml');
    const t = f.next('');
    expect(t.split('\n')[0]).toMatch(/^# hive:/);
    expect(t).toContain('name = "brain-sol"');
    expect(t).toContain('model = "gpt-6.2-sol"');
    expect(t).not.toContain('\\');
    expect(t.split('"' + '""').length - 1).toBe(2);
    expect(f.owned?.('name = "x"')).toBe(false);
    expect(f.owned?.(t)).toBe(true);
  });
});

test('tier rules state the model call and escalation triggers', () => {
  expect(TIER_RULES).toContain('`Model: <default> — routine`');
  expect(TIER_RULES).toContain('`Model: <strong> — <reason>`');
  for (const re of [/security, auth or secrets/, /SQL migrations or DB functions/, /new feature design or a changed shared interface/, /across repos/, /one quick look/, /below 75%/]) {
    expect(TIER_RULES).toMatch(re);
  }
});

test('tier rules name no model or provider', () => {
  expect(TIER_RULES).not.toMatch(/opus|sonnet|haiku|gpt-|claude|codex|fable|astra/i);
});

test('a hostile home path is single-quoted and still runs', () => {
  const root = mkdtempSync(join(tmpdir(), 'hive-q-'));
  try {
    const home = join(root, "a b$(x)'c");
    mkdirSync(join(home, '.hive/bin'), { recursive: true });
    copyFileSync('hooks/guard.mjs', join(home, '.hive/bin/guard.mjs'));
    const cmd = guardCommand(claude, home);
    const quoted = `'${join(home, '.hive/bin/guard.mjs').replace(/'/g, "'\\''")}'`;
    expect(cmd).toContain(quoted);
    const r = spawnSync('/bin/sh', ['-c', cmd], { input: '{"tool_name":"Read"}', encoding: 'utf8' });
    expect([r.status, r.stderr]).toEqual([0, '']);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

import { spawnSync } from 'node:child_process';
import { describe, expect, test } from 'vitest';
// @ts-expect-error plain JS module with JSDoc, no declaration file
import { decide, readOnly } from '../hooks/guard.mjs';

const HANDS = ['hands-careful', 'hands-mechanical'];
const claude = (tool_name: string, extra: object = {}): unknown => ({ tool_name, ...extra });
const codex = (tool_name: string, tool_input: object, extra: object = {}): unknown => ({
  cwd: '/p',
  hook_event_name: 'PreToolUse',
  model: 'gpt-6.1-terra',
  permission_mode: 'default',
  session_id: 's',
  tool_input,
  tool_name,
  tool_use_id: 't',
  transcript_path: null,
  turn_id: 'u',
  ...extra,
});
const bash = (command: string, extra: object = {}): unknown => ({ tool_name: 'Bash', tool_input: { command }, ...extra });
const brainBoth = (cmd: string, want: 'allow' | 'deny'): Array<[string, 'claude' | 'codex', unknown, 'allow' | 'deny']> => [
  [`claude brain ${cmd}`, 'claude', bash(cmd), want],
  [`codex brain ${cmd}`, 'codex', codex('Bash', { command: cmd }), want],
];

const rows: Array<[string, 'claude' | 'codex', unknown, 'allow' | 'deny']> = [
  ['claude Read', 'claude', claude('Read'), 'allow'],
  ['claude Edit brain', 'claude', claude('Edit'), 'deny'],
  ['claude Write brain', 'claude', claude('Write'), 'deny'],
  ['claude NotebookEdit brain', 'claude', claude('NotebookEdit'), 'deny'],
  ['claude MultiEdit brain', 'claude', claude('MultiEdit'), 'deny'],
  ['claude Edit careful hand', 'claude', claude('Edit', { agent_type: 'hands-careful' }), 'allow'],
  ['claude Bash mechanical hand rm', 'claude', bash('rm -rf x', { agent_type: 'hands-mechanical' }), 'allow'],
  ['claude Edit other agent', 'claude', claude('Edit', { agent_type: 'Explore' }), 'deny'],
  ['git status', 'claude', bash('git status'), 'allow'],
  ['git log -5', 'claude', bash('git log --oneline -5'), 'allow'],
  ['git diff piped to head', 'claude', bash('git diff | head -20'), 'allow'],
  ['git branch --list', 'claude', bash('git branch --list'), 'allow'],
  ['git commit', 'claude', bash('git commit -m x'), 'deny'],
  ['git branch -D', 'claude', bash('git branch -D x'), 'deny'],
  ['git branch new', 'claude', bash('git branch newbranch'), 'deny'],
  ['git diff --output', 'claude', bash('git diff --output=out.txt'), 'deny'],
  ['rm -rf', 'claude', bash('rm -rf x'), 'deny'],
  ['ls && rm', 'claude', bash('ls && rm x'), 'deny'],
  ['ls; rm', 'claude', bash('ls; rm x'), 'deny'],
  ['ls || rm', 'claude', bash('ls || rm x'), 'deny'],
  ['ls | xargs rm', 'claude', bash('ls | xargs rm'), 'deny'],
  ['ls newline rm', 'claude', bash('ls\nrm x'), 'deny'],
  ['redirect', 'claude', bash('cat a > b'), 'deny'],
  ['append', 'claude', bash('echo hi >> b'), 'deny'],
  ['command substitution', 'claude', bash('echo $(rm x)'), 'deny'],
  ['backticks', 'claude', bash('echo `rm x`'), 'deny'],
  ['find -delete', 'claude', bash('find . -delete'), 'deny'],
  ['find -exec', 'claude', bash('find . -exec rm {} +'), 'deny'],
  ['find -name', 'claude', bash('find . -name x.ts'), 'allow'],
  ['find quoted -delete', 'claude', bash('find . "-delete"'), 'deny'],
  ['find quoted -exec', 'claude', bash("find . '-exec' rm {} ;"), 'deny'],
  ['rg --pre', 'claude', bash('rg --pre=sh x'), 'deny'],
  ['git log --output', 'claude', bash('git log --output=x'), 'deny'],
  ['backslash', 'claude', bash('ls \\-la'), 'deny'],
  ['dollar var', 'claude', bash('echo $HOME'), 'deny'],
  ['brace', 'claude', bash('echo {a,b}'), 'deny'],
  ['grep -rn', 'claude', bash('grep -rn foo src'), 'allow'],
  ['yarn test', 'claude', bash('yarn test'), 'allow'],
  ['yarn type-check', 'claude', bash('yarn type-check'), 'allow'],
  ['yarn add', 'claude', bash('yarn add x'), 'deny'],
  ['npm test', 'claude', bash('npm test'), 'allow'],
  ['node --test', 'claude', bash('node --test'), 'allow'],
  ['sed -i', 'claude', bash('sed -i s/a/b/ f'), 'deny'],
  ['missing tool_name', 'claude', {}, 'allow'],
  ['null input', 'claude', null, 'allow'],
  ['bash without command', 'claude', { tool_name: 'Bash' }, 'deny'],
  ['codex terra brain apply_patch', 'codex', codex('apply_patch', {}), 'deny'],
  ['codex terra brain sed -i', 'codex', codex('Bash', { command: 'sed -i s/a/b/ f' }), 'deny'],
  ['codex terra brain redirect', 'codex', codex('Bash', { command: 'echo x > f' }), 'deny'],
  ['codex terra brain grep', 'codex', codex('Bash', { command: 'grep -rn x src' }), 'allow'],
  ['codex careful apply_patch', 'codex', codex('apply_patch', {}, { agent_type: 'hands-careful' }), 'allow'],
  ['codex careful sed -i', 'codex', codex('Bash', { command: 'sed -i s/a/b/ f' }, { agent_type: 'hands-careful' }), 'allow'],
  ['codex mechanical apply_patch', 'codex', codex('apply_patch', {}, { agent_type: 'hands-mechanical', model: 'gpt-6-luna' }), 'allow'],
  ['codex mechanical rm', 'codex', codex('Bash', { command: 'rm x' }, { agent_type: 'hands-mechanical', model: 'gpt-6-luna' }), 'allow'],
  ['codex sol brain apply_patch', 'codex', codex('apply_patch', {}, { agent_type: 'brain-sol', model: 'gpt-6.2-sol' }), 'deny'],
  ['codex sol brain sed -i', 'codex', codex('Bash', { command: 'sed -i s/a/b/ f' }, { agent_type: 'brain-sol', model: 'gpt-6.2-sol' }), 'deny'],
  ['codex sol brain git status', 'codex', codex('Bash', { command: 'git status' }, { agent_type: 'brain-sol', model: 'gpt-6.2-sol' }), 'allow'],
  ['codex agent_type worker on terra', 'codex', codex('apply_patch', {}, { agent_type: 'worker' }), 'deny'],
  ['codex agent_type is a model name', 'codex', codex('apply_patch', {}, { agent_type: 'gpt-6.1-terra' }), 'deny'],
  ['codex agent_type non-string', 'codex', codex('apply_patch', {}, { agent_type: 123 }), 'deny'],
  ['claude brain-opus Edit', 'claude', claude('Edit', { agent_type: 'brain-opus' }), 'deny'],
  ['claude brain-opus Write', 'claude', claude('Write', { agent_type: 'brain-opus' }), 'deny'],
  ['claude brain-opus NotebookEdit', 'claude', claude('NotebookEdit', { agent_type: 'brain-opus' }), 'deny'],
  ['claude brain-opus MultiEdit', 'claude', claude('MultiEdit', { agent_type: 'brain-opus' }), 'deny'],
  ['claude brain-opus rm', 'claude', bash('rm -rf x', { agent_type: 'brain-opus' }), 'deny'],
  ['claude brain-opus git log', 'claude', bash('git log --oneline -5', { agent_type: 'brain-opus' }), 'allow'],
  ['codex Edit is not a codex edit tool', 'codex', claude('Edit'), 'allow'],
  ['claude PowerShell brain write', 'claude', claude('PowerShell', { tool_input: { command: 'Set-Content x hi' } }), 'deny'],
  ['claude PowerShell brain read-looking', 'claude', claude('PowerShell', { tool_input: { command: 'Get-ChildItem' } }), 'deny'],
  ['claude Monitor brain', 'claude', claude('Monitor', { tool_input: { command: 'tail -f log' } }), 'deny'],
  ['claude PowerShell careful hand', 'claude', claude('PowerShell', { tool_input: { command: 'Set-Content x hi' }, agent_type: 'hands-careful' }), 'allow'],
  ['claude Monitor careful hand', 'claude', claude('Monitor', { tool_input: { command: 'tail -f log' }, agent_type: 'hands-careful' }), 'allow'],
  ['claude plugin-prefixed hands role Edit', 'claude', claude('Edit', { agent_type: 'plugin:hands-careful' }), 'deny'],
  ['codex unified exec brain sed -i', 'codex', codex('Bash', { command: 'sed -i s/a/b/ f' }), 'deny'],
  ['codex unified exec brain ls', 'codex', codex('Bash', { command: 'ls' }), 'allow'],
  ['codex unified exec careful sed -i', 'codex', codex('Bash', { command: 'sed -i s/a/b/ f' }, { agent_type: 'hands-careful' }), 'allow'],
  ['claude brain git branch --unset-upstream', 'claude', bash('git branch --unset-upstream'), 'deny'],
  ['codex brain git branch --unset-upstream', 'codex', codex('Bash', { command: 'git branch --unset-upstream' }), 'deny'],
  ['claude brain git branch --set-upstream-to=origin/x', 'claude', bash('git branch --set-upstream-to=origin/x'), 'deny'],
  ['codex brain git branch --set-upstream-to=origin/x', 'codex', codex('Bash', { command: 'git branch --set-upstream-to=origin/x' }), 'deny'],
  ['claude brain git branch -f x', 'claude', bash('git branch -f x'), 'deny'],
  ['codex brain git branch -f x', 'codex', codex('Bash', { command: 'git branch -f x' }), 'deny'],
  ['claude brain git branch --edit-description', 'claude', bash('git branch --edit-description'), 'deny'],
  ['codex brain git branch --edit-description', 'codex', codex('Bash', { command: 'git branch --edit-description' }), 'deny'],
  ['claude brain git branch -t', 'claude', bash('git branch -t'), 'deny'],
  ['codex brain git branch -t', 'codex', codex('Bash', { command: 'git branch -t' }), 'deny'],
  ['claude brain git branch --track', 'claude', bash('git branch --track'), 'deny'],
  ['codex brain git branch --track', 'codex', codex('Bash', { command: 'git branch --track' }), 'deny'],
  ['claude brain git branch', 'claude', bash('git branch'), 'allow'],
  ['codex brain git branch', 'codex', codex('Bash', { command: 'git branch' }), 'allow'],
  ['claude brain git branch -a', 'claude', bash('git branch -a'), 'allow'],
  ['codex brain git branch -a', 'codex', codex('Bash', { command: 'git branch -a' }), 'allow'],
  ['claude brain git branch -vv', 'claude', bash('git branch -vv'), 'allow'],
  ['codex brain git branch -vv', 'codex', codex('Bash', { command: 'git branch -vv' }), 'allow'],
  ['claude brain git branch --show-current', 'claude', bash('git branch --show-current'), 'allow'],
  ['codex brain git branch --show-current', 'codex', codex('Bash', { command: 'git branch --show-current' }), 'allow'],
  ['claude brain git branch --list', 'claude', bash('git branch --list'), 'allow'],
  ['codex brain git branch --list', 'codex', codex('Bash', { command: 'git branch --list' }), 'allow'],
  ['claude brain git branch --merged=main', 'claude', bash('git branch --merged=main'), 'allow'],
  ['codex brain git branch --merged=main', 'codex', codex('Bash', { command: 'git branch --merged=main' }), 'allow'],
  ['claude brain git branch -av', 'claude', bash('git branch -av'), 'allow'],
  ['codex brain git branch -av', 'codex', codex('Bash', { command: 'git branch -av' }), 'allow'],
  ...([
    ['rg --hostname-bin=./x pattern', 'deny'], ['rg --hostname-bin ./x pattern', 'deny'], ['rg pattern src', 'allow'],
    ['node --test --require ./x', 'deny'], ['node --test -r ./x', 'deny'], ['node --test test', 'allow'],
    ['npm test -- --x', 'deny'], ['npm test', 'allow'],
    ['yarn test --config ./x', 'deny'], ['yarn test test/guard.test.ts', 'allow'],
    ['yarn lint --rulesdir ./x', 'deny'], ['yarn lint src', 'allow'],
    ['yarn type-check --generateTrace x', 'deny'], ['yarn type-check', 'allow'],
  ] as const).flatMap(([c, w]) => brainBoth(c, w)),
];

describe('decide', () => {
  test.each(rows)('%s', (_n, provider, input, want) => {
    expect(decide(provider, HANDS, input)).toBe(want);
  });
});

describe('readOnly', () => {
  test('non-string is false', () => {
    expect(readOnly(undefined)).toBe(false);
    expect(readOnly(5)).toBe(false);
  });
});

describe('guard process', () => {
  const runWith = (args: string[], input: string): { status: number | null; stderr: string; stdout: string } =>
    spawnSync(process.execPath, ['hooks/guard.mjs', ...args], { input, encoding: 'utf8' });
  const run = (input: string): { status: number | null; stderr: string; stdout: string } =>
    spawnSync(process.execPath, ['hooks/guard.mjs', 'claude', 'hands-careful,hands-mechanical'], { input, encoding: 'utf8' });

  test('deny exits 2 with the message', () => {
    const r = run('{"tool_name":"Edit"}');
    expect(r.status).toBe(2);
    expect(r.stderr).toContain('Hive: the brain plans; dispatch edits to hands-careful or hands-mechanical');
  });

  test('invalid JSON denies and never echoes the input', () => {
    const r = run('not json SECRET');
    expect(r.status).toBe(2);
    expect(r.stderr).not.toContain('SECRET');
  });

  test('allow exits 0 silently', () => {
    const r = run('{"tool_name":"Read"}');
    expect([r.status, r.stderr, r.stdout]).toEqual([0, '', '']);
  });

  test('codex: apply_patch without agent_type exits 2, with a hands role exits 0', () => {
    const args = ['codex', 'hands-careful,hands-mechanical'];
    expect(runWith(args, JSON.stringify(codex('apply_patch', {}))).status).toBe(2);
    expect(runWith(args, JSON.stringify(codex('apply_patch', {}, { agent_type: 'hands-careful' }))).status).toBe(0);
  });

  test('claude PowerShell brain payload exits 2 with the Hive message', () => {
    const r = run('{"tool_name":"PowerShell","tool_input":{"command":"Set-Content x hi"}}');
    expect(r.status).toBe(2);
    expect(r.stderr).toContain('Hive:');
  });

  test('empty hands list never matches an empty agent_type', () => {
    expect(runWith(['claude'], '{"tool_name":"Edit","agent_type":""}').status).toBe(2);
  });
});

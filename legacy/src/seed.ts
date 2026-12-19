import { execFile } from 'node:child_process';
import { constants } from 'node:fs';
import { copyFile, lstat, mkdir, readdir, readFile, realpath, rm, stat, writeFile } from 'node:fs/promises';
import { dirname, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs, promisify } from 'node:util';
import { KEY } from './config.ts';
import { refuseSchema2 } from './repo.ts';

const exec = promisify(execFile);
const SEED_DIR = fileURLToPath(new URL('../seed', import.meta.url));
const GIT_ENV = { GIT_TERMINAL_PROMPT: '0', GIT_LITERAL_PATHSPECS: '1' };
const GIT_INHERITED = ['GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE', 'GIT_COMMON_DIR', 'GIT_OBJECT_DIRECTORY', 'GIT_ALTERNATE_OBJECT_DIRECTORIES', 'GIT_NAMESPACE', 'GIT_PREFIX'];

export type SeedEntry = { path: string; status: 'added' | 'skipped' };
type Git = (args: string[]) => Promise<string>;

const code = (e: unknown): string | undefined => (e as NodeJS.ErrnoException).code;

async function seedFiles(): Promise<string[]> {
  const all = await readdir(SEED_DIR, { recursive: true, withFileTypes: true });
  return all
    .filter((d) => d.isFile())
    .map((d) => relative(SEED_DIR, join(d.parentPath, d.name)).replaceAll('\\', '/'))
    .sort();
}

// Copy one seed file into dir unless anything is in the way. Never overwrite, never follow a symlink.
async function place(dir: string, rel: string, skip: (rel: string) => boolean, content?: string): Promise<SeedEntry['status']> {
  if (skip(rel)) return 'skipped';
  const segs = rel.split('/');
  for (let i = 1; i < segs.length; i++) {
    try {
      const st = await lstat(join(dir, ...segs.slice(0, i)));
      if (st.isSymbolicLink() || !st.isDirectory()) return 'skipped';
    } catch (e) {
      if (code(e) === 'ENOENT') break;
      throw e;
    }
  }
  const dst = join(dir, ...segs);
  try {
    await lstat(dst);
    return 'skipped';
  } catch (e) {
    if (code(e) !== 'ENOENT') throw e;
  }
  await mkdir(dirname(dst), { recursive: true });
  try {
    if (content === undefined) await copyFile(join(SEED_DIR, ...segs), dst, constants.COPYFILE_EXCL);
    else await writeFile(dst, content, { flag: 'wx' });
  } catch (e) {
    if (code(e) === 'EEXIST') return 'skipped';
    throw e;
  }
  return 'added';
}

// True when dir is itself the root of a git repo (a parent repo does not count).
async function isRepoRoot(dir: string, git: Git): Promise<boolean> {
  try {
    const top = (await git(['rev-parse', '--show-toplevel'])).trim();
    if ((await realpath(top)).toLowerCase() !== (await realpath(dir)).toLowerCase()) return false;
    const [a, b] = [await stat(top), await stat(dir)];
    return a.dev === b.dev && a.ino === b.ino;
  } catch {
    return false;
  }
}

// The origin branch a seed commit would land on, or null if there is nothing there to check.
async function originBranch(git: Git): Promise<string | null> {
  if (!(await git(['remote'])).split('\n').includes('origin')) return null;
  const branch = await git(['symbolic-ref', '-q', '--short', 'HEAD']).then((out) => out.trim(), () => 'HEAD');
  let refs: string;
  try {
    refs = await git(['ls-remote', 'origin', branch === 'HEAD' ? branch : `refs/heads/${branch}`]);
  } catch {
    throw new Error("can't reach origin; nothing written");
  }
  return refs.trim() ? branch : null;
}

// Insert ticket_key as the first frontmatter line, quoted so YAML keeps TRUE/NULL as strings, keeping the file's line ending.
export function withTicketKey(text: string, key: string): string {
  const m = /^---(\r?\n)/.exec(text);
  if (!m) throw new Error('seed/project.md has no frontmatter');
  return `---${m[1]}ticket_key: "${key}"${m[1]}${text.slice(m[0].length)}`;
}

export async function seed(target: string, opts: { key?: string; env?: NodeJS.ProcessEnv } = {}): Promise<SeedEntry[]> {
  const { key } = opts;
  if (key !== undefined && !KEY.test(key)) throw new Error('--key must be uppercase letters/digits starting with a letter, e.g. HIVE');
  const dir = resolve(target);
  if (key === undefined && !(await lstat(join(dir, 'project.md')).then(() => true, (e: unknown) => (code(e) === 'ENOENT' ? false : Promise.reject(e))))) {
    throw new Error('--key is required: the ticket key for this context repo, e.g. --key HIVE');
  }
  await mkdir(dir, { recursive: true });
  const env: NodeJS.ProcessEnv = { GIT_SSH_COMMAND: 'ssh -o BatchMode=yes -o ConnectTimeout=10', ...(opts.env ?? process.env), ...GIT_ENV };
  for (const k of GIT_INHERITED) Reflect.deleteProperty(env, k);
  const git: Git = async (args) =>
    (await exec('git', ['-c', 'user.name=Hive', '-c', 'user.email=hive@localhost', '-c', 'commit.gpgsign=false', ...args], { cwd: dir, env })).stdout;
  const root = await isRepoRoot(dir, git);
  const known = new Set<string>();
  if (root) {
    await refuseSchema2(git, await originBranch(git));
    for (const args of [['ls-files', '-z', '--cached'], ['diff', '--cached', '--no-renames', '--name-only', '-z']])
      for (const p of (await git(args)).split('\0')) if (p) known.add(p.toLowerCase());
  }
  const skip = (rel: string): boolean => known.has(rel.toLowerCase());
  const entries: SeedEntry[] = [];
  for (const path of await seedFiles()) {
    const content =
      path === 'project.md' && key !== undefined
        ? withTicketKey(await readFile(join(SEED_DIR, path), 'utf8'), key)
        : undefined;
    entries.push({ path, status: await place(dir, path, skip, content) });
  }
  const added = entries.filter((e) => e.status === 'added').map((e) => e.path);
  if (!added.length) return entries;
  if (!root) await git(['init', '-q', '-b', 'main']);
  try {
    await git(['add', '-f', '--', ...added]);
    await git(['commit', '-q', '-m', 'seed: Hive context repo', '--', ...added]);
  } catch (e) {
    await git(['rm', '-q', '--cached', '--ignore-unmatch', '--', ...added]).catch(() => undefined);
    for (const p of added) await rm(join(dir, p), { force: true });
    throw e;
  }
  return entries;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const { values, positionals } = parseArgs({ args: process.argv.slice(2), options: { key: { type: 'string' } }, allowPositionals: true });
  const target = positionals[0];
  if (!target) {
    console.error('usage: yarn seed <dir> --key <KEY>');
    process.exit(1);
  }
  seed(target, { key: values.key }).then(
    (entries) => {
      for (const e of entries) console.log(`${e.status} ${e.path}`);
      console.log(`seeded ${resolve(target)}`);
    },
    (e: Error) => {
      console.error(e.message);
      process.exit(1);
    },
  );
}

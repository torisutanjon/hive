import { spawn } from 'node:child_process';
import { createServer, type AddressInfo } from 'node:net';

export type RustServer = { url: string; close(): Promise<void> };

const freePort = (): Promise<number> =>
  new Promise((resolve, reject) => {
    const s = createServer();
    s.on('error', reject);
    s.listen(0, '127.0.0.1', () => {
      const { port } = s.address() as AddressInfo;
      s.close(() => resolve(port));
    });
  });

/** Spawns `<bin> serve` on a free loopback port; resolves on the ready line. */
export async function startRust(bin: string, cwd: string, env: NodeJS.ProcessEnv): Promise<RustServer> {
  const port = await freePort();
  const url = `http://127.0.0.1:${port}`;
  const child = spawn(bin, ['serve'], { cwd, env: { ...env, PORT: String(port) }, stdio: ['ignore', 'pipe', 'pipe'] });
  const exited = new Promise<void>((r) => {
    child.on('exit', () => r());
    child.on('error', () => r());
  });
  const close = async (): Promise<void> => {
    child.kill();
    await exited;
  };
  let out = '';
  let err = '';
  child.stderr.on('data', (d: Buffer) => (err += d.toString()));
  try {
    await new Promise<void>((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error(`hive serve not ready after 10 s: ${err}`)), 10_000);
      const fail = (why: string): void => {
        clearTimeout(timer);
        reject(new Error(`hive serve ${why}: ${err}`));
      };
      child.on('error', (e) => fail(e.message));
      child.on('close', (code) => fail(`exited with ${code}`));
      child.stdout.on('data', (d: Buffer) => {
        out += d.toString();
        if (!out.includes(`hive listening on ${url}`)) return;
        clearTimeout(timer);
        resolve();
      });
    });
  } catch (e) {
    await close();
    throw e;
  }
  return { url, close };
}

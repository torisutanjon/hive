import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, test } from "vitest";
import { parse } from "yaml";

interface Step {
  uses?: string;
  run?: string;
  with?: Record<string, unknown>;
  env?: Record<string, string>;
}
interface Workflow {
  permissions: Record<string, string>;
  jobs: Record<
    string,
    {
      steps: Step[];
      needs?: string;
      defaults?: unknown;
      permissions?: Record<string, string>;
      env?: Record<string, string>;
    }
  >;
}

const wf = parse(
  readFileSync(
    new URL("../../.github/workflows/release.yml", import.meta.url),
    "utf8",
  ),
) as Workflow;
const musl = wf.jobs.musl?.steps ?? [];
const smoke = wf.jobs.smoke?.steps ?? [];
const allSteps = Object.values(wf.jobs).flatMap((j) => j.steps);
const publish = musl.findIndex((s) => s.run?.includes("gh release create"));

function publishOutput(tag: string): string {
  const dir = mkdtempSync(join(tmpdir(), "hive-release-"));
  try {
    mkdirSync(join(dir, "dist"));
    writeFileSync(join(dir, "dist", "x"), "");
    mkdirSync(join(dir, "fakebin"));
    // A child sh writes the fake so this process never holds it open (ETXTBSY).
    execFileSync("sh", [
      "-c",
      `printf '%s\\n' '#!/bin/sh' 'printf "%s\\n" "$@"' > "$1" && chmod 755 "$1"`,
      "sh",
      join(dir, "fakebin", "gh"),
    ]);
    const r = spawnSync("sh", ["-c", musl[publish]?.run ?? "exit 1"], {
      cwd: dir,
      encoding: "utf8",
      env: {
        PATH: `${join(dir, "fakebin")}:${process.env.PATH ?? ""}`,
        GITHUB_REF_NAME: tag,
      },
    });
    expect(r.status).toBe(0);
    return r.stdout;
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

describe("release workflow", () => {
  test("token is read-only except on the musl job", () => {
    expect(wf.permissions).toEqual({ contents: "read" });
    expect(wf.jobs.musl?.permissions).toEqual({
      contents: "write",
      "id-token": "write",
      attestations: "write",
    });
    expect(wf.jobs.smoke?.permissions).toBeUndefined();
  });

  test("has exactly the musl and smoke jobs", () => {
    expect(Object.keys(wf.jobs)).toEqual(["musl", "smoke"]);
    expect(wf.jobs.musl?.defaults).toBeUndefined();
  });

  test("actions pin a major and checkouts drop credentials", () => {
    for (const step of allSteps.filter((x) => x.uses)) {
      expect(step.uses).toMatch(/^actions\/[\w-]+@v\d+$/);
      if (step.uses?.startsWith("actions/checkout@")) {
        expect(step.with?.["persist-credentials"]).toBe(false);
      }
    }
  });

  test("musl job builds locked and attests the binary before publishing", () => {
    expect(
      musl
        .filter((x) => x.run)
        .map((x) => x.run)
        .slice(0, 4),
    ).toEqual([
      "sudo apt-get update && sudo apt-get install -y musl-tools",
      "rustup toolchain install 1.89 --profile minimal && rustup target add x86_64-unknown-linux-musl",
      "cargo test --locked",
      "cargo build --release --locked --target x86_64-unknown-linux-musl",
    ]);
    const attest = musl.findIndex(
      (s) => s.uses === "actions/attest-build-provenance@v4",
    );
    expect(musl[attest]?.with?.["subject-path"]).toBe(
      "dist/hive-x86_64-unknown-linux-musl",
    );
    expect(attest).toBeGreaterThan(
      musl.findIndex((s) => s.run?.includes("sha256sum")),
    );
    expect(attest).toBeLessThan(publish);
  });

  test("publishes a prerelease only for a hyphenated tag", () => {
    const alpha = publishOutput("v2.0.0-alpha.1").split("\n");
    const final = publishOutput("v2.0.0").split("\n");
    expect(alpha).toContain("--prerelease");
    expect(final).not.toContain("--prerelease");
    expect(alpha).toContain("--verify-tag");
    expect(final).toContain("--verify-tag");
  });

  test("smoke job runs the published-asset script after musl with no Node on PATH", () => {
    expect(wf.jobs.smoke?.needs).toBe("musl");
    const runs = smoke.filter((s) => s.run);
    expect(runs.map((s) => s.run)).toEqual([
      'sh .github/scripts/smoke.sh "$GITHUB_REF_NAME"',
    ]);
    expect(runs[0]?.env?.PATH).toBe("/usr/bin:/bin");
    for (const { run } of runs) expect(run).not.toContain("cargo");
  });
});

describe("release report", () => {
  const read = (path: string): string =>
    readFileSync(new URL(`../../${path}`, import.meta.url), "utf8");

  test("has every required section", () => {
    const report = read("migration/release-report.md");
    for (const heading of [
      "Channels",
      "Commits",
      "Runs and evidence",
      "Release notes",
      "Upgrade and downgrade",
      "Support policy",
      "Defects found",
      "Not verified",
      "Sign-offs",
      "Decision",
    ]) {
      expect(report).toMatch(new RegExp(`^## ${heading}$`, "m"));
    }
  });

  test("names the release commits and states a decision", () => {
    const report = read("migration/release-report.md");
    expect(report).toContain("fdd04e34584db75b77919f70e79820375ba1debf");
    expect(report).toContain("7b02b3d1fe80b5dce2b03effc2d56d922f78bf59");
    expect(report).toMatch(
      /^Decision: (pending|(go|no-go) \d{4}-\d{2}-\d{2})$/m,
    );
  });

  test("records the go decision with every sign-off approved", () => {
    const report = read("migration/release-report.md");
    expect(report).toMatch(/^Decision: go 2026-12-20$/m);
    expect(report).not.toContain("pending (maintainer)");
    expect(report).toContain("2b0c1bf5af788794c7095833c823560abf50f43d");
    expect(report).toContain(
      "Release authorization for tag v2.0.0: authorized by Tristan (maintainer), 2026-12-20: publish v2.0.0 from the merged cutover commit; the maintainer creates and pushes the tag.",
    );
  });

  test("report and golden evidence are scrubbed", () => {
    const dir = "migration/evidence/golden";
    const files = [
      "migration/release-report.md",
      ...readdirSync(new URL(`../../${dir}`, import.meta.url)).map(
        (name) => `${dir}/${name}`,
      ),
    ];
    for (const file of files) {
      expect(read(file), file).not.toMatch(/\/home\/|\/tmp\/|@gmail/);
    }
  });
});

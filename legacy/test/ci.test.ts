import { readFileSync } from "node:fs";
import { describe, expect, test } from "vitest";
import { parse } from "yaml";

interface Step {
  uses?: string;
  run?: string;
  "working-directory"?: string;
  with?: Record<string, unknown>;
  env?: Record<string, string>;
}
interface Workflow {
  on: { push: { branches: string[] }; pull_request: { branches: string[] } };
  permissions: Record<string, string>;
  jobs: Record<
    string,
    { steps: Step[]; defaults?: { run: Record<string, string> } }
  >;
}

const wf = parse(
  readFileSync(new URL("../../.github/workflows/ci.yml", import.meta.url), "utf8"),
) as Workflow;
const steps = wf.jobs.yarn?.steps ?? [];
const rust = wf.jobs.rust;
const allSteps = Object.values(wf.jobs).flatMap((j) => j.steps);

describe("ci workflow", () => {
  test("runs on develop pushes and PRs only", () => {
    expect(wf.on.push.branches).toEqual(["develop"]);
    expect(wf.on.pull_request.branches).toEqual(["develop"]);
  });

  test("token is read-only", () => {
    expect(wf.permissions).toEqual({ contents: "read" });
  });

  test("has exactly the yarn, rust and contracts-rust jobs", () => {
    expect(Object.keys(wf.jobs)).toEqual(["yarn", "rust", "contracts-rust"]);
  });

  test("GitHub actions pin a major, third-party actions a full SHA", () => {
    for (const { uses } of allSteps.filter((x) => x.uses)) {
      expect(uses).toMatch(
        uses?.startsWith("actions/")
          ? /^actions\/[\w-]+@v\d+$/
          : /^[\w-]+\/[\w-]+@[0-9a-f]{40}$/,
      );
    }
  });

  test("yarn job has safe checkout, node 22", () => {
    const checkout = steps.find((s) =>
      s.uses?.startsWith("actions/checkout@v"),
    );
    expect(checkout?.with?.["persist-credentials"]).toBe(false);
    expect(checkout?.with?.["fetch-depth"]).toBe(0);
    const node = steps.find((s) => s.uses?.startsWith("actions/setup-node@v"));
    expect(String(node?.with?.["node-version"])).toBe("22");
    expect(node?.with?.["cache-dependency-path"]).toBe("legacy/yarn.lock");
    expect(wf.jobs.yarn?.defaults?.run["working-directory"]).toBe("legacy");
  });

  test("runs install, type-check, lint, test in order", () => {
    expect(steps.filter((s) => s.run).map((s) => s.run)).toEqual([
      "yarn install --frozen-lockfile",
      "yarn type-check",
      "yarn lint",
      "yarn test",
    ]);
  });

  test("rust job has safe checkout and runs the gates and policy in order", () => {
    expect(rust?.defaults).toBeUndefined();
    const checkout = rust?.steps.find((x) =>
      x.uses?.startsWith("actions/checkout@v"),
    );
    expect(checkout?.with?.["persist-credentials"]).toBe(false);
    const install = rust?.steps.find((x) =>
      x.uses?.startsWith("taiki-e/install-action@"),
    );
    expect(install?.with?.tool).toBe("cargo-deny,cargo-audit");
    expect(rust?.steps.filter((x) => x.run).map((x) => x.run)).toEqual([
      "rustup toolchain install 1.89 --profile minimal --component rustfmt,clippy",
      "cargo fmt --all -- --check",
      "cargo clippy --all-targets --locked -- -D warnings",
      "cargo test --locked",
      "cargo build --release --locked",
      "cargo deny check",
      "cargo audit",
    ]);
  });

  test("contracts-rust job runs both suites against the release binary", () => {
    const job = wf.jobs["contracts-rust"];
    const checkout = job?.steps.find((x) =>
      x.uses?.startsWith("actions/checkout@v"),
    );
    expect(checkout?.with?.["persist-credentials"]).toBe(false);
    expect(job?.steps.filter((x) => x.run).map((x) => x.run)).toEqual([
      "rustup toolchain install 1.89 --profile minimal",
      "yarn install --frozen-lockfile",
      "cargo build --release --locked",
      "yarn vitest run test/contracts.test.ts test/coexist.test.ts",
    ]);
    expect(job?.steps.filter((x) => x.run).map((x) => x["working-directory"])).toEqual([
      undefined,
      "legacy",
      undefined,
      "legacy",
    ]);
    expect(job?.steps.at(-1)?.env?.HIVE_RUST_BIN).toBe(
      "${{ github.workspace }}/target/release/hive",
    );
  });
});

#!/usr/bin/env node
// Commit message layout: keep a blank line between the subject and the body.
//
// Git's %s (and `git log --oneline`) is the first paragraph, not the first
// line: a message whose body starts on line 2 is treated as one subject, and
// the release changelog would quote the whole paragraph as a single line. This
// script checks a rev range and names every commit that breaks the convention.
//
//   node tools/check-commits.mjs origin/main..HEAD
import { execFileSync } from "node:child_process";

const range = process.argv[2] ?? "origin/main..HEAD";

let shas;
try {
  shas = execFileSync("git", ["rev-list", "--reverse", range], {
    encoding: "utf8",
  })
    .split("\n")
    .filter(Boolean);
} catch {
  console.error(`commit-messages: cannot resolve the revision range "${range}"`);
  process.exit(1);
}

const errors = [];

for (const sha of shas) {
  const message = execFileSync("git", ["show", "-s", "--format=%B", sha], {
    encoding: "utf8",
  });
  const lines = message.split("\n");
  const subjectAt = lines.findIndex((line) => line.trim() !== "");
  if (subjectAt === -1) {
    errors.push(`${sha.slice(0, 12)} (empty commit message)`);
    continue;
  }
  const next = lines[subjectAt + 1];
  if (next !== undefined && next.trim() !== "") {
    errors.push(
      `${sha.slice(0, 12)} ${lines[subjectAt]}\n` +
        `    the body starts on line ${subjectAt + 2}; insert one blank line after the subject`,
    );
  }
}

if (errors.length > 0) {
  console.error(`commit-messages: ${errors.length} commit(s) break the layout:`);
  for (const error of errors) console.error(`  ${error}`);
  console.error(
    "Fix with `git rebase -i <base>` (reword) or amend before pushing.",
  );
  process.exit(1);
}

console.log(`commit-messages: ${shas.length} commit(s) OK`);

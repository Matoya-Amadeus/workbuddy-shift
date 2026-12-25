#!/usr/bin/env node
// 脱敏门禁：拦截提交、分支或文本里可能泄露的个人凭证 / 账号标识 / 本机路径 / 设备信息。
//
// 规则分两层：
//   1. 通用启发式（可公开）：真实 JWT、非占位符邮箱、私钥、WorkBuddy 加密信封长载荷、
//      非占位符本机用户名路径（/Users/<name>、C:\Users\<name>）。
//   2. 私有禁词表（**绝不提交到仓库**）：来自环境变量 DESENSITIZE_DENYLIST（多行或逗号
//      分隔）、或 DESENSITIZE_DENYLIST_FILE、或默认的
//      ~/.config/workbuddy-shift/desensitize-denylist.txt。
//      fork 的 GitHub Actions 通过仓库 Secret `DESENSITIZE_DENYLIST` 注入；本机 git hooks
//      读本地文件。词表里放真实用户名、设备别名、测试账号昵称、账号 UUID、内网 IP 等。
//
// 命中输出只打印规则名与掩码片段，不把敏感值再次写进 CI 日志。
//
// 用法：
//   node scripts/check-desensitization.mjs --all-files
//   node scripts/check-desensitization.mjs --staged
//   node scripts/check-desensitization.mjs --diff <baseRef> [headRef]
//   node scripts/check-desensitization.mjs --all-refs <baseRef> [--ref-prefixes "refs/remotes/origin/,refs/heads/"]
//   node scripts/check-desensitization.mjs --commit-msg <file>
//   node scripts/check-desensitization.mjs --text <file|->

import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const SKIP_PATHS = new Set([
  "scripts/check-desensitization.mjs",
  "scripts/install-desensitize-hooks.sh",
  ".github/workflows/desensitize.yml",
]);

// 上游既有测试夹具里的假邮箱域名与假用户名（避免把仓库原有夹具当成泄露）。
const ALLOWED_EMAIL_DOMAINS = new Set([
  "example.com",
  "example.org",
  "example.net",
  "b.com",
  "github.com",
  "domain.tld",
  "nas.local",
  "gateway.internal",
  "codebuddycn.info",
]);
const ALLOWED_EMAIL_FILE_SUFFIX = /\.(?:png|jpe?g|gif|svg|ico|rs|js|mjs|cjs|ts|tsx|jsx|json|jsonl|md|toml|yml|yaml|sh|py|info)$/i;
const PLACEHOLDER_USERS = new Set([
  "a",
  "alex",
  "alice",
  "apple",
  "dell",
  "demo",
  "example",
  "public",
  "testus",
  "testus~1",
  "me",
  "o",
  "test",
  "tester",
  "u",
  "user",
  "x",
  "you",
  "zhou",
]);
const ALLOWED_JWT = new Set(["eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl"]);

// 模式在运行时拼装 / 用变量名隔离，避免脚本自身被自己的规则命中（同时 SKIP_PATHS 也跳过本文件）。
const JWT_RE = new RegExp("ey" + "J[A-Za-z0-9_-]{10,}\\.[A-Za-z0-9_-]{10,}\\.[A-Za-z0-9_-]{8,}", "g");
const EMAIL_RE = /[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/g;
const HOME_RE = /(?:\/Users\/([A-Za-z0-9_.-]+)|[A-Za-z]:[\\/]+Users[\\/]+([A-Za-z0-9_.-]+))/g;
const PRIVATE_KEY_RE = /-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----/;
const ENVELOPE_RE = /"envelope"\s*:\s*"[A-Za-z0-9+/=]{40,}"/g;

function git(args, { allowFail = false } = {}) {
  try {
    return execFileSync("git", args, {
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
      stdio: ["ignore", "pipe", "pipe"],
    });
  } catch (error) {
    if (allowFail) return null;
    const stderr = error.stderr ? String(error.stderr).trim() : String(error.message || error);
    throw new Error(`git ${args.join(" ")} 失败：${stderr}`);
  }
}

function repoRoot() {
  const top = git(["rev-parse", "--show-toplevel"], { allowFail: true });
  return path.resolve((top || process.cwd()).trim());
}

function isSkippedPath(filePath) {
  const posix = filePath.replace(/\\/g, "/").replace(/^\.\//, "");
  if (SKIP_PATHS.has(posix)) return true;
  return posix.startsWith(".githooks/");
}

function loadDenylist() {
  let raw = process.env.DESENSITIZE_DENYLIST || "";
  const file =
    process.env.DESENSITIZE_DENYLIST_FILE ||
    path.join(os.homedir(), ".config", "workbuddy-shift", "desensitize-denylist.txt");
  if (!raw && fs.existsSync(file)) {
    raw = fs.readFileSync(file, "utf8");
  }
  const seen = new Set();
  const terms = [];
  for (const part of raw.split(/[\n,]+/)) {
    const term = part.trim();
    if (term.length < 3 || term.startsWith("#")) continue;
    const key = term.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    terms.push(term);
  }
  return terms;
}

function mask(value) {
  const s = String(value);
  if (s.length <= 6) return "***";
  return `${s.slice(0, 2)}***${s.slice(-2)}`;
}

function scanLine(text, lineNo, location, denylist, out) {
  // 私有禁词表：只报序号，不打印词本身。
  for (let i = 0; i < denylist.length; i += 1) {
    if (text.toLowerCase().includes(denylist[i].toLowerCase())) {
      out.push({ rule: `denylist#${i + 1}`, location, line: lineNo });
    }
  }
  for (const match of text.matchAll(JWT_RE)) {
    if (ALLOWED_JWT.has(match[0])) continue;
    out.push({ rule: "jwt", location, line: lineNo, detail: mask(match[0]) });
  }
  for (const match of text.matchAll(EMAIL_RE)) {
    const value = match[0];
    const at = value.lastIndexOf("@");
    const local = value.slice(0, at).toLowerCase();
    const domain = value.slice(at + 1).toLowerCase();
    if (ALLOWED_EMAIL_DOMAINS.has(domain)) continue;
    if (ALLOWED_EMAIL_FILE_SUFFIX.test(domain)) continue;
    if (local === "git" && domain === "github.com") continue;
    out.push({ rule: "email", location, line: lineNo, detail: mask(value) });
  }
  for (const match of text.matchAll(HOME_RE)) {
    const user = (match[1] || match[2] || "").trim();
    if (!user) continue;
    if (/^[.~_-]+$/.test(user)) continue;
    if (PLACEHOLDER_USERS.has(user.toLowerCase())) continue;
    out.push({ rule: "home-path", location, line: lineNo, detail: "***" });
  }
  if (PRIVATE_KEY_RE.test(text)) {
    out.push({ rule: "private-key", location, line: lineNo });
  }
  for (const match of text.matchAll(ENVELOPE_RE)) {
    out.push({ rule: "wb-envelope", location, line: lineNo, detail: mask(match[0]) });
  }
}

function scanLines(lines, location, denylist, out) {
  for (const item of lines) {
    scanLine(item.text, item.line, location, denylist, out);
  }
}

function scanTextBlock(text, location, denylist, out) {
  const lines = text.split(/\r?\n/).map((line, index) => ({ text: line, line: index + 1 }));
  scanLines(lines, location, denylist, out);
}

// 解析 `git diff --unified=0`，只取新增行（含新文件行号）。
function addedLinesFromDiff(diffText, denylist, out, locationPrefix) {
  let currentFile = null;
  let lineNo = 0;
  let scanned = 0;
  for (const rawLine of diffText.split(/\r?\n/)) {
    if (rawLine.startsWith("diff --git ")) {
      currentFile = null;
      continue;
    }
    if (rawLine.startsWith("+++ ")) {
      const target = rawLine.slice(4).trim();
      if (target === "/dev/null") {
        currentFile = null;
      } else {
        const unquoted = target.replace(/^"(.*)"$/, "$1");
        currentFile = unquoted.replace(/^b\//, "");
      }
      continue;
    }
    if (rawLine.startsWith("@@ ")) {
      const match = rawLine.match(/^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@/);
      lineNo = match ? Number(match[1]) : 0;
      continue;
    }
    if (!currentFile) continue;
    if (rawLine.startsWith("+") && !rawLine.startsWith("+++")) {
      if (!isSkippedPath(currentFile)) {
        scanLine(rawLine.slice(1), lineNo, currentFile, denylist, out);
        scanned += 1;
      }
      lineNo += 1;
    } else if (rawLine.startsWith(" ")) {
      lineNo += 1;
    }
  }
  return { scanned, label: locationPrefix };
}

function scanRange(baseRef, headRef, denylist, out) {
  const baseSha = git(["rev-parse", "--verify", `${baseRef}^{commit}`]).trim();
  const headSha = git(["rev-parse", "--verify", `${headRef}^{commit}`]).trim();
  const mergeBase = git(["merge-base", baseSha, headSha], { allowFail: true });
  if (!mergeBase) {
    return { scanned: 0 };
  }
  const base = mergeBase.trim();
  if (base === headSha) {
    return { scanned: 0 };
  }
  const diffText = git([
    "diff",
    "--unified=0",
    "--no-color",
    "--no-ext-diff",
    "--diff-filter=ACMR",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    base,
    headSha,
  ]);
  let scanned = addedLinesFromDiff(diffText, denylist, out).scanned;

  const shas = git(["log", "--format=%H", `${base}..${headSha}`])
    .split(/\s+/)
    .filter(Boolean);
  for (const sha of shas) {
    const message = git(["show", "-s", "--format=%B", sha]);
    scanTextBlock(message, `commit ${sha.slice(0, 8)}`, denylist, out);
    scanned += 1;
  }
  return { scanned };
}

function scanStaged(denylist, out) {
  const diffText = git([
    "diff",
    "--cached",
    "--unified=0",
    "--no-color",
    "--no-ext-diff",
    "--diff-filter=ACMR",
    "--src-prefix=a/",
    "--dst-prefix=b/",
  ]);
  return { scanned: addedLinesFromDiff(diffText, denylist, out).scanned };
}

function scanAllFiles(denylist, out) {
  const root = repoRoot();
  const files = git(["ls-files", "-z"], { allowFail: true });
  const entries = files ? files.split("\0").filter(Boolean) : [];
  let scanned = 0;
  for (const rel of entries) {
    if (isSkippedPath(rel)) continue;
    const full = path.join(root, rel);
    let stat;
    try {
      stat = fs.statSync(full);
    } catch {
      continue;
    }
    if (!stat.isFile() || stat.size > 2 * 1024 * 1024) continue;
    const buffer = fs.readFileSync(full);
    if (buffer.includes(0)) continue; // 跳过二进制文件
    const text = buffer.toString("utf8");
    const lines = text.split(/\r?\n/).map((line, index) => ({ text: line, line: index + 1 }));
    scanLines(lines, rel, denylist, out);
    scanned += 1;
  }
  return { scanned };
}

function scanAllRefs(baseRef, refPrefixes, denylist, out) {
  const baseSha = git(["rev-parse", "--verify", `${baseRef}^{commit}`]).trim();
  let scanned = 0;
  const seen = new Set();
  const listing = git(["for-each-ref", "--format=%(refname)\t%(objectname)"]);
  for (const line of listing.split(/\r?\n/)) {
    if (!line.trim()) continue;
    const [ref, tip] = line.split("\t");
    if (!ref || !tip) continue;
    if (ref.endsWith("/HEAD") || ref === baseRef) continue;
    if (!refPrefixes.some((prefix) => ref.startsWith(prefix))) continue;
    if (seen.has(ref)) continue;
    seen.add(ref);
    const mergeBase = git(["merge-base", baseSha, tip], { allowFail: true });
    if (!mergeBase) continue;
    const base = mergeBase.trim();
    if (base === tip) continue;
    const before = out.length;
    const result = scanRange(base, tip, denylist, out);
    scanned += result.scanned;
    // 给该分支的命中补上分支上下文，便于定位。
    for (let i = before; i < out.length; i += 1) {
      out[i].location = `${ref} → ${out[i].location}`;
    }
  }
  return { scanned };
}

function parseArgs(argv) {
  const args = { mode: null, positional: [], refPrefixes: null };
  const rest = [...argv];
  while (rest.length > 0) {
    const token = rest.shift();
    if (token === "--staged") args.mode = "staged";
    else if (token === "--all-files") args.mode = "all-files";
    else if (token === "--diff") {
      args.mode = "diff";
      args.base = rest.shift();
      if (rest[0] && !rest[0].startsWith("--")) args.head = rest.shift();
    } else if (token === "--all-refs") {
      args.mode = "all-refs";
      args.base = rest.shift();
    } else if (token === "--ref-prefixes") {
      args.refPrefixes = rest.shift();
    } else if (token === "--commit-msg") {
      args.mode = "commit-msg";
      args.file = rest.shift();
    } else if (token === "--text") {
      args.mode = "text";
      args.file = rest.shift();
    } else {
      args.positional.push(token);
    }
  }
  return args;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (!args.mode) {
    console.error(
      "用法：node scripts/check-desensitization.mjs --all-files | --staged | --diff <base> [head] | --all-refs <base> [--ref-prefixes ...] | --commit-msg <file> | --text <file|->",
    );
    process.exit(2);
  }
  const denylist = loadDenylist();
  const violations = [];
  let scanned = 0;

  if (args.mode === "all-files") {
    scanned = scanAllFiles(denylist, violations).scanned;
  } else if (args.mode === "staged") {
    scanned = scanStaged(denylist, violations).scanned;
  } else if (args.mode === "diff") {
    if (!args.base) {
      console.error("--diff 需要 base 引用");
      process.exit(2);
    }
    scanned = scanRange(args.base, args.head || "HEAD", denylist, violations).scanned;
  } else if (args.mode === "all-refs") {
    if (!args.base) {
      console.error("--all-refs 需要 base 引用（如 refs/remotes/upstream/main）");
      process.exit(2);
    }
    const prefixes = (args.refPrefixes || "refs/remotes/origin/,refs/heads/")
      .split(",")
      .map((item) => item.trim())
      .filter(Boolean);
    scanned = scanAllRefs(args.base, prefixes, denylist, violations).scanned;
  } else if (args.mode === "commit-msg") {
    if (!args.file) {
      console.error("--commit-msg 需要文件路径");
      process.exit(2);
    }
    const text = fs.readFileSync(args.file, "utf8");
    // 忽略 git 自动生成的注释行。
    const cleaned = text
      .split(/\r?\n/)
      .filter((line) => !line.trimStart().startsWith("#"))
      .join("\n");
    scanTextBlock(cleaned, `commit-msg ${path.basename(args.file)}`, denylist, violations);
    scanned = 1;
  } else if (args.mode === "text") {
    if (!args.file) {
      console.error("--text 需要文件路径（或 - 从标准输入读取）");
      process.exit(2);
    }
    const text = args.file === "-" ? fs.readFileSync(0, "utf8") : fs.readFileSync(args.file, "utf8");
    scanTextBlock(text, args.file === "-" ? "<stdin>" : args.file, denylist, violations);
    scanned = 1;
  }

  if (violations.length === 0) {
    console.log(`check-desensitization: PASS（扫描 ${scanned} 项，无敏感信息）`);
    process.exit(0);
  }
  console.error(`check-desensitization: FAIL（发现 ${violations.length} 处疑似敏感信息）`);
  const limit = 80;
  for (const item of violations.slice(0, limit)) {
    const detail = item.detail ? `  ${item.detail}` : "";
    console.error(`  [${item.rule}] ${item.location}:${item.line}${detail}`);
  }
  if (violations.length > limit) {
    console.error(`  … 其余 ${violations.length - limit} 处已省略`);
  }
  console.error(
    "请移除或替换这些凭证/账号/本机信息（词表见 DESENSITIZE_DENYLIST / ~/.config/workbuddy-shift/desensitize-denylist.txt）。",
  );
  process.exit(1);
}

main();

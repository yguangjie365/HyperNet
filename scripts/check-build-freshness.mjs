#!/usr/bin/env node
/**
 * R-01 构建产物新鲜度校验（fail-closed）。
 *
 * 背景：回归脚本加载的是**编译产物**而非源码——
 *   - `scripts/verify-*.mjs|ts` 加载 `extension/js/*.js`
 *   - UI 回归/DOM 验证使用 `crates/hypernet-app/ui/dist/`
 * 旧实现只在注释里写「前置：extension/js/ 为最新编译产物」，没有任何强制。
 * 结果是对源码修了 bug、却用旧 bundle 跑回归拿到"通过"，把真实缺陷放回线上。
 *
 * 判定：对每个产物目录，取其**全部源文件**的最大 mtime，与产物的**最小**
 * mtime 比较。产物中只要有任何一个文件比最新源码还旧，即视为陈旧。
 * 用分钟级容差吸收构建期间的时钟抖动/文件系统精度。
 *
 * 用法：
 *   node scripts/check-build-freshness.mjs                 # 检查全部，陈旧则 exit 1
 *   node scripts/check-build-freshness.mjs extension       # 只查扩展产物
 *   node scripts/check-build-freshness.mjs --warn          # 仅告警，exit 0
 */

import { existsSync, readdirSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { fileURLToPath } from "node:url";

const ROOT = fileURLToPath(new URL("..", import.meta.url));
const TOLERANCE_MS = 60_000;

/** @type {{name:string, src:string, out:string, build:string, extra?:string[]}[]} */
const TARGETS = [
  {
    name: "extension",
    src: join(ROOT, "extension", "src"),
    out: join(ROOT, "extension", "js"),
    build: "cd extension && npm run build（或 tsc）",
    // 构建配置改动同样会让产物过期（v4.82 R4-12）
    extra: [join(ROOT, "extension", "package.json"), join(ROOT, "extension", "tsconfig.json")],
  },
  {
    name: "ui",
    src: join(ROOT, "crates", "hypernet-app", "ui", "src"),
    out: join(ROOT, "crates", "hypernet-app", "ui", "dist"),
    build: "cd crates/hypernet-app/ui && npm run build",
    // 根 html / vite 配置 / 依赖清单都会改变产物，旧输入集漏掉它们会假通过
    extra: [
      join(ROOT, "crates", "hypernet-app", "ui", "index.html"),
      join(ROOT, "crates", "hypernet-app", "ui", "vite.config.ts"),
      join(ROOT, "crates", "hypernet-app", "ui", "package.json"),
    ],
  },
];

const SKIP_DIRS = new Set(["node_modules", ".git", "target"]);
const SRC_EXT = new Set([".ts", ".tsx", ".js", ".jsx", ".css", ".html", ".json"]);
/** 产物侧只比对「由构建生成」的代码文件：字体/图片是原样拷贝，mtime 保留源文件
 *  时间，纳入比较会恒定误报（vite 不会重写 woff2）。 */
const OUT_EXT = new Set([".js", ".mjs", ".css", ".html"]);

function walk(dir, filter, acc = []) {
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return acc;
  }
  for (const entry of entries) {
    if (entry.isDirectory()) {
      if (SKIP_DIRS.has(entry.name)) continue;
      walk(join(dir, entry.name), filter, acc);
    } else if (filter(entry.name)) {
      acc.push(join(dir, entry.name));
    }
  }
  return acc;
}

function newest(files) {
  return files.reduce((max, f) => Math.max(max, statSync(f).mtimeMs), 0);
}

function oldest(files) {
  return files.reduce((min, f) => Math.min(min, statSync(f).mtimeMs), Infinity);
}

function fmt(ms) {
  return ms === 0 || ms === Infinity ? "<none>" : new Date(ms).toISOString();
}

const warnOnly = process.argv.includes("--warn");
const only = process.argv.slice(2).filter((a) => !a.startsWith("--"));
const problems = [];

for (const target of TARGETS) {
  if (only.length > 0 && !only.includes(target.name)) continue;
  const srcFiles = walk(target.src, (n) => SRC_EXT.has(n.slice(n.lastIndexOf("."))));
  // 根配置文件比 src 目录浅，单独补进输入集（不存在则忽略）。
  for (const f of target.extra ?? []) {
    if (existsSync(f)) srcFiles.push(f);
  }
  const outFiles = walk(target.out, (n) => OUT_EXT.has(n.slice(n.lastIndexOf("."))));
  if (srcFiles.length === 0) continue; // 该模块不在本工作区，跳过
  if (outFiles.length === 0) {
    problems.push(
      `${target.name}: 产物缺失（${relative(ROOT, target.out)}），请先构建：${target.build}`,
    );
    continue;
  }
  const srcNewest = newest(srcFiles);
  const outOldest = oldest(outFiles);
  if (outOldest + TOLERANCE_MS < srcNewest) {
    const stale = outFiles
      .filter((f) => statSync(f).mtimeMs + TOLERANCE_MS < srcNewest)
      .slice(0, 3)
      .map((f) => relative(ROOT, f));
    problems.push(
      `${target.name}: 产物陈旧（最新源码 ${fmt(srcNewest)} > 最旧产物 ${fmt(outOldest)}，` +
        `例：${stale.join(", ")}），请重新构建：${target.build}`,
    );
  }
}

if (problems.length === 0) {
  console.log("[build-freshness] OK：所有回归产物均不旧于对应源码");
  process.exit(0);
}

const header = warnOnly ? "[build-freshness] 警告（不阻断）" : "[build-freshness] 失败";
console.error(`${header}：`);
for (const p of problems) console.error(`  - ${p}`);
process.exit(warnOnly ? 0 : 1);

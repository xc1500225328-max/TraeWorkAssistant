// 上游同步助手（零依赖 .mjs，与 scripts/* 同风格）：
//   node scripts/sync_upstream.mjs          # 默认只读预览：fetch upstream 并展示待同步提交
//   node scripts/sync_upstream.mjs --apply  # 将本地 main fast-forward 到 upstream/main 并推回 origin/main
//
// 约束：
// - 严禁强制推送或修改当前定制分支（my-main），仅安全快进 main 基线；
// - 遵循 AGENT.md §15：每次操作后校验分支指针一致性。
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const apply = process.argv.includes('--apply');
const noFetch = process.argv.includes('--no-fetch');

function git(args, { allowFail = false } = {}) {
  try {
    return execFileSync('git', args, {
      cwd: root,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'pipe'],
    }).trim();
  } catch (err) {
    if (allowFail) return null;
    const stderr = err?.stderr ? String(err.stderr).trim() : String(err);
    throw new Error(`git ${args.join(' ')} 失败:\n${stderr}`);
  }
}

function main() {
  const upstreamUrl = git(['remote', 'get-url', 'upstream'], { allowFail: true });
  if (!upstreamUrl) {
    console.error('[sync-upstream] 未配置 upstream 远端，请先执行：');
    console.error('  git remote add upstream https://github.com/smart-open/TraeWorkAssistant.git');
    process.exit(1);
  }
  const originUrl = git(['remote', 'get-url', 'origin'], { allowFail: true });
  const currentBranch = git(['branch', '--show-current']);
  const dirty = git(['status', '--porcelain']);

  console.log(`[sync-upstream] 当前分支: ${currentBranch || '(detached)'}`);
  console.log(`[sync-upstream] upstream: ${upstreamUrl}`);
  if (originUrl) console.log(`[sync-upstream] origin:   ${originUrl}`);

  if (!noFetch) {
    console.log('[sync-upstream] 正在拉取 upstream（--tags --prune）...');
    git(['fetch', 'upstream', '--tags', '--prune']);
  }

  const mainHash = git(['rev-parse', 'main'], { allowFail: true });
  const upstreamMain = git(['rev-parse', 'upstream/main'], { allowFail: true });
  if (!mainHash || !upstreamMain) {
    console.error('[sync-upstream] 缺少本地 main 或 upstream/main 引用。');
    process.exit(1);
  }

  if (mainHash === upstreamMain) {
    console.log(`[sync-upstream] main 已与 upstream/main 完全一致（${mainHash.slice(0, 8)}）。`);
    return;
  }

  const incoming = git(['log', '--oneline', 'main..upstream/main']);
  const count = incoming ? incoming.split(/\r?\n/).length : 0;
  console.log(`[sync-upstream] 发现 upstream/main 新增 ${count} 笔提交：`);
  if (incoming) {
    for (const line of incoming.split(/\r?\n/)) {
      console.log(`  + ${line}`);
    }
  }

  if (!apply) {
    console.log('\n[sync-upstream] 当前为预览模式，未改动任何分支。');
    console.log('如需快进 main 并推送到 origin/main，请运行：');
    console.log('  node scripts/sync_upstream.mjs --apply');
    return;
  }

  if (dirty) {
    console.error('[sync-upstream] 检测到未提交改动，已中止 --apply；请先提交或暂存工作区。');
    process.exit(1);
  }

  const restoreBranch = currentBranch && currentBranch !== 'main' ? currentBranch : null;
  try {
    if (restoreBranch) {
      git(['checkout', 'main']);
    }
    git(['merge', '--ff-only', 'upstream/main']);
    const afterHead = git(['rev-parse', 'HEAD']);
    const afterMain = git(['rev-parse', 'main']);
    if (afterHead !== afterMain) {
      throw new Error(`分支指针校验失败：HEAD=${afterHead} != main=${afterMain}`);
    }
    console.log(`[sync-upstream] 本地 main 已快进至 ${afterMain.slice(0, 8)}。`);
    if (originUrl && originUrl !== upstreamUrl) {
      git(['push', 'origin', 'main']);
      console.log('[sync-upstream] 已推送 origin/main。');
    }
  } finally {
    if (restoreBranch) {
      git(['checkout', restoreBranch]);
    }
  }

  if (restoreBranch) {
    console.log(`\n[sync-upstream] 已切回 ${restoreBranch}。接下来可按需执行：`);
    console.log('  git rebase main          # 将自定义提交变基到最新上游');
    console.log('  # 或 git cherry-pick <sha> 仅挑拣需要的上游修复');
  }
}

try {
  main();
} catch (err) {
  console.error(err.message || err);
  process.exit(1);
}

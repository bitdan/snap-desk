// 版本号自动计算：package.json 只决定“主版本.次版本”，末位是该系列开始后的提交数（不算合并提交），
// 发版和测试包都不需要为了改版本号提交代码。算出的版本经环境变量 SNAP_DESK_VERSION 传给打包脚本和应用，
// 不改写仓库文件；没有该变量时（直接 cargo run）使用清单里的 X.Y.0。
import { execFileSync } from 'node:child_process'
import { appendFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { parseVersion, readVersion } from './sync-version.mjs'

const defaultRoot = fileURLToPath(new URL('../', import.meta.url))

const git = (root, ...args) => execFileSync('git', args, {
  cwd: root, encoding: 'utf8', windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'],
}).trim()

const series = version => version.split('.').slice(0, 2).join('.')

/**
 * 当前提交在本系列中的序号。起点是 package.json 换到当前“主版本.次版本”的那次提交，序号为 0。
 * 沿首个父提交查找：在 master 上看到的是各次合并的先后，合并进来的旧分支不会打断系列。
 */
export function commitNumber(root = defaultRoot) {
  // 浅克隆缺少历史，数出来的序号偏小，会得到比已发布版本更旧的版本号。
  if (git(root, 'rev-parse', '--is-shallow-repository') === 'true') {
    throw new Error('浅克隆无法计算版本号，请检出完整历史（actions/checkout 的 fetch-depth: 0）。')
  }
  const current = series(readVersion(root))
  let start
  for (const commit of git(root, 'log', '--first-parent', '--format=%H', 'HEAD', '--', 'package.json').split('\n').filter(Boolean)) {
    if (series(JSON.parse(git(root, 'show', `${commit}:package.json`)).version) !== current) break
    start = commit
  }
  // 新系列的 package.json 还没提交。
  if (!start) return 0
  return Number(git(root, 'rev-list', '--count', '--no-merges', `${start}..HEAD`))
}

/**
 * 各渠道的版本。同一提交上按 SemVer 排序为 test < beta < dev < stable，且都小于下一个提交的任何版本，
 * 因此装了测试包或测试版的人总能更新到之后的发布版本。
 * - stable 正式版 0.4.12；beta 测试版 0.4.12-beta；
 * - test 分支测试包 0.4.12-alpha.<运行编号>：不同分支的序号可能相同，用运行编号区分；
 * - dev 本机打包 0.4.12-dev。
 */
export function channelVersion(channel, { root = defaultRoot, build } = {}) {
  const suffixes = { stable: '', beta: '-beta', test: `-alpha.${build}`, dev: '-dev' }
  if (!Object.hasOwn(suffixes, channel)) throw new Error('版本渠道必须是 stable、beta、test 或 dev。')
  if (channel === 'test' && !/^[1-9]\d*$/.test(String(build ?? ''))) {
    throw new Error('测试包需要运行编号（CI 中来自 GITHUB_RUN_NUMBER）。')
  }
  return `${series(readVersion(root))}.${commitNumber(root)}${suffixes[channel]}`
}

/** 本次构建使用的版本：优先取 SNAP_DESK_VERSION，否则为 package.json 中的版本。 */
export function appVersion(env = process.env, root = defaultRoot) {
  return env.SNAP_DESK_VERSION ? parseVersion(env.SNAP_DESK_VERSION, 'SNAP_DESK_VERSION') : readVersion(root)
}

// 用法：node scripts/version.mjs stable|beta|test|dev；在 CI 中同时写入后续步骤的 SNAP_DESK_VERSION。
if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const version = channelVersion(process.argv[2], { build: process.env.GITHUB_RUN_NUMBER })
  if (process.env.GITHUB_ENV) appendFileSync(process.env.GITHUB_ENV, `SNAP_DESK_VERSION=${version}\n`)
  console.log(version)
}

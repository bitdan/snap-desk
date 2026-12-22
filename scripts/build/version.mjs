// 产品版本只写在仓库根目录的 VERSION 文件里（一行 X.Y.Z，表示下一个要发布的版本）：应用编译时内嵌它，
// 打包与发布脚本从这里读取。测试版、测试包和本机打包只在它后面加后缀，经环境变量 SNAP_DESK_VERSION 传给构建。
// Cargo.toml 与 package.json 不记录产品版本，改版本号只改这一个文件。
import { appendFileSync, readFileSync, writeFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const defaultRoot = fileURLToPath(new URL('../../', import.meta.url))

/** 校验版本，支持正式版及 alpha.1 / beta.1 等预发布版本；source 用于错误提示。 */
export function parseVersion(version, source) {
  const semver = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*))?$/
  if (typeof version !== 'string' || !semver.test(version)) {
    throw new Error(`${source} 必须符合 主版本.次版本.修订版本[-预发布版本] 格式。`)
  }
  return version
}

/** 读取 VERSION；预发布后缀由渠道决定，不写进文件。 */
export function readVersion(root = defaultRoot) {
  const version = parseVersion(readFileSync(resolve(root, 'VERSION'), 'utf8').trim(), 'VERSION')
  if (version.includes('-')) throw new Error('VERSION 只写 主版本.次版本.修订版本，不带预发布后缀。')
  return version
}

/**
 * 各渠道的版本。同一 VERSION 下按 SemVer 排序为 test < beta < dev < stable，
 * 因此装了测试包或测试版的人总能更新到对应的正式版。
 * - stable 正式版 0.4.18；beta 测试版 0.4.18-beta.<第几个测试版>；
 * - test 分支测试包 0.4.18-alpha.<运行编号>；dev 本机打包 0.4.18-dev。
 */
export function channelVersion(channel, { root = defaultRoot, build } = {}) {
  const suffixes = { stable: '', beta: `-beta.${build}`, test: `-alpha.${build}`, dev: '-dev' }
  if (!Object.hasOwn(suffixes, channel)) throw new Error('版本渠道必须是 stable、beta、test 或 dev。')
  if (['beta', 'test'].includes(channel) && !/^[1-9]\d*$/.test(String(build ?? ''))) {
    throw new Error('测试版和测试包需要编号（测试包在 CI 中取自 GITHUB_RUN_NUMBER）。')
  }
  return `${readVersion(root)}${suffixes[channel]}`
}

/** 本次构建使用的版本：优先取 SNAP_DESK_VERSION，否则为 VERSION 中的版本。 */
export function appVersion(env = process.env, root = defaultRoot) {
  return env.SNAP_DESK_VERSION ? parseVersion(env.SNAP_DESK_VERSION, 'SNAP_DESK_VERSION') : readVersion(root)
}

/** 改写 VERSION：默认修订号加一，minor / major 进入新系列，也可直接给出 X.Y.Z。 */
export function bumpVersion(target = 'patch', root = defaultRoot) {
  const [major, minor, patch] = readVersion(root).split('.').map(Number)
  const steps = { patch: [major, minor, patch + 1], minor: [major, minor + 1, 0], major: [major + 1, 0, 0] }
  const next = Object.hasOwn(steps, target) ? steps[target].join('.') : target
  if (!/^(0|[1-9]\d*)(\.(0|[1-9]\d*)){2}$/.test(next)) throw new Error('用法：npm run version:bump -- [patch|minor|major|X.Y.Z]')
  writeFileSync(resolve(root, 'VERSION'), `${next}\n`, 'utf8')
  return next
}

// 用法：node scripts/build/version.mjs                    输出 VERSION 中的版本
//       node scripts/build/version.mjs test|dev           输出渠道版本；在 CI 中同时写入后续步骤的 SNAP_DESK_VERSION
//       node scripts/build/version.mjs bump [patch|minor|major|X.Y.Z]
if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [command = 'stable', target] = process.argv.slice(2)
  if (command === 'bump') console.log(bumpVersion(target))
  else {
    const version = channelVersion(command, { build: process.env.GITHUB_RUN_NUMBER })
    if (process.env.GITHUB_ENV) appendFileSync(process.env.GITHUB_ENV, `SNAP_DESK_VERSION=${version}\n`)
    console.log(version)
  }
}

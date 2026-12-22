// 发版入口（.github/workflows/publish.yml）：按渠道取 VERSION 中的版本（测试版加编号），创建带更新说明的附注标签并推送。
// 标签注释是更新内容的唯一来源，Releases 正文和应用内更新说明都由它生成（release-notes.mjs）。
import { execFileSync } from 'node:child_process'
import { appendFileSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createReleaseNotes } from './release-notes.mjs'
import { channelVersion } from '../build/version.mjs'
import { SEMVER, compare } from '../distribute/update-channels.mjs'

const defaultRoot = fileURLToPath(new URL('../../', import.meta.url))
const CHANNELS = { 正式版: 'stable', 测试版: 'beta' }

/** Actions 页面的输入框只有一行：用分号分隔多条，转成列表；经 gh 传入的多行内容原样保留。 */
export function formatNotes(text) {
  const notes = String(text ?? '').replaceAll('\r\n', '\n').trim()
  if (notes.includes('\n')) return notes
  return notes.split(/[；;]/).map(item => item.trim().replace(/^[-*]\s+/, '')).filter(Boolean).map(item => `- ${item}`).join('\n')
}

/**
 * 本次发布的标签：正式版直接用 VERSION；测试版的编号接着该版本已有的测试版递增。
 * 必须高于全部已发布版本，否则没有人会收到更新——通常是上次正式版之后还没有调高 VERSION。
 */
export function nextReleaseTag(channel, tags, root = defaultRoot) {
  const released = tags.filter(tag => SEMVER.test(tag))
  const prefix = `v${channelVersion('stable', { root })}-beta.`
  const build = 1 + Math.max(0, ...released.filter(tag => tag.startsWith(prefix)).map(tag => Number(tag.slice(prefix.length)) || 0))
  const tag = `v${channelVersion(channel, { root, build })}`
  const newer = released.find(existing => compare(existing, tag) >= 0)
  if (newer) throw new Error(`${tag} 不高于已发布的 ${newer}，请运行 npm run version:bump 调高 VERSION，合并到 master 后再发版。`)
  return tag
}

/** 在当前提交上创建标签，返回标签名；`push` 为 false 时只创建本地标签。 */
export function createReleaseTag({ channel, notes, root = defaultRoot, push = true }) {
  if (!Object.hasOwn(CHANNELS, channel)) throw new Error('发版渠道必须是“正式版”或“测试版”。')
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8', windowsHide: true }).trim()
  const tag = nextReleaseTag(CHANNELS[channel], git('tag', '--list', 'v*').split('\n'), root)
  const body = formatNotes(notes)
  // 与发布流水线用同一条规则检查，缺少更新内容时不留下标签。
  createReleaseNotes(tag, body)
  // 同一提交可以先发测试版再转正式版，但不重复发测试版。
  const current = git('tag', '--points-at', 'HEAD', '--list', 'v*')
  if (channel === '测试版' && current) throw new Error(`${current.split('\n')[0]} 已发布，之后没有新的提交，无需再发版。`)
  const directory = mkdtempSync(join(tmpdir(), 'snap-release-tag-'))
  try {
    const message = join(directory, 'message.txt')
    writeFileSync(message, `Snap Desk ${tag}\n\n${body}\n`, 'utf8')
    // 默认清理方式会删掉以 # 开头的行，更新说明里的 Markdown 标题要保留。
    git('tag', '-a', tag, '--cleanup=whitespace', '-F', message)
  } finally { rmSync(directory, { recursive: true, force: true }) }
  if (push) git('push', 'origin', `refs/tags/${tag}`)
  return tag
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  // 标签推送后会公开发布，只允许由发版工作流执行。
  if (!process.env.CI) throw new Error('请在 Actions 的“发版”工作流中发布。')
  const tag = createReleaseTag({ channel: process.env.RELEASE_CHANNEL, notes: process.env.RELEASE_NOTES })
  appendFileSync(process.env.GITHUB_OUTPUT, `tag=${tag}\n`)
  console.log(`已创建发布标签：${tag}`)
}

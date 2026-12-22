// 应用内更新的渠道索引：Pages 部署时（.github/workflows/pages.yml）按全部已公开的应用 Release 生成
// docs/updates/stable.json 与 docs/updates/preview.json，客户端先读这两个静态文件，不消耗 GitHub API 限额。
// 文件只含版本号；客户端据此拼出该 tag 下固定的 updater.json 地址，地址与签名照常校验，因此索引被篡改也装不上别的包。
// 测试版渠道取全部版本中最新的一个（正式版比同号测试版更新时也会收到正式版）。文件不提交到仓库。
//
// 用法：gh api repos/bitdan/snap-desk/releases --paginate --slurp > releases.json
//       node scripts/distribute/update-channels.mjs releases.json docs/updates
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPOSITORY = 'bitdan/snap-desk'
/** 应用发布标签。 */
export const SEMVER = /^v(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$/

/** SemVer 比较（含预发布段规则）；只用于已通过 SEMVER 校验的标签。 */
export function compare(a, b) {
  const [pa, pb] = [SEMVER.exec(a), SEMVER.exec(b)]
  for (let i = 1; i <= 3; i++) {
    const d = Number(pa[i]) - Number(pb[i])
    if (d) return Math.sign(d)
  }
  if (!pa[4] || !pb[4]) return pa[4] ? -1 : pb[4] ? 1 : 0
  const [xa, xb] = [pa[4].split('.'), pb[4].split('.')]
  for (let i = 0; i < Math.max(xa.length, xb.length); i++) {
    if (xa[i] === undefined) return -1
    if (xb[i] === undefined) return 1
    const [na, nb] = [/^\d+$/.test(xa[i]), /^\d+$/.test(xb[i])]
    const d = na && nb ? Number(xa[i]) - Number(xb[i]) : na ? -1 : nb ? 1 : xa[i] < xb[i] ? -1 : xa[i] > xb[i] ? 1 : 0
    if (d) return Math.sign(d)
  }
  return 0
}

/** 只收录已公开、SemVer 标签、带固定 updater.json 的应用发布；翻译模型等资源发布被忽略。 */
export function updateChannels(releases) {
  let stable = null
  let preview = null
  for (const release of releases.flat()) {
    const tag = String(release.tag_name)
    if (release.draft || !SEMVER.test(tag)) continue
    const manifest = `https://github.com/${REPOSITORY}/releases/download/${tag}/updater.json`
    if (!release.assets?.some(asset => asset.name === 'updater.json' && asset.browser_download_url === manifest)) continue
    if (!preview || compare(tag, preview) > 0) preview = tag
    if (!release.prerelease && !SEMVER.exec(tag)[4] && (!stable || compare(tag, stable) > 0)) stable = tag
  }
  if (!stable || !preview) throw new Error('没有找到带更新清单的应用发布，停止部署。')
  const entry = tag => ({ version: tag.slice(1) })
  return { stable: entry(stable), preview: entry(preview) }
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const [input, output] = process.argv.slice(2)
  if (!input || !output) throw new Error('用法：node scripts/distribute/update-channels.mjs <releases.json> <输出目录>')
  const channels = updateChannels(JSON.parse(readFileSync(input, 'utf8')))
  mkdirSync(output, { recursive: true })
  for (const [name, entry] of Object.entries(channels)) {
    writeFileSync(join(output, `${name}.json`), JSON.stringify(entry) + '\n')
    console.log(`更新渠道 ${name}：${entry.version}`)
  }
}

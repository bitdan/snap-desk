import assert from 'node:assert/strict'
import { test } from 'node:test'
import { compare, updateChannels } from './update-channels.mjs'

function release(tag, overrides = {}) {
  const url = `https://github.com/bitdan/snap-desk/releases/download/${tag}/updater.json`
  return { tag_name: tag, draft: false, prerelease: tag.includes('-'), assets: [{ name: 'updater.json', browser_download_url: url }], ...overrides }
}

test('SemVer 比较遵守预发布段规则', () => {
  assert.equal(compare('v0.3.0-beta.10', 'v0.3.0-beta.2'), 1)
  assert.equal(compare('v0.3.0', 'v0.3.0-beta.10'), 1)
  assert.equal(compare('v0.10.0', 'v0.9.9'), 1)
  assert.equal(compare('v0.3.0-beta', 'v0.3.0-beta.1'), -1)
  assert.equal(compare('v1.0.0', 'v1.0.0'), 0)
})

test('正式版渠道取最新正式版，测试版渠道取全部版本中最新的一个', () => {
  // --paginate --slurp 输出的是分页数组。
  const pages = [[release('v0.3.3-beta.1'), release('v0.3.2')], [release('v0.3.2-beta.4'), release('v0.3.1')]]
  assert.deepEqual(updateChannels(pages), { stable: { version: '0.3.2' }, preview: { version: '0.3.3-beta.1' } })
  assert.deepEqual(updateChannels([release('v0.3.3'), release('v0.3.3-beta.1')]).preview, { version: '0.3.3' })
})

test('草稿、资源发布和没有固定清单的发布不进入渠道', () => {
  const releases = [
    release('v0.3.2'),
    release('v0.4.0', { draft: true }),
    release('v0.5.0', { assets: [] }),
    release('v0.6.0', { assets: [{ name: 'updater.json', browser_download_url: 'https://example.com/updater.json' }] }),
    { tag_name: 'translation-engine-v3', draft: false, prerelease: true, assets: [] },
  ]
  assert.deepEqual(updateChannels(releases), { stable: { version: '0.3.2' }, preview: { version: '0.3.2' } })
  assert.throws(() => updateChannels([]), /停止部署/)
})

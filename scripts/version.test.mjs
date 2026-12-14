// 在临时 Git 仓库里验证版本计算与发版标签，不依赖本仓库的历史，也不推送。
import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import { pathToFileURL } from 'node:url'
import { createReleaseTag, formatNotes } from './create-release-tag.mjs'
import { notesFromTag } from './release-notes.mjs'
import { compare } from './update-channels.mjs'
import { appVersion, channelVersion, commitNumber } from './version.mjs'

function fixture(t) {
  const root = mkdtempSync(join(tmpdir(), 'snap-version-git-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8', windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] }).trim()
  git('init', '-q', '-b', 'master')
  for (const [key, value] of [['user.name', 'test'], ['user.email', 'test@example.invalid'], ['commit.gpgsign', 'false'], ['tag.gpgsign', 'false'], ['core.autocrlf', 'false']]) {
    git('config', key, value)
  }
  const commit = message => git('commit', '-q', '--allow-empty', '-m', message)
  const setVersion = version => {
    writeFileSync(join(root, 'package.json'), JSON.stringify({ version }))
    git('add', 'package.json')
    commit(`version ${version}`)
  }
  return { root, git, commit, setVersion }
}

test('末位为新系列开始后的提交数，不算合并提交，合并旧分支不打断计数', t => {
  const { root, git, commit, setVersion } = fixture(t)
  setVersion('0.3.7')
  commit('feat: old')
  // 旧分支在换系列之前改过 package.json，换系列之后才合并。
  git('checkout', '-q', '-b', 'old')
  setVersion('0.3.8')
  git('checkout', '-q', 'master')
  writeFileSync(join(root, 'package.json'), JSON.stringify({ version: '0.4.0' }))
  assert.equal(channelVersion('stable', { root }), '0.4.0', '新系列尚未提交时从 0 开始')
  git('commit', '-qam', 'start 0.4')
  assert.equal(commitNumber(root), 0)
  commit('fix: one')
  git('checkout', '-q', '-b', 'feature')
  commit('feat: two')
  commit('feat: three')
  git('checkout', '-q', 'master')
  git('merge', '-q', '--no-ff', 'feature', '-m', 'merge feature')
  assert.equal(commitNumber(root), 3)
  git('merge', '-q', '--no-ff', '-s', 'ours', 'old', '-m', 'merge old')
  assert.equal(commitNumber(root), 4)
})

test('各渠道版本按更新顺序递增', t => {
  const { root, commit, setVersion } = fixture(t)
  setVersion('0.4.0')
  commit('fix: one')
  const versions = [channelVersion('test', { root, build: '9' }), channelVersion('test', { root, build: '10' }),
    channelVersion('beta', { root }), channelVersion('dev', { root }), channelVersion('stable', { root })]
  assert.deepEqual(versions, ['0.4.1-alpha.9', '0.4.1-alpha.10', '0.4.1-beta', '0.4.1-dev', '0.4.1'])
  commit('fix: two')
  versions.push(channelVersion('test', { root, build: 1 }))
  for (let index = 1; index < versions.length; index++) {
    assert.equal(compare(`v${versions[index - 1]}`, `v${versions[index]}`), -1, versions.slice(index - 1, index + 1).join(' < '))
  }
  assert.equal(compare('v0.3.7', 'v0.4.0'), -1)
  for (const build of [undefined, '', '0', '01', 'abc']) assert.throws(() => channelVersion('test', { root, build }), /运行编号/)
  assert.throws(() => channelVersion('nightly', { root }), /渠道/)
})

test('浅克隆不计算版本', t => {
  const { root, commit, setVersion } = fixture(t)
  setVersion('0.4.0')
  commit('fix: one')
  const clone = join(root, 'shallow')
  execFileSync('git', ['clone', '-q', '--depth', '1', pathToFileURL(root).href, clone], { stdio: 'pipe', windowsHide: true })
  assert.throws(() => commitNumber(clone), /浅克隆/)
})

test('构建版本优先取 SNAP_DESK_VERSION，非法值被拒绝', t => {
  const { root, setVersion } = fixture(t)
  setVersion('0.4.0')
  assert.equal(appVersion({}, root), '0.4.0')
  assert.equal(appVersion({ SNAP_DESK_VERSION: '0.4.12-beta' }, root), '0.4.12-beta')
  assert.throws(() => appVersion({ SNAP_DESK_VERSION: 'v0.4.12' }, root), /SNAP_DESK_VERSION/)
})

test('单行更新内容按分号拆成列表，多行内容保持原样', () => {
  assert.equal(formatNotes('新增 Azure 翻译；- 修复截图遮挡;'), '- 新增 Azure 翻译\n- 修复截图遮挡')
  assert.equal(formatNotes('### 新增\r\n\r\n- 翻译；朗读'), '### 新增\n\n- 翻译；朗读')
  assert.equal(formatNotes(' ； '), '')
})

test('同一提交可由测试版转正式版，重复发版和缺少说明被拒绝', t => {
  const { root, git, commit, setVersion } = fixture(t)
  setVersion('0.4.0')
  commit('fix: one')
  const create = (channel, notes = '### 修复\n\n- 修复截图') => createReleaseTag({ channel, notes, root, push: false })
  assert.throws(() => create('测试版', ' '), /缺少更新内容/)
  assert.throws(() => create('beta'), /渠道/)
  assert.equal(git('tag'), '')
  assert.equal(create('测试版'), 'v0.4.1-beta')
  assert.match(notesFromTag('v0.4.1-beta', root), /^## 更新内容\n\n### 修复\n\n- 修复截图\n$/)
  assert.throws(() => create('测试版'), /已发布/)
  assert.equal(create('正式版'), 'v0.4.1')
  assert.throws(() => create('正式版'), /已发布/)
  git('tag', '-d', 'v0.4.1-beta')
  assert.throws(() => create('测试版'), /v0\.4\.1 已发布/)
})

test('发布流水线只接受与提交相符的标签，并输出版本', t => {
  const { root, commit, setVersion } = fixture(t)
  setVersion('0.4.0')
  commit('fix: one')
  mkdirSync(join(root, 'scripts'))
  for (const file of ['sync-version.mjs', 'version.mjs', 'check-release-version.mjs']) {
    copyFileSync(new URL(file, import.meta.url), join(root, 'scripts', file))
  }
  const output = join(root, 'output.txt')
  writeFileSync(output, '')
  const check = (tag, type = 'tag') => spawnSync(process.execPath, [join(root, 'scripts', 'check-release-version.mjs')], {
    env: { ...process.env, GITHUB_REF_NAME: tag, GITHUB_REF_TYPE: type, GITHUB_OUTPUT: output }, encoding: 'utf8',
  })
  assert.notEqual(check('v0.4.2').status, 0)
  assert.notEqual(check('v0.4.1-beta.1').status, 0)
  assert.notEqual(check('v0.4.1', 'branch').status, 0)
  assert.equal(readFileSync(output, 'utf8'), '')
  for (const version of ['0.4.1-beta', '0.4.1']) {
    const result = check(`v${version}`)
    assert.equal(result.status, 0, result.stderr)
    assert.ok(readFileSync(output, 'utf8').endsWith(`version=${version}\n`))
  }
})

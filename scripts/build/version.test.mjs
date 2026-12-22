// 在临时目录和临时 Git 仓库里验证 VERSION 的读写、渠道版本与发版标签，不改本仓库，也不推送。
import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import { createReleaseTag, formatNotes, nextReleaseTag } from '../release/create-release-tag.mjs'
import { notesFromTag } from '../release/release-notes.mjs'
import { compare } from '../distribute/update-channels.mjs'
import { appVersion, bumpVersion, channelVersion, readVersion } from './version.mjs'

function fixture(t, version) {
  const root = mkdtempSync(join(tmpdir(), 'snap-version-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const setVersion = value => writeFileSync(join(root, 'VERSION'), value)
  setVersion(`${version}\n`)
  return { root, setVersion }
}

function repository(t, version) {
  const f = fixture(t, version)
  const git = (...args) => execFileSync('git', args, { cwd: f.root, encoding: 'utf8', windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'] }).trim()
  git('init', '-q', '-b', 'master')
  for (const [key, value] of [['user.name', 'test'], ['user.email', 'test@example.invalid'], ['commit.gpgsign', 'false'], ['tag.gpgsign', 'false'], ['core.autocrlf', 'false']]) {
    git('config', key, value)
  }
  const commit = message => { git('add', '-A'); git('commit', '-q', '--allow-empty', '-m', message) }
  commit('init')
  return { ...f, git, commit }
}

test('读取 VERSION，容忍换行差异，拒绝非法内容和预发布后缀', t => {
  const { root, setVersion } = fixture(t, '0.4.18')
  assert.equal(readVersion(root), '0.4.18')
  setVersion('0.4.18\r\n')
  assert.equal(readVersion(root), '0.4.18')
  for (const value of ['', 'v0.4.18', '0.4', '0.4.018', '0.4.18-beta.1', '0.4.18\n0.4.19']) {
    setVersion(value)
    assert.throws(() => readVersion(root), /VERSION/, JSON.stringify(value))
  }
})

test('调高版本只改写 VERSION', t => {
  const { root } = fixture(t, '0.4.18')
  assert.equal(bumpVersion(undefined, root), '0.4.19')
  assert.equal(readFileSync(join(root, 'VERSION'), 'utf8'), '0.4.19\n')
  assert.equal(bumpVersion('minor', root), '0.5.0')
  assert.equal(bumpVersion('major', root), '1.0.0')
  assert.equal(bumpVersion('1.2.3', root), '1.2.3')
  for (const value of ['v1.2.4', '1.2.4-beta', 'next']) assert.throws(() => bumpVersion(value, root), /用法/)
  assert.equal(readVersion(root), '1.2.3')
})

test('各渠道版本按更新顺序递增', t => {
  const { root } = fixture(t, '0.4.18')
  const versions = [channelVersion('test', { root, build: '9' }), channelVersion('test', { root, build: '10' }),
    channelVersion('beta', { root, build: 1 }), channelVersion('beta', { root, build: 2 }), channelVersion('dev', { root }), channelVersion('stable', { root })]
  assert.deepEqual(versions, ['0.4.18-alpha.9', '0.4.18-alpha.10', '0.4.18-beta.1', '0.4.18-beta.2', '0.4.18-dev', '0.4.18'])
  bumpVersion('patch', root)
  versions.push(channelVersion('test', { root, build: 1 }))
  for (let index = 1; index < versions.length; index++) {
    assert.equal(compare(`v${versions[index - 1]}`, `v${versions[index]}`), -1, versions.slice(index - 1, index + 1).join(' < '))
  }
  for (const build of [undefined, '', '0', '01', 'abc']) assert.throws(() => channelVersion('test', { root, build }), /编号/)
  assert.throws(() => channelVersion('nightly', { root }), /渠道/)
})

test('构建版本优先取 SNAP_DESK_VERSION，非法值被拒绝', t => {
  const { root } = fixture(t, '0.4.18')
  assert.equal(appVersion({}, root), '0.4.18')
  assert.equal(appVersion({ SNAP_DESK_VERSION: '0.4.18-beta.1' }, root), '0.4.18-beta.1')
  assert.throws(() => appVersion({ SNAP_DESK_VERSION: 'v0.4.18' }, root), /SNAP_DESK_VERSION/)
})

test('发版标签必须高于全部已发布版本，测试版编号递增', t => {
  const { root } = fixture(t, '0.4.18')
  const tags = ['', 'archive/offline-translation', 'v0.4.4-beta', 'v0.4.8']
  assert.equal(nextReleaseTag('stable', tags, root), 'v0.4.18')
  assert.equal(nextReleaseTag('beta', tags, root), 'v0.4.18-beta.1')
  tags.push('v0.4.18-beta.9', 'v0.4.18-beta.10')
  assert.equal(nextReleaseTag('beta', tags, root), 'v0.4.18-beta.11')
  assert.equal(nextReleaseTag('stable', tags, root), 'v0.4.18')
  for (const released of ['v0.4.18', 'v0.5.0-beta.1']) {
    for (const channel of ['beta', 'stable']) assert.throws(() => nextReleaseTag(channel, [...tags, released], root), /version:bump/)
  }
})

test('单行更新内容按分号拆成列表，多行内容保持原样', () => {
  assert.equal(formatNotes('新增 Azure 翻译；- 修复截图遮挡;'), '- 新增 Azure 翻译\n- 修复截图遮挡')
  assert.equal(formatNotes('### 新增\r\n\r\n- 翻译；朗读'), '### 新增\n\n- 翻译；朗读')
  assert.equal(formatNotes(' ； '), '')
})

test('同一提交可由测试版转正式版，重复发版和缺少说明被拒绝', t => {
  const { root, git, commit } = repository(t, '0.4.18')
  const create = (channel, notes = '### 修复\n\n- 修复截图') => createReleaseTag({ channel, notes, root, push: false })
  assert.throws(() => create('测试版', ' '), /缺少更新内容/)
  assert.throws(() => create('beta'), /渠道/)
  assert.equal(git('tag'), '')
  assert.equal(create('测试版'), 'v0.4.18-beta.1')
  assert.match(notesFromTag('v0.4.18-beta.1', root), /^## 更新内容\n\n### 修复\n\n- 修复截图\n$/)
  assert.throws(() => create('测试版'), /没有新的提交/)
  commit('fix: one')
  assert.equal(create('测试版'), 'v0.4.18-beta.2')
  assert.equal(create('正式版'), 'v0.4.18')
  commit('fix: two')
  assert.throws(() => create('正式版'), /version:bump/)
  assert.throws(() => create('测试版'), /version:bump/)
  bumpVersion('patch', root)
  commit('chore: bump')
  assert.equal(create('正式版'), 'v0.4.19')
})

test('发布流水线只接受与 VERSION 相符的标签，并输出版本', t => {
  const { root } = fixture(t, '0.4.18')
  for (const file of ['build/version.mjs', 'release/check-release-version.mjs']) {
    cpSync(new URL(`../${file}`, import.meta.url), join(root, 'scripts', file))
  }
  const output = join(root, 'output.txt')
  writeFileSync(output, '')
  const check = (tag, type = 'tag') => spawnSync(process.execPath, [join(root, 'scripts/release/check-release-version.mjs')], {
    env: { ...process.env, GITHUB_REF_NAME: tag, GITHUB_REF_TYPE: type, GITHUB_OUTPUT: output }, encoding: 'utf8',
  })
  for (const tag of ['v0.4.19', 'v0.4.180', 'v0.4.18-beta', 'v0.4.18-beta.0', 'v0.4.18-alpha.1', '0.4.18']) assert.notEqual(check(tag).status, 0, tag)
  assert.notEqual(check('v0.4.18', 'branch').status, 0)
  assert.equal(readFileSync(output, 'utf8'), '')
  for (const version of ['0.4.18-beta.12', '0.4.18']) {
    const result = check(`v${version}`)
    assert.equal(result.status, 0, result.stderr)
    assert.ok(readFileSync(output, 'utf8').endsWith(`version=${version}\n`))
  }
})

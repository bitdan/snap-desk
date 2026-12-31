import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { test } from 'node:test'
import { aurPackage, assetUrl, downloadManifest, homebrewCask, isStable, scoopManifest, wingetManifests, WINGET_ID, writeDistribution } from './distribution.mjs'

const hashes = { standalone: 'a'.repeat(64), setup: 'b'.repeat(64), dmg: 'c'.repeat(64), deb: 'd'.repeat(64) }

test('只有正式版进入包管理器', () => {
  assert.equal(isStable('1.2.3'), true)
  assert.equal(isStable('1.2.3-beta.1'), false)
})

test('附件地址与发布清单的文件名一致', () => {
  assert.equal(assetUrl('setup', '1.2.3'), 'https://github.com/bitdan/snap-desk/releases/download/v1.2.3/snap-desk-v1.2.3-windows-x64-setup.exe')
  assert.equal(assetUrl('standalone', '1.2.3'), 'https://github.com/bitdan/snap-desk/releases/download/v1.2.3/snap-desk-v1.2.3-windows-x64-standalone.exe')
  assert.equal(assetUrl('deb', '1.2.3'), 'https://github.com/bitdan/snap-desk/releases/download/v1.2.3/snap-desk-v1.2.3-linux-x64.deb')
})

test('Scoop 用独立 EXE 并支持 autoupdate', () => {
  const manifest = JSON.parse(scoopManifest('1.2.3', hashes))
  assert.equal(manifest.version, '1.2.3')
  assert.equal(manifest.architecture['64bit'].hash, hashes.standalone)
  assert.match(manifest.architecture['64bit'].url, /v1\.2\.3-windows-x64-standalone\.exe#\/snap-desk\.exe$/)
  assert.match(manifest.autoupdate.architecture['64bit'].url, /\$version/)
})

test('Homebrew Cask 指向 DMG 并带哈希', () => {
  const cask = homebrewCask('1.2.3', hashes)
  assert.match(cask, /version "1\.2\.3"/)
  assert.match(cask, new RegExp(`sha256 "${hashes.dmg}"`))
  assert.match(cask, /snap-desk-v#\{version\}-macos-arm64\.dmg/)
})

test('WinGet 清单包含三个文件且哈希为大写', () => {
  const files = wingetManifests('1.2.3', hashes)
  assert.deepEqual(Object.keys(files).sort(), [`${WINGET_ID}.installer.yaml`, `${WINGET_ID}.locale.en-US.yaml`, `${WINGET_ID}.yaml`].sort())
  assert.match(files[`${WINGET_ID}.installer.yaml`], new RegExp(`InstallerSha256: ${hashes.setup.toUpperCase()}`))
})

test('WinGet 三份清单使用对应类型的 1.28.0 schema 和相同的 ManifestVersion', () => {
  const files = wingetManifests('1.2.3', hashes)
  const header = (type) => new RegExp(`^# yaml-language-server: \\$schema=https://aka\\.ms/winget-manifest\\.${type}\\.1\\.28\\.0\\.schema\\.json\\n`)
  for (const manifest of Object.values(files)) {
    assert.match(manifest, /^ManifestVersion: 1\.28\.0$/m)
  }
  assert.match(files[`${WINGET_ID}.yaml`], header('version'))
  assert.match(files[`${WINGET_ID}.installer.yaml`], header('installer'))
  assert.match(files[`${WINGET_ID}.locale.en-US.yaml`], header('defaultLocale'))
})

test('WinGet 仅在默认语言清单中提供英文隐私政策链接', () => {
  const files = wingetManifests('1.2.3', hashes)
  assert.match(files[`${WINGET_ID}.locale.en-US.yaml`], /^PrivacyUrl: https:\/\/bitdan\.github\.io\/snap-desk\/en\/privacy\/$/m)
  assert.doesNotMatch(files[`${WINGET_ID}.yaml`], /^PrivacyUrl:/m)
  assert.doesNotMatch(files[`${WINGET_ID}.installer.yaml`], /^PrivacyUrl:/m)
})

test('AUR PKGBUILD 与 .SRCINFO 版本和哈希一致', () => {
  const pkg = aurPackage('1.2.3', hashes)
  assert.match(pkg.PKGBUILD, /pkgver=1\.2\.3/)
  assert.match(pkg.PKGBUILD, new RegExp(`sha256sums=\\('${hashes.deb}'\\)`))
  assert.match(pkg['.SRCINFO'], /pkgver = 1\.2\.3/)
  assert.match(pkg['.SRCINFO'], new RegExp(`sha256sums = ${hashes.deb}`))
})

const releaseVersion = '3.12.2'
const assetHashes = Object.fromEntries(['setup', 'standalone', 'dmg', 'appimage', 'deb']
  .map((key, index) => [key, String(index + 1).repeat(64)]))

test('下载清单只包含五种公开安装产物，每种都有版本化地址和 SHA-256', () => {
  const manifest = downloadManifest(releaseVersion, assetHashes)
  assert.equal(manifest.version, releaseVersion)
  assert.deepEqual(Object.keys(manifest.assets).sort(), ['appimage', 'deb', 'dmg', 'setup', 'standalone'])
  assert.deepEqual(manifest.assets.appimage, {
    url: 'https://github.com/bitdan/snap-desk/releases/download/v3.12.2/snap-desk-v3.12.2-linux-x64.AppImage',
    sha256: assetHashes.appimage,
  })
})

test('正式版带有完整的 SHA-256 才能生成下载清单', () => {
  assert.throws(() => downloadManifest('3.12.2-beta.1', assetHashes))
  assert.throws(() => downloadManifest(releaseVersion, { ...assetHashes, dmg: '' }))
})

test('终端安装 TSV 使用与 JSON 一致的附件地址和校验值', t => {
  const directory = mkdtempSync(join(tmpdir(), 'snap-desk-download-test-'))
  t.after(() => rmSync(directory, { recursive: true, force: true }))
  writeDistribution(releaseVersion, assetHashes, directory)
  const manifest = JSON.parse(readFileSync(join(directory, 'downloads.json'), 'utf8'))
  const rows = readFileSync(join(directory, 'downloads.tsv'), 'utf8').trimEnd().split('\n')
  assert.equal(rows.length, 5)
  for (const row of rows) {
    const [key, url, sha256] = row.split('\t')
    assert.deepEqual({ url, sha256 }, manifest.assets[key])
  }
})

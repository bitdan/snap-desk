// 使用隔离的临时项目验证版本同步，不运行 Rust 构建。
import assert from 'node:assert/strict'
import { test } from 'node:test'
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { resolve, dirname } from 'node:path'
import { APP_MANIFEST, syncVersion } from './sync-version.mjs'

const manifest = version => `[package]\r\nname = "snap-desk-gpui"\r\nversion = "${version}"\r\n\r\n[[bin]]\r\nname = "snap-desk-gpui"\r\npath = "src/main.rs"\r\n\r\n[dependencies]\r\nexample = "0.1.3"\r\n`
const lockfile = version => `version = 4\n\n[[package]]\nname = "example"\nversion = "0.1.3"\n\n[[package]]\nname = "snap-core"\nversion = "0.0.0"\n\n[[package]]\nname = "snap-desk-gpui"\nversion = "${version}"\ndependencies = ["example", "snap-core"]\n`

function fixture(t, version) {
  const root = mkdtempSync(resolve(tmpdir(), 'snap-version-'))
  t.after(() => {
    // 清理范围必须是本测试在系统临时目录下创建的独立目录。
    assert.equal(dirname(root), resolve(tmpdir()))
    rmSync(root, { recursive: true })
  })
  mkdirSync(resolve(root, 'apps/desktop-gpui'), { recursive: true })
  const write = (file, value) => writeFileSync(resolve(root, file), value)
  const read = file => readFileSync(resolve(root, file), 'utf8')
  write('package.json', JSON.stringify({ version }))
  write('package-lock.json', JSON.stringify({ version: '0.1.3', packages: {
    '': { name: 'snap-desk', version: '0.1.3' },
    'node_modules/example': { version: '0.1.3', integrity: 'unchanged' },
  } }))
  write(APP_MANIFEST, manifest('0.1.3'))
  write('Cargo.lock', lockfile('0.1.3'))
  const files = ['package.json', 'package-lock.json', APP_MANIFEST, 'Cargo.lock']
  return { root, write, read, snapshot: () => files.map(read) }
}

for (const version of ['0.1.4', '0.1.4-beta.1', '0.1.4-rc.1']) {
  test(`同步 ${version}，保留依赖和换行，重复执行不改变文件`, t => {
    const f = fixture(t, version)
    syncVersion(f.root)
    const lock = JSON.parse(f.read('package-lock.json'))
    assert.equal(lock.version, version)
    assert.equal(lock.packages[''].version, version)
    assert.deepEqual(lock.packages['node_modules/example'], { version: '0.1.3', integrity: 'unchanged' })
    assert.equal(f.read(APP_MANIFEST), manifest(version))
    // 只改应用 crate；内部 crate 与第三方依赖保持原版本。
    assert.equal(f.read('Cargo.lock'), lockfile(version))
    const before = f.snapshot()
    syncVersion(f.root)
    assert.deepEqual(f.snapshot(), before)
  })
}

test('非法版本和缺失 Cargo 包信息均在写入前失败', t => {
  const f = fixture(t, 'v0.1.4')
  let before = f.snapshot()
  assert.throws(() => syncVersion(f.root))
  assert.deepEqual(f.snapshot(), before)
  f.write('package.json', '{"version":"0.1.4"}')
  f.write('Cargo.lock', 'version = 4\n')
  before = f.snapshot()
  assert.throws(() => syncVersion(f.root), /snap-desk-gpui/)
  assert.deepEqual(f.snapshot(), before)
})

test('只修改 package.json 即可更新派生版本', t => {
  const f = fixture(t, '0.1.4-beta.1')
  syncVersion(f.root)
  f.write('package.json', '{"version":"0.2.0"}')
  syncVersion(f.root)
  assert.equal(JSON.parse(f.read('package-lock.json')).packages[''].version, '0.2.0')
  assert.match(f.read(APP_MANIFEST), /version = "0\.2\.0"/)
  assert.match(f.read('Cargo.lock'), /name = "snap-desk-gpui"\nversion = "0\.2\.0"/)
})

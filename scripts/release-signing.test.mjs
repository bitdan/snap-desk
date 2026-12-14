import assert from 'node:assert/strict'
import { test } from 'node:test'
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { checkReleaseSigning, readPublicKey, runSigner, signFiles, verifyUpdaterSignature } from './release-signing.mjs'

test('无密码密钥可签名并验签，错误密码、公钥、版本和篡改内容均被拒绝', t => {
  const directory = mkdtempSync(join(tmpdir(), 'snap-signing-test-'))
  t.after(() => rmSync(directory, { recursive: true, force: true }))
  const path = join(directory, 'test.key')
  const generation = runSigner(['generate', path])
  assert.equal(generation.status, 0, '临时测试密钥生成失败')
  // 测试密钥只保存在临时目录，不输出到测试日志或仓库。
  const env = { ...process.env, SNAP_DESK_SIGNING_PRIVATE_KEY: readFileSync(path, 'utf8') }
  const publicKey = readFileSync(`${path}.pub`, 'utf8')
  delete env.SNAP_DESK_SIGNING_PRIVATE_KEY_PASSWORD
  assert.doesNotThrow(() => checkReleaseSigning(env, '0.2.0-beta.3', publicKey))
  assert.doesNotThrow(() => checkReleaseSigning({ ...env, SNAP_DESK_SIGNING_PRIVATE_KEY_PASSWORD: '' }, '0.2.0-beta.3', publicKey))
  assert.throws(() => checkReleaseSigning({ ...env, SNAP_DESK_SIGNING_PRIVATE_KEY_PASSWORD: 'wrong-password' }), /预检失败/)
  assert.throws(() => checkReleaseSigning(env, '0.2.0-beta.3', 'invalid'), /公钥不匹配/)
  // 临时私钥与仓库内的公钥不成对，预检必须拒绝。
  assert.throws(() => checkReleaseSigning(env, '0.2.0-beta.3'), /公钥不匹配/)
  const probe = join(directory, 'payload.txt')
  writeFileSync(probe, 'payload')
  assert.throws(() => signFiles([probe], { ...env, SNAP_DESK_SIGNING_PRIVATE_KEY_PASSWORD: 'wrong-password' }, '0.2.0-beta.3'), /签名失败/)
  signFiles([probe], env, '0.2.0-beta.3')
  const signature = readFileSync(`${probe}.sig`, 'utf8')
  assert.doesNotThrow(() => verifyUpdaterSignature(Buffer.from('payload'), signature, publicKey, '0.2.0-beta.3'))
  assert.throws(() => verifyUpdaterSignature(Buffer.from('modified'), signature, publicKey, '0.2.0-beta.3'), /签名验证失败/)
  assert.throws(() => verifyUpdaterSignature(Buffer.from('payload'), signature, publicKey, '0.2.0-beta.4'), /未绑定当前应用版本/)
})

test('仓库内的更新公钥是有效的 minisign 公钥', () => {
  const lines = Buffer.from(readPublicKey(), 'base64').toString('utf8').trim().split(/\r?\n/)
  const key = Buffer.from(lines[1] ?? '', 'base64')
  assert.equal(key.length, 42)
  assert.equal(key.subarray(0, 2).toString(), 'Ed')
})

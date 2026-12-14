// package.json 的版本决定当前系列（主版本.次版本），只在换系列时修改；Cargo/npm 必需的字面量由此生成。
// 发布与打包使用的完整版本由 version.mjs 按提交数计算。
import { readFileSync, writeFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const defaultRoot = fileURLToPath(new URL('../', import.meta.url))
/** 应用 crate：版本写入它的清单与 Cargo.lock 条目；snap-core 等内部 crate 不单独发布，保持 0.0.0。 */
export const APP_PACKAGE = 'snap-desk-gpui'
export const APP_MANIFEST = 'apps/desktop-gpui/Cargo.toml'

/** 校验版本，支持正式版及 alpha.1 / beta / rc.1 等预发布版本；source 用于错误提示。 */
export function parseVersion(version, source) {
  const semver = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*))?$/
  if (typeof version !== 'string' || !semver.test(version)) {
    throw new Error(`${source} 必须符合 主版本.次版本.修订版本[-预发布版本] 格式。`)
  }
  return version
}

/** 读取 package.json 中的版本。 */
export function readVersion(root = defaultRoot) {
  return parseVersion(JSON.parse(readFileSync(resolve(root, 'package.json'), 'utf8')).version, 'package.json version')
}

/**
 * 换系列后调用（npm run version:sync），只更新本项目版本，保留依赖版本和锁定信息。
 * 先计算并检查所有文件，再写入变化，避免结构异常时只同步了一部分文件。
 * root 可指定临时目录，供定向测试使用，不需要 Rust 编译。
 */
export function syncVersion(root = defaultRoot) {
  const version = readVersion(root)
  const changes = []
  const update = (file, transform) => {
    const path = resolve(root, file)
    const before = readFileSync(path, 'utf8')
    const after = transform(before)
    if (after !== before) changes.push({ path, after })
  }
  const updateJson = (file, transform) => update(file, text => {
    const value = JSON.parse(text)
    transform(value)
    const newline = text.includes('\r\n') ? '\r\n' : '\n'
    return `${JSON.stringify(value, null, 2)}\n`.replace(/\n/g, newline)
  })
  updateJson('package-lock.json', lock => {
    if (!lock.packages?.['']) throw new Error('package-lock.json 缺少根包信息。')
    lock.version = version
    lock.packages[''].version = version
  })

  // 按 TOML 段定位，禁止全局替换，以免改到恰好同版本的第三方依赖。
  const appName = new RegExp(`^name\\s*=\\s*"${APP_PACKAGE}"\\s*$`, 'm')
  const updateToml = (file, header) => update(file, text => {
    // split 保留捕获的段头：sections[index - 1] 是该段的段头。只认 [package] / [[package]]，
    // 清单里 [[bin]] 段同样写着 name = "snap-desk-gpui"。
    const sections = text.split(header)
    const indexes = sections.flatMap((section, index) =>
      index > 0 && /^\[\[?package\]\]?\s*$/.test(sections[index - 1].trim()) && appName.test(section) ? [index] : [])
    if (indexes.length !== 1) throw new Error(`${file} 必须包含唯一的 ${APP_PACKAGE} package 段。`)
    const index = indexes[0]
    if (!/^version\s*=\s*"[^"]+"/m.test(sections[index])) {
      throw new Error(`${file} 中 ${APP_PACKAGE} package 段缺少 version。`)
    }
    sections[index] = sections[index].replace(/^(version\s*=\s*")[^"]+(".*)$/m,
      (_, prefix, suffix) => `${prefix}${version}${suffix}`)
    return sections.join('')
  })
  // 捕获组保留原段头和换行，依赖段内容保持不变。
  updateToml(APP_MANIFEST, /(^\[[^\r\n]+\][^\r\n]*\r?\n)/m)
  updateToml('Cargo.lock', /(^\[\[package\]\]\r?\n)/m)

  for (const { path, after } of changes) writeFileSync(path, after, 'utf8')
  console.log(`版本已同步：${version}（更新 ${changes.length} 个文件）`)
  return version
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) syncVersion()

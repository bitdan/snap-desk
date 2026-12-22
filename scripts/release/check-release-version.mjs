// 发布流水线校验标签：必须是 VERSION 对应的正式版或测试版，手动推送写错的标签会在构建前停止。
import { appendFileSync } from 'node:fs'
import { readVersion } from '../build/version.mjs'

const tag = process.env.GITHUB_REF_NAME ?? ''
// 手动运行 Release 工作流时可能误选分支；只能在标签上发布。
if (process.env.GITHUB_REF_TYPE !== 'tag') throw new Error('发布流水线只能在标签上运行，请使用“发版”工作流。')
const stable = `v${readVersion()}`
const suffix = tag.startsWith(stable) ? tag.slice(stable.length) : null
if (suffix === null || !/^(-beta\.[1-9]\d*)?$/.test(suffix)) {
  throw new Error(`发布标签 ${tag || '(未设置)'} 必须是 ${stable} 或 ${stable}-beta.<编号>，请使用“发版”工作流创建标签。`)
}
// 后续构建与发布任务从这里取版本，不再各自读取。
if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, `version=${tag.slice(1)}\n`)
console.log(`发布版本校验通过：${tag}`)

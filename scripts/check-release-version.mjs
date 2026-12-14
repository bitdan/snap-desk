// 发布流水线校验标签：版本必须等于按标签所在提交算出的版本，手动推送写错的标签会在构建前停止。
import { appendFileSync } from 'node:fs'
import { channelVersion } from './version.mjs'

const tag = process.env.GITHUB_REF_NAME
// 手动运行 Release 工作流时可能误选分支；只能在标签上发布。
if (process.env.GITHUB_REF_TYPE !== 'tag') throw new Error('发布流水线只能在标签上运行，请使用“发版”工作流。')
const version = channelVersion(tag?.includes('-') ? 'beta' : 'stable')
if (tag !== `v${version}`) throw new Error(`发布标签 ${tag ?? '(未设置)'} 必须是 v${version}，请使用“发版”工作流创建标签。`)
// 后续构建与发布任务从这里取版本，不再各自计算。
if (process.env.GITHUB_OUTPUT) appendFileSync(process.env.GITHUB_OUTPUT, `version=${version}\n`)
console.log(`发布版本校验通过：${tag}`)

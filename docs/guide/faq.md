---
title: 常见问题
permalink: /guide/faq/
description: Snap Desk 常见问题：快捷键无效、macOS 截图黑屏与权限、离线识别翻译、费用、Linux Wayland 限制，以及如何反馈问题。
lead: 遇到问题先看看这里。没有找到答案，欢迎到 GitHub 提交 Issue。
---

## 快捷键按了没反应？ {#hotkey}

1. 打开主界面的“快捷键”页，看看是否提示冲突，是否被其他软件占用（截图软件、输入法、显卡软件经常会占用 <kbd>F1</kbd>～<kbd>F3</kbd> 或 <kbd>Alt</kbd> 组合键）。可以改成别的组合。
2. 用页面上的“开始检测”确认按键能不能被 Snap Desk 收到。
3. 检查托盘菜单里的“启用全局快捷键”是否勾选。
4. 临时可以用托盘菜单操作。

无法注册全局快捷键时（例如 Linux Wayland），可以在系统设置里把快捷键绑定到命令行动作：

```bash
snap-desk --action capture
```

可用的动作：`capture`（截图）、`pin`（贴图）、`record`（录屏）、`history`（剪贴板历史）、`translate`（翻译）、`shelf`（暂存架）、`ocr`（截图识字）。

## 能在脚本里截图或识字吗？ {#cli}

可以。`capture` 和 `ocr` 子命令不打开界面，在当前进程里完成后把结果写到标准输出，Snap Desk 是否在运行都不影响：

```bash
snap-desk capture                              # 按设置的格式和命名存入截图保存目录，输出文件路径
snap-desk capture -o shot.png --region 0,0,800,600
snap-desk ocr                                  # 截全屏并识别，输出文字
snap-desk ocr shot.png --json                  # 识别图片，输出含逐行位置的 JSON
snap-desk help                                 # 全部参数
```

- `--region X,Y,W,H` 使用物理像素坐标，主屏左上角为 `0,0`，左侧或上方的副屏是负数；识别图片文件时为图片内坐标。
- 识别使用“识别与翻译”里选择的 OCR 引擎；`--merge-lines` / `--keep-lines` 临时覆盖“自动合并换行”。
- `--json` 的 `provider` 是实际执行的引擎。系统 OCR 也会在 `selectedEngine` 中记录所选引擎，例如 macOS 上的 `apple-vision`。
- 退出码：`0` 成功，`1` 截图或识别失败，`2` 参数错误。
- Windows：安装版在安装目录里附带 `snap-desk.com`，在终端输入 `snap-desk`（不带扩展名）会自动使用它，终端等待命令结束并取得退出码；可把安装目录加入 `PATH`。独立 EXE 版没有它，请用 `cmd /c snap-desk.exe ...` 调用。中文乱码时先执行 `[Console]::OutputEncoding = [Text.Encoding]::UTF8`。
- macOS：程序位于 `Snap Desk.app/Contents/MacOS/snap-desk`；从终端运行时，“录屏与系统录音”权限要授予该终端应用。

## macOS 截图黑屏，或录屏提示没有权限？ {#macos-permission}

macOS 按应用签名记录“录屏与系统录音”授权。换了签名的新版本会让旧授权失效，即使开关仍然显示开启。在终端执行：

```bash
tccutil reset All io.snapdesk.app
```

然后退出并重新打开 Snap Desk，截图时按系统提示重新授权，再重启一次应用。

也可以在“系统设置 → 隐私与安全性 → 录屏与系统录音”里选中 Snap Desk，点“−”移除后重新添加。上面的命令会同时清除辅助功能、输入监控等授权，用到时按提示重新允许即可。

## 剪贴板历史按回车没有粘贴进去？ {#paste}

见[剪贴板历史的常见问题](../clipboard/#faq)。

## 识别和翻译可以离线用吗？ {#offline}

文字识别可以：PaddleOCR、Windows OCR、Apple Vision 和实验性的 WeChat OCR 四种离线引擎，其中 PaddleOCR 和 WeChat OCR 目前仅 Windows 可用。翻译使用在线服务，想不联网可以接入本机运行的 Ollama 等兼容服务。详见[文字识别](../ocr/#engines)和[翻译](../translate/#services)。

## 在线识别、翻译或更新连不上网络？ {#proxy}

默认使用系统代理。需要单独指定时，在主界面“通用”页的“网络代理”填写地址，如 `http://127.0.0.1:7890` 或 `socks5://127.0.0.1:1080`，在线识别、翻译、资源下载和应用更新都会使用它。本机和内网地址（如本机的 Ollama）始终直连，不走代理。

## 收费吗？ {#price}

Snap Desk 免费开源（GPL-3.0-only）。你自己配置的第三方在线服务（如 DeepL、OpenAI）可能按其规则收费。

## 我的截图和剪贴板会被上传吗？ {#privacy}

截图、录屏、贴图和剪贴板历史在本机处理和保存。使用在线 OCR 或图片翻译时，所选服务可能收到图片；在线文本翻译会发送待翻译文字。了解[哪些内容会发送给服务商，以及如何清理本机数据]({{ '/privacy/' | relative_url }})。

## Linux 上有哪些限制？ {#linux}

Linux 版目前是预览版。Wayland 会话下：

- 只支持单显示器截图；
- 录屏经过系统的屏幕共享授权，暂停 / 继续、键鼠特效和录制中标注仅 X11 可用；
- 剪贴板历史和划词翻译通过 Xwayland 工作，直接粘贴会退化为只复制。

## 怎么反馈问题？ {#feedback}

到 [GitHub Issue](https://github.com/bitdan/snap-desk/issues/new/choose) 提交，中英文都可以。请附上版本号、系统和复现步骤。主界面的“日志”页可以导出诊断包；分享截图、日志或诊断包之前，请先移除密钥和私人数据。

# SpryPic · 轻捷

> 本地批量图片压缩与加水印工具 · 原生性能，轻快不臃肿

[![License: MIT](https://img.shields.io/badge/license-MIT-3b82f6.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%20%2F%2011-lightgrey.svg)](#下载安装)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)
[![No telemetry](https://img.shields.io/badge/%E4%B8%8D%E8%81%94%E7%BD%91-%E4%B8%8D%E4%B8%8A%E4%BC%A0-22c55e.svg)](#隐私)

English: [README.en.md](README.en.md)

Windows 上的批量图片压缩与加水印工具。**Rust + egui/eframe**，纯原生 GPU 渲染，没有 Electron / WebView2 / .NET；不联网、不上传，一个 exe 拷走就能跑。

## 体积 · 占用 · 性能

| 项目 | 表现 |
|---|---|
| 体积 | 安装包约 **5.5 MB**；绿色版单文件 **11 MB**，无需安装任何运行时 |
| 依赖 | 无 Electron / WebView2 / .NET，只有 Rust 编译出的一个 exe |
| 内存 | 空载私有工作集约 **80 MB**（本机实测，含 OpenGL 驱动与系统字体） |
| 渲染 | egui + OpenGL 原生 GPU 绘制，启动即用；队列虚拟滚动，缩略图与预览后台解码 |
| 编码 | 全部真实编码器：JPEG 用 mozjpeg-rs（progressive + trellis 量化，同画质比 libjpeg baseline 小 30%~55%）、WebP 用 libwebp、PNG 用 oxipng + libdeflate 无损优化、有损 PNG 走中位切分调色板量化 |
| 批量 | 后台线程池并行压缩（默认 4 线程，可调 1~16），每张独立进度与节省率 |
| 文字 | 汉字走 DirectWrite 栅格化，小字号清晰；深浅色跟随系统、强调色与界面字体可换 |

| 浅色 | 深色 |
|---|---|
| ![](docs/screenshot-light.png) | ![](docs/screenshot-dark.png) |

## 近期重点功能

### 1.3.0（当前版本）

- **中 / 英双语界面**：界面文案、错误提示、对话框、预设与 toast 全部走统一词典（`src/i18n.rs` + `src/i18n_en.tsv`）；默认跟随系统语言，设置页可切「跟随系统 / 简体中文 / English」，立即生效并落盘；英文控件宽度单独适配
- **带水印不再压大**：「只加水印」不再写死最高质量重编码；压缩 + 水印超过原图时自动回退质量（最低 70），实在装不下会在结果说明里写明
- **GIF 与文件夹上限提示**：GIF 只输出首帧会在加入与开始时提示；文件夹超过 500 张或 4 层会明确说明「只取了前 500 张 / 深层未读取」；拖入文件夹同样递归展开
- **体验修复**：外观 / 语言两组「跟随系统」胶囊不再互相串扰；设置页滚动条收进弹窗内；关于弹窗底部内容不再被裁；英文「恢复初始设置」按钮与说明不再溢出

### 1.2.0

- **界面按设计稿重做**：左右侧栏同宽（24%，300~400px）；右侧压缩 / 尺寸调整 / 水印 / 输出 / 其他五张可折叠卡片（0.18s 过渡动画 + SVG 源文件图标）；底栏重设计（原始 / 输出 / 节省、进度与剩余时间、四态主按钮：开始 → 暂停 → 继续 → 重新）；队列状态图标、排序 / 筛选弹层、预览工具条与缩放、DirectWrite 汉字渲染
- 处理中关闭窗口先暂停并确认；处理中「节省」只按已完成项统计；尺寸调整卡片头部开关

### 1.0.0

- **水印系统**：文字 / 图片水印，九宫格定位、透明度、旋转、平铺与间距、边距、颜色；文字支持 `{name}` `{date}` 占位符；支持「只加水印，不压缩」与右侧同步预览
- **完整批量流程**：按质量 / 目标体积两档压缩、输出格式（保持原格式 / JPEG / PNG / WebP）、尺寸调整、EXIF 搬运、文件名模板、保存位置与重名策略、参数预设、暂停/继续、中断恢复、写入前自检

## 功能一览

- **两档压缩**：按质量（0–100，100 = 无损）或按目标体积（KB）；质量档下带 45 / 68 / 78 / 90 / 100 常用档位
- **输出格式**：保持原格式 / JPEG / PNG / WebP，选完有适用场景说明
- **前后对比**：拖动分割线看原图与结果，带真实体积、节省率、耗时
- **尺寸调整**：按百分比 / 最长边 / 指定宽高 / 自定义宽高，可锁宽高比例、不放大
- **EXIF 搬运**：方向归零、宽高按新尺寸改写，相机 / 镜头 / 时间 / GPS 原样带走
- **尽量不压大**：同格式重编码没占到便宜时直接沿用原文件；带水印时自动回退质量（跨格式的体积守卫还在补，见 `docs/BUG_1.3_size_guard_cross_format.md`）
- **文件名模板**：`{name} {suffix} {index} {date} {width} {height} {foldername}` 自由组合，自动避开非法字符
- **设置记忆 + 预设**：参数自动落盘；内置几种常用预设，也能把自己的参数存成预设
- **暂停 / 继续 / 防误关**：主按钮自动变暂停，空格键开始/暂停/继续；处理中关窗先确认；队列写进 `session.txt` 中断可恢复
- **写入自检**：输出目录不可写（只读 / 受控文件夹访问）提前拦下，并可一键改到程序目录

## 下载安装

| 方式 | 文件 | 说明 |
|---|---|---|
| 安装包 | `SpryPic-Setup-1.3.0.exe` | Inno Setup 打包，装到 `Program Files\SpryPic`（也支持免管理员装到用户目录），带开始菜单和可选桌面快捷方式，可正常卸载升级 |
| 绿色版 | `SpryPic.exe` | 单文件，拷到哪儿都能跑，配置写在 exe 旁边 |

当前版本：**1.3.0**。发布页：[Releases](https://github.com/leesing/spry-pic/releases)（含安装包与绿色版附件）。

**SHA-256（1.3.0）**

`
SpryPic-Setup-1.3.0.exe  80756E4773EA23B87F754A5040404CD2A2627C7F2041F9615154EFDD04B8C635
SpryPic.exe              01F929849CE4BA6C29664368F04786AED26173A7154F96A167B54F2C28F0B51F
`

> 校验方法：PowerShell 里 `Get-FileHash .\SpryPic-Setup-1.3.0.exe -Algorithm SHA256`。

**系统要求**：Windows 10 / 11（x64），不需要 .NET、不需要 WebView2。

## 快速开始

1. 拖图片或整个文件夹进窗口（也可以点「添加图片 / 添加文件夹」）
2. 右侧选压缩等级、输出格式、保存位置
3. 点右下角「开始压缩」，完成后点「打开输出目录」

命令行（批量 / 脚本用）：

```bash
SpryPic.exe <图片或目录>...                 # 导入并停在待处理
SpryPic.exe --auto <图片或目录>...          # 导入后立即开始压缩
SpryPic.exe --resize-width 1200 --auto ...  # 统一宽度 1200
SpryPic.exe --resize-long-edge 1920 ...     # 长边 1920
SpryPic.exe --out D:/导出 --auto ...        # 指定输出目录
```

## 构建

```bash
cargo run --release                      # 直接跑
powershell -File installer\build.ps1     # 出安装包（dist\installer\）
```

需要 Rust stable + MSVC 工具链；打包需要 Inno Setup 6（脚本会自动找）。

## 隐私

不发起任何网络请求，没有遥测、没有更新检查。所有文件读写都在你本机。

## 致谢

字体与图标资源见 [Cargo.toml](Cargo.toml) 与 `assets/`；界面用 [egui](https://github.com/emilk/egui)。第三方许可与版权归各自作者所有。

## 赞助

如果这个工具帮你省了时间，可以请我喝杯咖啡。
**前期赞助会全部用来购买大模型 token**——这个项目从界面到文档，
很多细活是拿 DeepSeek 的 token 一点点磨出来的。

<p align="center">
  <img src="docs/sponsor-alipay.jpg" width="340" alt="支付宝赞助二维码">
</p>

<p align="center">支付宝扫一扫 · 冷月(**星)</p>

## 许可

MIT，见 [LICENSE](LICENSE)。

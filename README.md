# SpryPic · 轻捷

> 本地批量图片压缩与加水印工具 · 原生性能，轻快不臃肿

[![License: MIT](https://img.shields.io/badge/license-MIT-3b82f6.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%20%2F%2011-lightgrey.svg)](#下载安装)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)
[![No telemetry](https://img.shields.io/badge/%E4%B8%8D%E8%81%94%E7%BD%91-%E4%B8%8D%E4%B8%8A%E4%BC%A0-22c55e.svg)](#隐私)

English: [README.en.md](README.en.md)

Windows 上的批量图片压缩与加水印工具。**Rust + CPUI 原生控件（纯 CPU 渲染）**，没有 Electron / WebView2 / .NET；
不联网、不上传，一个 exe 拷走就能跑。

> **2.1.0**：在 2.0.0 的 CPUI 原生界面（纯 CPU 软件渲染，取代 1.x 的 egui/OpenGL）之上，
> 补齐预览 1:1 细节层与 ICC 色彩管理、AVIF 收尾与 PNG 压缩档位。1.x（egui 版）源码保留在 git 标签 `v1.3.0`。

## 体积 · 占用 · 性能

| 项目 | 表现 |
|---|---|
| 体积 | 安装包约 **6.8 MB**；绿色版单文件约 **17.5 MB**，无需安装任何运行时 |
| 依赖 | 无 Electron / WebView2 / .NET，只有 Rust 编译出的一个 exe |
| 渲染 | CPUI 0.4.3 纯 CPU 软件渲染（Windows GDI 呈现），不依赖 GPU / 显卡驱动；队列虚拟滚动，缩略图与预览后台解码 |
| 编码 | 全部真实编码器：JPEG 用 mozjpeg-rs（progressive + trellis 量化 + 两遍优化霍夫曼）、另带 JPEG 系数级无损重压（mozjpeg 转码，像素不变）、WebP 用 libwebp（method=5 + sharp YUV）、PNG 无损用 oxipng（快速 / 标准 / 极致三档 + 透明像素清理）、有损 PNG 走自研调色板量化（quantette）、AVIF 用 ravif（rav1e 纯 Rust，速度档 10，写入 EXIF 与 ICC `colr(prof)`） |
| 批量 | 后台线程池并行压缩（默认 4 线程，可调 1~16），每张独立进度与节省率 |
| 文字 | 界面与文字水印均用系统字体（可选字体、可搜）；简 / 繁 / 英三语；深浅色跟随系统，强调色可换 |

| 浅色 | 深色 |
|---|---|
| ![](docs/screenshot-light.png) | ![](docs/screenshot-dark.png) |

> 界面示意为 1.x 时期截图；2.0.0 布局与视觉基本延续，细节已按 CPUI 组件重排。

## 2.1.0 更新

- **预览真实性**：缩放百分比改按原图像素计算（100% = 1 图像像素对 1 物理屏幕像素，顶栏百分比可点 / 快捷键 `1`、`0` 切换 1:1 与适应窗口）；
  放大到基础预览（≤1600 px）不够用时按需后台加载 1:1 细节层（≤36 MP 全量解码；更大 JPEG 用 DCT 封顶 4096 附近并提示上限），
  原图、压缩结果、水印预览三层都支持；加载 / 失败 / 封顶在顶栏提示，切图与暂停会释放细节层内存。
  预览按嵌入 ICC（JPEG APP2 / PNG iCCP / WebP ICCP）用 `moxcms` 转到 sRGB 显示，AdobeRGB 实测与 LittleCMS 一致（±1）。
- **AVIF 收尾**：输出写入 ICC `colr(prof)` 盒（Pillow/libavif 可原样读出）；目标体积搜索探点 4 → 6，与 JPEG / WebP 对齐；
  暂停时若正在编码 AVIF 会明确提示「当前这张编码完成后才停下」。
- **PNG 压缩强度三档**（其他 → PNG 压缩强度，CLI `--png-effort 0|1|2`）：快速（oxipng preset 1）/ 标准（preset 3）/ 极致（preset 5），像素始终无损；
  实测 1320×820 界面截图 PNG：快速 214.6 KB / 0.5 s、标准 203.4 KB / 1.4 s、极致 196.8 KB / 10.2 s（原文件 258.6 KB）。
- **界面细节**：对比手柄固定预览区垂直中间、分割线与角标锚定可见画面，放大平移不跑出视口；右侧面板注释小字缩小、小标题加粗；
  开关轨道与滑条末端对齐（修掉 CPUI 空标签 8 px 尾隙）；自定义宽高改两行输入、窄窗口顶栏自适应收缩，不再裁掉输入框和加减号；
  锁定宽高比例时按选中图比例联动宽 / 高；勾选换成新一批待处理图时主按钮回到「开始压缩」并重置进度。

## 2.0.0 更新

### 界面与交互（CPUI 重写）

- **原生 CPUI 组件**搭建全部界面：自绘标题栏、右侧可折叠卡片、Sheet 式设置 / 关于面板（宽 520，中英文都不拥挤）、
  下拉菜单 / 选择器 / 取色器、模态确认框；只有中间预览区用 `custom_area` 自绘。
- **预览**：JPEG 用 zune-jpeg DCT 降采样解码（按 1600px 目标选档）+ LRU 缓存（14 张 / 128 MiB）+ 旧图层占位，切大图明显更快；
  滚轮缩放、放大后拖动平移、**圆形手柄**拖动分割线对比；未压缩前只显示整张原图与「原始 xx KB」，不出现分割线 / 手柄 / 「未处理」徽章；
  压缩结果或水印预览层就绪后才出现分割线、手柄与「压缩后 xx KB」/「水印预览」角标。
- **水印实时预览**：拖动水印滑块 / 改文字 / 换字体时，右侧「水印预览」层后台实时重算（latest-wins 单任务），压缩完成后切回真实结果不闪烁。
- **队列**：两行行高 68（文件名 + 路径，上下与 44px 缩略图居中对齐），斑马纹、选中强调条、平滑滚动、处理中自动跟随且手动滚动可接管、
  处理中旋转 Loader / 待处理空心圆 / 完成绿勾 / 失败红叹号 / 「已是最优沿用原文件」橙色跳过图标；文件名与路径各有 tooltip；
  排序筛选自绘图标（无边框）；缩略图按文件头魔数识别（扩展名骗人也能显示），解码失败显示占位图标不再重试。
- **控件细节**：胶囊开关统一左文字右开关；水印输入框 / 字体下拉统一标准高度；所有可点击控件 hover 手型、预览手柄专用 ↔ 光标、
  输入框 I-beam；预览顶部导航条左标题、中 `< 1 / N >`（单图隐藏）、右尺寸 / 倍率 / 全屏；队列顶部间距加宽。
- **深色模式**：修正预览角标（固定深色墨 + 成功色按对比度选字）、滑条未填充轨道（`muted` 抬到 `#40404a`）、
  开关圆点开启 / 关闭统一黑色、主按钮与自选强调色对比度（深色下过暗的强调色自动提亮到 3:1、浅色下过亮自动压暗到 2.2:1）；预览单独底衬色。
- **其他**：发布版隐藏控制台窗口（`windows_subsystem`），exe 内嵌图标与版本资源；
  设置 / 关于支持超链接（作者、GitHub）；文字水印支持选择字体（落盘，预览与输出一致）；中 / 繁 / 英三语，英文界面宽度适配。

### 压缩算法

- **目标体积贴边防过度降质**：`search_best` 在对数插值落到上边界时按区间跨步回退，并增加探点；
  基准 `photo_medium_q78`（210KB→目标 200KB）由 26.0KB/q42 修正为 197.2KB（PSNR 34.8→44.2），WebP 同理。
- **WebP 细调**：改用 `WebPConfig` / `WebPPicture`，`method=5` + `use_sharp_yuv=1` + `alpha_quality=100`；
  基准 `webp_photo_q85` 转 WebP：q80 体积 −3.4%，q65 体积 120KB→71KB。
- **PNG 无损加强**：`oxipng preset 3`（NONE/SUB/Entropy/Bigrams/BigEnt/Brute 多策略 + libdeflate 11）+ `optimize_alpha`
  （只清 alpha=0 的不可见 RGB）；真实 PNG 7 张实测总节省 7.8%→10.9%，单张再省 4~6%+，透明底印章最多再省约 14%。
- **ICC 色彩配置透传**：JPEG APP2 / PNG iCCP / WebP ICCP 抽取并挂回输出（跨格式保留、不受「保留 EXIF」影响），预算先扣 ICC 开销。
- **不压大守卫补全**：JPEG 高画质档（≥88）4:4:4 编大时回退同质量 4:2:0；**跨格式转换（如 JPEG→WebP）同样守住「不比原图大」**
  （沿质量轴回退并按需说明，PNG 无损输出变大时给出提示）——修掉 1.3.0 记录的已知问题。

## 功能一览

- **两档压缩**：按质量（0–100，100 = 无损）或按目标体积（KB）；质量档带 45 / 68 / 78 / 90 / 100 快捷档位
- **输出格式**：保持原格式 / JPEG / PNG / WebP / AVIF，选完有适用场景说明
- **前后对比**：拖动圆形手柄看原图与结果，带真实体积、节省率、耗时；支持滚轮缩放与放大后平移；缩放按原图像素真实比例显示（点击顶栏百分比或按 `1` / `0` 在 1:1 与适应窗口间切换，放大时按需加载 1:1 细节层）
- **尺寸调整**：按百分比 / 最长边 / 指定宽高 / 自定义宽高，可锁宽高比例、不放大
- **水印**：文字 / 图片水印，九宫格定位、透明度、旋转、平铺与间距、边距、颜色；文字支持 `{name}` `{date}` 占位符与系统字体选择；
  支持「只加水印，不压缩」
- **EXIF / ICC 搬运**：方向归零、宽高按新尺寸改写，相机 / 镜头 / 时间 / GPS 原样带走；ICC 始终透传
- **尽量不压大**：同格式重编没占到便宜沿用原文件；带水印自动回退质量；跨格式输出同样回退质量或不低于原图并提示
- **文件名模板**：`{name} {suffix} {index} {date} {width} {height} {foldername}` 自由组合，自动避开非法字符
- **设置记忆 + 预设**：参数自动落盘；内置常用预设，也能存自己的预设
- **暂停 / 继续 / 防误关**：主按钮四态（开始 / 暂停 / 继续 / 重新），空格键开始 / 暂停 / 继续；处理中关窗先确认；队列写进 `session.txt` 中断可恢复
- **写入自检**：输出目录不可写（只读 / 受控文件夹访问）提前拦下，并可一键改到程序目录
- **其他**：GIF 只输出首帧明确提示；文件夹导入上限（500 张 / 4 层）说明；单实例启动；拖放导入

## 下载安装

- 安装包：`dist/installer/SpryPic-Setup-2.1.0.exe`（Inno Setup，沿用 1.x 的 AppId，老用户覆盖升级即可，配置保留）
- 绿色版：直接运行 `SpryPic.exe`，设置优先读写 exe 同目录 `settings.ini`，其次 `%APPDATA%\SpryPic\settings.ini`

## 编码与性能强化（2.0.0）

- **错扩展名不再用错算法**：编码路径按文件头魔数识别真实格式（与预览/缩略图一致）。4K 的「.png 实为 JPEG」
  壁纸在「保持清晰」下从 **20.1s（当 PNG 做无损重压）→ 1.0s**，输出正确改回 `.jpg`。
- **缩略图加载提速**：JPEG 用 zune-jpeg DCT 降采样、PNG 逐行流式采样、BMP 只读需要的 128 行、WebP 用 libwebp 缩放解码；
  队列面板只预取可见行 + 下方 4 行，入队首屏只算前 12 张且不重复下单。实测 4K JPEG 79→25ms、23.7MB BMP 110→1ms、
  8.2MB PNG 117→93ms、4K WebP 239→65ms；缩略图解码失败会显示占位图标不再每帧重试。
- **暂停 / 停止即时回收 + 暂停改参数**：任务池改为可打断（阶段 / 搜索探点 / 量化循环都会检查取消标记），暂停或停止后
  在途任务立刻中断并放回队首，worker 用条件变量等待（0 CPU），并 `EmptyWorkingSet` 归还工作集；实测 26 张大图处理中
  WS 968MB → 暂停后 5MB、CPU 1 秒增量 0.00s；停止后 456MB → 9MB。暂停期间改参数 / 并发数会原地改写剩余任务并增减线程，
  恢复后剩余项按新参数跑（预置实测：前 4 张保持原尺寸，改「微信推送」后其余 22 张按 JPEG ≤1080 完成）。
- **JPEG 系数级无损重压**（其他 → JPEG 无损重压，或 CLI `--jpeg-lossless`）：mozjpeg 转码路径，只重编霍夫曼表与扫描脚本，
  baseline / progressive 两种都编取更小；真实 JPEG 实测省 3.6%~9.8%，像素逐字节一致（PIL 对比 True），0.5~2.7s 一张。
- **AVIF 输出**：`ravif` 纯 Rust 编码（8-bit、alpha、EXIF），`avif-decode` 解码右侧预览；速度档 10、按 worker 数分配线程
  （只选 1 张时吃满 4 线程）。4K 壁纸 1.2MB→213KB（3.6s，PSNR 42.8dB）、2.8MP 771KB→384KB（1.9s）、1080p PNG 1.6MB→164KB（1.3s）；
  目标体积 4K→200KB 搜索得 186KB（15.2s，2.1.0 起探点 4 → 6、ICC 写入 `colr(prof)` 盒）。
- 测试 **113 passed**（新增假 PNG 按真格式压缩、JPEG 无损像素一致/元数据开关、AVIF 往返/魔数、缩略图四格式快速路径、暂停重配池、PNG 三档无损、AVIF ICC、预览 1:1 细节层与 ICC 色彩管理等单测）。

## 构建

需要 Rust stable + MSVC C 工具链（`mozjpeg-sys` 编译 C 源码，AVIF 解码 `rav1d` 的汇编需要 PATH 里有 **NASM**）。
```bash
# 绿色版（产物 target/release/SpryPic.exe）
cargo build --release
cargo test --release

# 安装包（需要 Inno Setup 6；可选签名环境变量见 installer/build.ps1 头部）
powershell -ExecutionPolicy Bypass -File installer\build.ps1
```

CI（`.github/workflows/build.yml`）在 `main` 推送 / PR 时编译、跑测试并上传 `SpryPic.exe`。
压缩算法基准脚本（`spike/tools/`，本地开发用，未纳入仓库版本控制）见 `docs/CAESIUM_RESEARCH.md`。

## 与 1.x 的关系

- 1.x（egui + OpenGL）保留在标签 `v1.3.0` 与历史提交中；2.0.0 起主干是 CPUI 版。
- exe 名（`SpryPic.exe`）、安装目录 / AppId、配置与会话文件位置均与 1.x 保持一致，升级不丢设置。
- 2.0.0 已包含：AVIF 输出（ravif 编码、avif-decode 预览）、JPEG 系数级无损重压（「其他 → JPEG 无损重压」开关，mozjpeg 转码路径）、
  缩略图降采样解码、暂停中改参数 / 并发数即时生效并回收内存。
- 仍待做：窗口云母 / 亚克力、超大非 JPEG 细节层的内存峰值、AVIF 单张编码可中断（详见 `docs/ROADMAP_1.x.md` 与 `docs/CAESIUM_RESEARCH.md`）。

## 隐私

完全本地运行：不联网、不上传、无遥测；只有你主动点击「打开输出目录」或关于页链接时才会调用系统程序。

## 致谢

本项目站在一批优秀开源项目的肩膀上，感谢各位作者与维护者（第三方代码与资源版权、许可归各自作者所有）：

- **界面框架**：[CPUI](https://github.com/DEEIX-AI/cpui)（2.0 起全部界面，纯 CPU 软件渲染）、[egui](https://github.com/emilk/egui)（1.x 界面，保留在 `v1.3.0`）
- **编码 / 图像处理**：
  - [mozjpeg](https://github.com/mozilla/mozjpeg)、[mozjpeg-rs](https://github.com/imazen/mozjpeg-rs)、[mozjpeg-sys](https://github.com/kornelski/mozjpeg-sys)：JPEG 有损编码与系数级无损重压
  - [libwebp](https://chromium.googlesource.com/webm/libwebp)（经 [libwebp-sys2](https://github.com/qnighy/libwebp-sys2-rs)）：WebP 编解码
  - [oxipng](https://github.com/oxipng/oxipng)、[libdeflate](https://github.com/ebiggers/libdeflate)：PNG 无损压缩
  - [rav1e](https://github.com/xiph/rav1e)（经 [ravif](https://github.com/kornelski/cavif-rs)）、[rav1d](https://github.com/memorysafety/rav1d)（经 [avif-decode](https://github.com/kornelski/avif-decode)）：AVIF 编码与解码
  - [image-rs/image](https://github.com/image-rs/image)、[zune-image](https://github.com/etemesi254/zune-image)（zune-jpeg）、[png](https://github.com/image-rs/image-png)：通用解码与 JPEG DCT 降采样
  - [quantette](https://github.com/IanManske/quantette)、[palette](https://github.com/Ogeon/palette)：有损 PNG 调色板量化
- **算法思路参考**：[Caesium / libcaesium](https://github.com/Lymphatus/libcaesium)（Apache-2.0）——在 JPEG 无损重压、ICC 透传、PNG 调色板量化与「不压大」体积守卫上做了对标与调研；本项目为独立实现，未拷贝其代码。调研记录见 [`docs/CAESIUM_RESEARCH.md`](docs/CAESIUM_RESEARCH.md)。
- **字体与图标资源**：见 `assets/`，版权归各自作者。

## 赞助

如果这个工具帮你省了时间，可以请我喝杯咖啡。
**前期赞助会全部用来购买大模型 token**——这个项目从界面到文档，
很多细活是拿 DeepSeek 的 token 一点点磨出来的。

<p align="center">
  <img src="docs/sponsor-alipay.jpg" width="340" alt="支付宝赞助二维码">
</p>

<p align="center">支付宝扫一扫 · 冷月(**星)</p>

## 许可

MIT（见 [LICENSE](LICENSE)）。

# Caesium / libcaesium 压缩算法调研（2026-12-21，快速初评）

> 目的：在动计划 4 之前，先弄清 Caesium 到底做了什么、哪些值得我们借鉴、哪些不适用或成本太高。
> 信息来源：`Lymphatus/libcaesium` 当前 `main` 分支源码（Apache-2.0）：`src/jpeg.rs`、`src/png.rs`、`src/webp.rs`、
> `src/lib.rs`、`src/parameters.rs`、`src/utils.rs`，以及 libcaesium / CaesiumCLT README。
> 结论只代表当前版本，后续如要动手再按依赖版本复核。

## 1. 一句话结论

Caesium 的算法本身并不复杂：JPEG 用 mozjpeg（像素级重编 + 一个系数级无损优化开关），PNG 无损用 oxipng / 有损用
imagequant 调色板量化，WebP 用 libwebp 的 `quality`/`lossless`，目标体积是「质量轴上的普通二分」。
**我们在目标体积搜索、PNG 调色板量化、体积兜底上已经比它更细**；真正值得借鉴的是：
① JPEG 系数级无损重压（但 `mozjpeg-rs` 不支持，成本高）；② 元数据的 ICC 透传 + 「只保留方向」最小 EXIF；
③ 把「候选方案实际编码比大小后取小」的思路用于色度采样/量化路径；④ Caesium 没做的 WebP 细调（method / sharp_yuv /
alpha / near_lossless）反而是我们更容易超过它的地方。**不建议照搬它的目标体积二分和 PNG 量化策略**（我们已更好）。

## 2. libcaesium 各格式实际策略

### JPEG（`src/jpeg.rs`、`parameters.rs`）
- 默认参数：`quality=80`，`chroma_subsampling=Auto`，`progressive=true`，`optimize=false`，`preserve_icc=true`。
- 入口：若指定了宽或高，先解码缩放、再套元数据再编码；否则直接拿原始文件字节编码（不先解码成像素，除非 lossy 路径内部解码）。
- `optimize=true`（无损档 `lossless()`）：`jpeg_read_coefficients` 读出 DCT 系数 → `jpeg_copy_critical_parameters` →
  `optimize_coding=true` → 如 `progressive=false` 则清空 `scan_info`（走 baseline）→ `jpeg_write_coefficients`。
  不重新量化，只重写熵编码/扫描脚本，通常小 10–15%。
- `optimize=false`（有损档 `lossy()`）：mozjpeg 解码成像素（YCbCr 等原色彩空间）→ `jpeg_set_defaults` →
  **只有 `chroma_subsampling != Auto` 时才改采样因子**（444 / 422 / 420 / 411）→ `dct_method=JDCT_ISLOW`、
  `optimize_coding=true` → `jpeg_set_quality(q)` → 默认 progressive 扫描脚本写出。
  注意：所谓 `Auto` 实际就是 libjpeg 默认（3 通道默认 4:2:0），**不是自适应内容判断**。
- 元数据：`keep_metadata=true` 时 `jpeg_save_markers` 保留 COM + APP0..APP15 原样写回；否则
  `preserve_icc=true` 只保留 APP2(ICC)；`keep_rotation` 可在剥离其它元数据时只写一个 26 字节的最小 Orientation EXIF。
- 边界：没有「不超过原图」保护（可能压完更大）；无 ICC 解析，只按 marker 搬运。

### PNG（`src/png.rs`）
- 默认参数：`quality=80`，`optimization_level=3`，`force_zopfli=false`，`optimize=false`。
- 无损（`optimize=true`）：`oxipng::optimize_from_memory`，`Options::from_preset(level.clamp(0,6))`；
  `force_zopfli` 时用 Zopfli 迭代 15 次（输入 >2MB 则 5 次）；`!keep_metadata` 时 `strip = Safe`。
  不做调色板归约（除非 oxipng preset 自己做）。
- 有损（`optimize=false`）：`lodepng::decode32` → `imagequant`（`set_quality(0, png.quality)`，**GPL-3.0 系依赖，我们已换成 quantette**）
  → `remapped` → 调色板里 `alpha==0` 的颜色统一置 `(0,0,0,0)` → `lodepng` 调色板编码；
  `keep_metadata` 时用 `img-parts` 写回 ICC/EXIF。没有「色数搜索」，quality 直接喂给 imagequant。
- `quality` 对 PNG 无损档不生效；无损/有损由 `optimize` 布尔开关决定，而不是质量阈值。

### WebP（`src/webp.rs`）
- 默认参数：`quality=80`，`lossless=false`；`optimize` 在整个库里对 WebP 实际上走 lossless（文档也提示可能更大）。
- 用 `webp` crate 的 `AnimDecoder` 解帧，`has_animation` 时逐帧用 `WebPConfig`/`AnimEncoder` 重新编码（保留动图）；
  单帧 `Encoder::from_image` → `encode(quality)` 或 `encode_lossless()`。
- 没有设置 `method`、`use_sharp_yuv`、`alpha_quality`、`near_lossless`、`preset` 等 libwebp 细节参数。
- 元数据：`keep_metadata` 时用 `img-parts` 写回 ICC/EXIF。

### 目标体积（`src/lib.rs::compress_to_size_in_memory`）
- 路径入口：未要求缩放且原文件 `<= max_output_size` → 直接复制原文件返回。
- 否则：`tolerance = max * 2%`；初值 `quality=80`，`last_less=0`，`last_high=101`，最多 10 次尝试：
  在 `quality` 处编码 → 若 `<= max` 且 `max - size < tolerance` 命中；否则更新上下界
  `quality = ((last_high + last_less) / 2).clamp(1, 100)`；相邻两次 quality 相同则跳出，取当前结果；
  到 quality=1 仍超标时由 `return_smallest` 决定返回最小结果还是报错。
- **只搜质量轴，不在目标体积内自动缩尺寸**（缩放是入口前置参数）；PNG 的 `quality` 传给 imagequant 上限，
  没有按色数二分。TIFF 则枚举几种无损算法取最小。

### 通用
- `keep_rotation` 生成最小 26 字节 EXIF Orientation（`build_orientation_exif` / `set_exif_orientation`），
  在与 `keep_metadata` 并用时负责保留旋转信息；文件类型用 `infer` 按魔数识别。

## 3. 对照 SpryPic 当前实现（`sprypic-cpui/src/encode.rs`、`png.rs`）

| 维度 | Caesium / libcaesium | 我们目前 | 结论 |
|---|---|---|---|
| JPEG 有损 | mozjpeg，optimize_coding，默认 progressive，采样 Auto=4:2:0 | mozjpeg-rs `progressive_balanced`，trellis/去振铃，q≥88→4:4:4，目标模式按 bpp≥0.9 定 444 | 我们画质/体积策略更主动；可补「444 vs 420 实编取小/更优」 |
| JPEG 无损 | 系数级重压（不重编码像素） | 无（`mozjpeg-rs` 是像素级编码器，不带系数级 API） | Caesium 独有，借鉴成本高 |
| PNG 无损 | oxipng preset 0..6 / zopfli | oxipng + 滤镜策略 + 可逆归约，保留透明 RGB | 相当；可加「level 预设」让用户选速度/体积，zopfli 不宜作默认 |
| PNG 有损 | imagequant(GPL) 按 quality，无搜索 | 自研 median-cut + quantette(MIT) + 精确调色板快路 + alpha 预算 + 目标模式色数搜索(16..256) | **我们更强**，不借鉴其实现 |
| WebP | 仅 quality/lossless，支持动图 | `WebPEncodeRGBA(quality)`，可转 WebP | 都缺 method/sharp_yuv/alpha 等细调，**这是最值得补的** |
| 目标体积 | 质量轴二分（初值 80，2% 容差，≤10 次） | `search_best` 插值 + 最多 4 轮缩尺寸 + PNG 色数二分 + 无损缩小余量 | **我们更强**；可参考其早停/尝试次数上限控耗时 |
| 元数据 | 默认剥离，可保 ICC / 仅保方向 | 默认保留 EXIF，ICC 未专门处理 | 借鉴：ICC 透传、最小 Orientation EXIF 选项 |
| 体积保护 | 基本没有（除目标体积入口） | 大而全：同格式变大沿用原文件、带水印/缩放回退、PNG 无损装不下优先量化等 | 我们已有核心承诺，保持并用基准守住 |

## 4. 可借鉴程度与建议（给计划 4）

**P0 低风险、可优先做（约 1～1.5 天）**
1. **WebP 细调**（不来自 Caesium，但正是它没做的）：改用 `libwebp-sys2` 的 `WebPConfig` 设置 `method`（速度/体积折中，
   例如 4）、`use_sharp_yuv=1`、`alpha_quality`、图形类 `near_lossless` 可选项；用基准脚本对比体积与 PSNR。
2. **ICC 透传 + 最小 EXIF**：参考 libcaesium 的 `preserve_icc` / 26 字节 Orientation EXIF 思路；在 `keep_exif=false`
   时给一个「仅保留方向」策略，既减体积又保隐私；在 `keep_exif=true` 时检查现在丢 ICC 的场景。
3. **JPEG 色度采样策略补全**：参考我们的 bpp 阈值，再加「q 高/小图先编 444 与 420 各一版，在体积预算内取体积更小且
   画质不降」或简单质量分档，避免 87→88 的体积断崖。
4. **目标体积搜索早停**：借鉴 Caesium 的 2% 容差 / 尝试次数上限思路，评估把 `search_best` 的轮次按图片大小收紧，
   或首猜更接近（如 80/85 与插值结合），测批量耗时。

**P1 中等（约 1～2 天）**
5. **PNG oxipng 档位化**：把 `optimization_level` 0..6 类似的想法落到设置（快速/标准/极限），并在基准里量化「多花几秒省多少」；
   默认保持现状或 3 档。
6. **候选方案实编取小**（libcaesium 对 TIFF 枚举算法取最小的泛化）：如 PNG 无损 vs 量化在阈值附近两版都编取小（我们现在是
   margin 经验值），JPEG 444 vs 420 在边界档位实编取小；注意用基准验证耗时增量。

**P2 高成本 / 暂缓（不建议本轮）**
7. **JPEG 系数级无损重压**：Caesium 最独特的功能，但需要能读写 JPEG 系数的库；`mozjpeg-rs 0.9` 只有像素级编码 API。
   若要做，需要引入/实现 JPEG transcoder（增加编译体积/风险），且与「默认压缩」流程耦合低（更像独立无损模式）。
8. **动图 WebP / TIFF / GIF**：属于计划 5 格式范围；注意动图 WebP 在当前管线里可能被当首帧静态处理，需要先确认。
9. **OxiPNG Zopfli 默认化**：压缩率提升有限、耗时可能到分钟级（尤其非 release），只适合做可选极限档。

**不建议照搬的部分**：有损 PNG 的 imagequant 路径（GPL 且我们的 quantette + 精确调色板 + 搜索已更细）、
质量轴朴素二分（我们的插值 + 缩尺寸 + 色数搜索已更强）、`Auto` 色度采样（实际就是固定 4:2:0，没有智能判断）。

## 5. 基准样本与对比脚本（本轮搭好）

- 样本生成：`python spike/tools/gen_bench_samples.py [--force]` → `spike/bench_samples/`（14 个确定性合成样本，合计约 6.7 MB）：
  - 照片类 JPEG：高分辨 q92、中等 q78、低质量 q35（测「重编变大沿用原文件」）、竖图、全景、灰度；
  - PNG/图形：1920×1200 软件截图、平滑渐变、透明 logo、64px 图标、透明照片、随机噪点（近不可压）；
  - WebP：有损照片 q85、无损扁平图（测转有损/重编收益）。
- 对比脚本：`python spike/tools/bench_compress.py [--configs ...] [--samples ...] [--caesium <caesiumclt>]`
  - 调用 `sprypic-cpui` 新增的**无窗口批处理模式**（`--report <jsonl>` + `--mode/--quality/--target-kb/--format/--out`，
    只用于基准/脚本，不建窗口、不读写用户配置；正常 GUI 行为不变）；
  - 每个样本记录 源/输出字节、节省率、尺寸、实际质量/色数、耗时、`KEPT/SKIPPED/GREW` 标记、灰度 PSNR（近似，alpha 不单独计）；
  - 按 config 汇总总节省率、平均 PSNR、墙钟耗时；结果写 `spike/results/bench-compress.json`；
  - 若提供 `--caesium`（CaesiumCLT 可执行文件）则额外跑一组 `caesium_q80` 对照；本机目前未安装 CaesiumCLT，脚本会跳过并提示。
- 预置 config：`keep_detail`、`smaller_q85/q80/q65/q50/q35`、`target_200kb/target_100kb`、`webp_q80`、`jpeg_q80`、`png_q80`。

## 6. 首轮基准运行结果与发现（2026-12-21，本机 G4560）

运行：`python spike/tools/bench_compress.py --configs keep_detail,smaller_q80,smaller_q65,target_200kb`
（14 个样本 × 4 组，全量约 25 秒），明细在 `spike/results/bench-compress.json`：

| config | 总节省 | 平均 PSNR | 墙钟 | KEPT | GREW |
|---|---|---|---|---|---|
| keep_detail | 4.9% | 36.48 | 5.38s | 8 | 0 |
| smaller_q80 | 64.1% | 36.36 | 3.92s | 3 | 0 |
| smaller_q65 | 76.1% | 33.43 | 3.89s | 3 | 0 |
| target_200kb | 82.4% | 32.52 | 11.65s | 6 | 0 |

**基准暴露出的现有问题（计划 4 可直接列入）**：
- **目标体积贴边时严重过度降质**：`photo_medium_q78`（210.1 KB）目标 200 KB，实际输出 **26.0 KB / q42**；
  单独实测 q81=197.2 KB、q82=200.3 KB（205,107 B，刚好超过 200×1024=204,800 B 约 0.15%）。
  原因：`search_best` 起手 q85 略超目标，第二探点按规则落到中点 q42（26 KB），此后对数插值从 26 KB 跨到 210 KB，
  余量比例把下一猜推到 q84/q83/q82，连续 3 次都只超一点点，5 次探点耗尽后只剩 q42 的 `hit`。
  WebP 同类：`webp_photo_q85`（335.5 KB）目标 200 KB 输出 28.3 KB / q42。
  → 建议：色度采样/体积曲线起点更保守（或保留一次二分保底）、按“超出比例”回退小步长、放宽探点上限（如 6–8 次），
  或者在贴边时把最后几个整数质量顺序试完。这是当前最明显、修起来性价比最高的一项。
- `keep_detail` 在合成小图上 8/14 命中 KEPT（q90 重编反而变大），说明「不把文件压大」兜底在正常工作；
  但默认档对高质量小照片/WebP 的收益有限，可考虑参考 Caesium 的默认 q80 思路或做内容/格式相关档位。
- 截图/透明 logo 走精确调色板路径，输出 PSNR=inf（像素完全一致）且体积大降，符合设计预期；
  `noise_1200` 在 200 KB 目标下缩到 717×538 并量化（PSNR 15.4），说明像素级 PSNR 对强噪点图只适合横向相对比较。


## 7. 0.7.0 已落地的低成本项与复测（2026-12-21）

按第 4 节 P0 清单做了 4 项（PNG 档位化等 P1、JPEG 系数级重压等 P2 暂未做），同配置复测
`spike/tools/bench_compress.py --configs keep_detail,smaller_q80,smaller_q65,target_200kb`（基线副本在
`spike/results/bench-compress-0.6.1-baseline.json`）：

| config | 总节省（旧→新） | 平均 PSNR（旧→新） | 墙钟（旧→新） |
|---|---|---|---|
| keep_detail | 4.9% → 4.9% | 36.48 → 36.48 | 5.38s → 5.77s |
| smaller_q80 | 64.1% → 64.2% | 36.36 → 36.22 | 3.92s → 3.73s |
| smaller_q65 | 76.1% → 76.8% | 33.43 → 33.38 | 3.89s → 3.29s |
| target_200kb | 82.4% → **77.5%** | 32.52 → **33.94** | 11.65s → 11.41s |

- **`search_best` 贴边修复**：`photo_medium_q78` 目标 200 KB：26.0 KB / q42（PSNR 34.80）→ **197.2 KB**（PSNR 44.22）；
  `webp_photo_q85` 目标 200 KB：28.3 KB / q42 → **197.1 KB**（PSNR 35.18）。`target_200kb` 汇总体积变大是因为
  不再浪费预算，平均 PSNR +1.42 dB。实现：插值值落到 `b-1` 且区间宽 >2 时按 `(b-g)/4`（至少 2）往回跨一步；
  lossy 目标搜索探点上限 5 → 6。
- **WebP 细调**（`method=5` + `use_sharp_yuv=1` + `alpha_quality=100`）：`webp_photo_q85` 源转 WebP，
  `smaller_q80` 310,048 → 299,520 B（−3.4%，灰度 PSNR 41.75→40.68），`smaller_q65` 119,992 → 71,296 B（−40.6%，
  PSNR 33.92→33.55；新输出 RGB PSNR 33.32 dB）。耗时略增（该样本 0.3–0.5s 级）。
- **ICC 透传**（`src/icc.rs`）：JPEG APP2 分段（>65519B 自动拆分）/ PNG iCCP（libdeflater zlib）/ WebP ICCP（VP8X 0x20 位）；
  不受 `keep_exif` 影响，目标体积 / 水印预算扣除 ICC 开销。JPEG / PNG / WebP 三容器单测覆盖。
- **JPEG 高画质 4:4:4 → 4:2:0 回退**：质量 ≥88 且同格式重编反而 ≥ 原图时，用同质量 4:2:0 再编一版，
  能压小就用并提示（`高画质档改用 4:2:0 色度采样以避免体积变大`）。实测 PIL baseline q90 4:2:0 源 101,670 B：
  旧逻辑沿用原文件，新逻辑 78,952 B（−22%）。
- 未做 / 后续：PNG oxipng 档位化（P1）、JPEG 系数级无损重压（mozjpeg-rs 无 API，P2）、动画 WebP/TIFF/GIF（计划 5）。

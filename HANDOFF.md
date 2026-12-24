> **2026-12-21 合并说明**：CPUI 版（原独立 crate）已并入 `main`，仓库根目录就是产品 crate（包名 `sprypic`，
> 产物 `target/release/SpryPic.exe`，版本 **2.0.0**，CPUI `=0.4.3`）。旧 egui 版保留在标签 `v1.3.0`。
> 下文是 0.4.0 时代写的交接文档，里面的路径（如 `sprypic-cpui/src/...`）已批量按仓库根替换；历史记录仅供追溯。
> 同时修掉了 1.3.0 记录的「跨格式输出体积守卫」问题（`docs/BUG_1.3_size_guard_cross_format.md`），测试 92 passed。

# SpryPic CPUI 版 · 下一轮交接文档（0.4.0 → 0.5.0）

> **2026-12-20 更新：0.5.0 已完成**（第二部分 6 项问题），**0.6.0 已完成**（用户 4 项小修 + 「三、后续开发计划」计划 1~3：
> 对比手柄语义、设置/关于右侧覆盖面板、文字水印字体选择），已打包绿色版 `dist/sprypic-0.6.0.exe` 与安装包
> `dist/installer/SpryPic-CPUI-Setup-0.6.0.exe`；**0.6.1 已修正体验细节并出安装包**（图标/隐藏控制台、Sheet、超链接关于页等）；
> **0.7.0 已修复深色模式可读性（见「八」）并落地计划 4 的低成本项**（目标体积贴边修复、WebP 细调、ICC 透传、JPEG 4:2:0 回退），
> 已打包 `dist/sprypic-0.7.0.exe` 与 `dist/installer/SpryPic-CPUI-Setup-0.7.0.exe`，`cargo test --release` 87 passed。
> 后续：计划 4 剩余 P1/P2（PNG 档位化、更大范围候选实编取小、JPEG 系数级重压）、计划 5、计划 6。
> **2026-12-21 晚 0.7.0 后续小修（未升版本/未打包）**：CPUI 升级至 **=0.4.3**（文字渲染与 Windows 呈现修复，深色主题 token 未变、我们的主题补丁仍保留）；
> 深色开关圆点改黑；队列顶部操作区间距加大；缩略图改按魔数识别（修复「.png 实为 JPEG」缩略图转圈，失败标记 `thumb_failed`）；`cargo test --release` 89 passed。

> 写于 2026-12-19 23:25（GMT+8）。本文档供新对话直接接手使用：先读完「一、当前状态」和「六、CPUI 踩坑清单」，
> 再按「二、下一轮要修复的 6 个问题」逐条做；「三、后续开发计划」是再往后的大方向，不要求本轮一次做完。
> 用户明确要求：**本轮只记录，先不开始做**；后续每个较大阶段做完后打包一个绿色版 exe 交给用户测试。

---

## 一、当前状态（0.4.0）

- 产品：**SpryPic（轻捷）**，本地批量图片压缩 + 文字/图片水印，纯 CPU 渲染，不联网。
- 本目录：`D:/AI Agent/SpryPic/spry-pic/`（独立 crate，`cpui = "=0.4.0"`，Rust 2021）。
- egui 原版（对照参考）：主仓 `src/`（egui 0.38），当前冻结不改，仅作为体验与算法参照。
- 最新产物：`dist/sprypic-0.4.0.exe`（约 9.9 MB，单文件绿色版，无外部 DLL）。
- 历史产物：`dist/sprypic-0.1.0 ~ 0.4.0.exe`。
- 测试：`cargo test --release` → **70 passed**（编码 / EXIF / PNG / 量化 / 模型 / 持久化 / i18n 简繁英扫描 / 缩放后不膨胀 / 只加水印 / digits_for / 示例名截断）。
- 本机环境：Intel Pentium G4560（2 核 4 线程 @3.5GHz）、2×4GB DDR4-2400、GTX 750 2GB、Windows 1920×1080@96DPI。
- Rust 工具链要先 `export PATH="/c/Users/Administrator/.cargo/bin:$PATH"`。
- 用户已实测并决定：**完全转向 CPUI 开发**；本版只追求整体框架、功能与体验对齐 egui 版，不 1:1 复刻视觉细节。
- 资源管理器右键集成：用户已明确**暂不做**。

### 源码结构（`src/`，共约 1.23 万行）

| 文件 | 行数 | 作用 |
|---|---|---|
| `main.rs` | ~4380 | `SpryApp` 全部界面与状态：标题栏、队列、预览工具条、参数卡片、状态栏、对话框、持久化、事件循环 |
| `preview.rs` | ~970 | 预览区：`custom_area` + `App::paint` 自绘双图层对比、缩放平移、分割线、角标、遮罩、后台解码 |
| `encode.rs` | ~2170 | 单张编码：格式解析、缩放、锐化、水印、JPEG(mozjpeg-rs) / PNG(oxipng+quantette) / WebP(libwebp-sys2)、目标体积搜索、体积兜底、EXIF 回写 |
| `model.rs` | ~649 | `Settings` / `QueueItem` / 枚举（`CompressMode` `OutFormat` `ResizeMode` `PxMode` `Conflict` `ThemeMode` `Accent` `ItemStatus`…） |
| `persist.rs` | ~1100 | `%APPDATA%\SpryPic\settings.ini` 读写（600ms 防抖）、预设（内置+自定义）、`session.txt` 崩溃兜底 |
| `thumbs.rs` | ~240 | 后台缩略图/元数据 Worker：**双优先级队列**（Thumb 优先于 Meta）、最多 4 线程；另含 egui 版遗留的预览注解 |
| `watermark.rs` | ~312 | 水印绘制：文字水印用 **GDI `CreateFontW`** 栅格化成 alpha 遮罩（可扩展选字体），图片水印、平铺、九宫格、旋转 |
| `i18n.rs` + `i18n_en.tsv` + `i18n_zh_hant.tsv` | ~578 / 350+ | 简体原文即 key；英译与繁中（台湾用语）TSV；`t/tf/tr`、`Lang::{Zh,En,ZhTw}`、`LangChoice`；测试会扫描 `src/*.rs` 里裸中文字面量 |
| `fontlist.rs` | ~288 | 扫描系统字体族名（设置页字体选择用；文字水印选字体可复用） |
| `bench.rs` | ~82 | `SPRYPIC_BENCH=<out.json>` 帧耗时采样钩子 |
| `exif.rs` / `png.rs` / `quant.rs` | ~1290 | EXIF 读写搬运、PNG 无损/量化、调色板量化 |

### 关键流程速查（`main.rs` 函数 → 行号为 0.4.0 时大致位置，改过后以函数名为准）

- 状态字段：`SpryApp`（第 121 行起）
  - 运行：`phase: Phase::{Idle,Running,Paused,Done}`、`pool: Option<Pool>`、`progress/shown_progress`、`auto_follow: bool`
  - 预览：`preview: PreviewPane`、`preview_key: Option<(usize, Option<PathBuf>, Option<PathBuf>, u64)>`、`last_run_rev: Option<u64>`
  - 外观：`store: persist::Store`、`theme_mode`、`accent`、`lang_choice`、`applied_appearance/applied_accent/applied_locale`、`font`
  - 卡片折叠：`compress_open/resize_open/wm_open/out_open/other_open`、`suffix_auto`、`wm_img_touched`
  - 延迟弹框：`out_dir_ask_at`、`out_dir_dialog_open`、`wm_kind_ask_at`、`wm_kind_dialog_open`、`wm_kind_switching`
  - 其他：`sort_filter_icon`（自绘图标缓存）、`queue_sort`、`queue_filter`、`preview_full`、`last_pos/last_size/last_max`、`bench`
- `sync_appearance`（~333）：应用主题/强调色/语言到 CPUI（自定义强调色走 `Theme::light().with_accent(c)`）。
- `add_files`（~653）：展开文件夹（上限 500 张 / 4 层）→ 入队 → 所有项推 `Kind::Meta`，前 `THUMB_PREFETCH=24` 张立刻推 `Kind::Thumb`。
- `start`（~738）：校验水印/输出目录 → `settings.index_width = digits_for(checked_n)` → 构建 `Job{idx,seq,src,settings}` → **`selected = jobs[0].idx`、`preview_key=None`** → `Pool::spawn(jobs, concurrency, waker)`。
- `poll_thumbs`（~545）/ `poll_pool`（~568）：`Done`/`Failed` 时若 `auto_follow` 则 `selected = i`；全部完成后 `phase=Done` + Toast。
- `sync_preview`（~1016）：`preview_key = (selected, before_path, after_path, settings_rev)`；`after` 只在 `item.out_path.is_some() && last_run_rev == Some(rev)` 时给出；变化则 `preview.set_paths(before, after)`。
- `titlebar`（~1088）：自绘标题栏（`decorations(false)` + `drag_window`），设置/关于按钮，三键 `caption_button`（46×44）。
- `queue_panel`（~1259）：顶部操作区 px(12) + 通栏队列行（`ui.list(n).row_height(ROW_HEIGHT=84)`）；行内 4px 选中条 + checkbox + 44px 缩略图 + 三行文字（标题/路径/体积·尺寸，截断 + `ui.tooltip`）+ 右侧纯图标状态；`.show()` 后 `ui.scroll_to_row(&list_resp, selected)`（`follow && selected < n`）、`ui.top_row(&list_resp)` 预取 24 行。
- `center_panel`（~1682）：空态拖放区 / 工具条（上一张、文件名、序号、下一张、尺寸、缩放、全屏）/ 计算 `mask = waiting || (busy && preview.is_loading())` 后 `preview.set_single(wm_only)`、`set_mask(mask)`、`set_blocked(modal)`、`preview.ui(ui)`。
- `settings_panel`（~1855）：右栏 352px，`ui.scroll()` 内：参数方案标题 + `compress_card` → `resize_card` → `watermark_card` → `other_card` → `output_card`（输出在最底下）；渲染后做 `suffix_auto` 跟随（注意：先处理 `act.suffix_edited` 再自动跟随）。
- `status_bar`（~1981）：高 64，左「原始/输出/节省」（`justify_between`，数值 `font_bold`），中进度条 + ETA，右四态主按钮 + 停止 / 打开输出目录。
- 卡片自由函数：`compress_card`（~2650）、`resize_card`（~2790）、`watermark_card`（~3028）、`output_card`（~3204）、`other_card`（~3450）。
- 对话框：`save_preset_dialog`、`settings_dialog` / `settings_dialog_body`（~2296/2310）、`about_dialog`（~2456）、`reset_confirm_dialog`、`close_confirm_dialog`。
- `impl App for SpryApp`（~3480 起）：`ui()` 主循环（预热 3 帧、后台消息、文件对话框结果、拖放、空格快捷键、`sync_preview`、窗口几何、自动保存、Toast、根布局、延迟弹框定时器、模态对话框、拖放悬停遮罩、bench、`dirty_at` 重绘）；`close_requested`；`paint(tag == preview::TAG)`。
- 小工具：`size_mode_of`、`apply_size_mode`、`resize_stats`、`rgb_u32`、`sort_filter_bitmap`（~3825，自绘「排序+漏斗」图标，64px 胶囊距离场抗锯齿）、`digits_for`（~3950）、`settings_rev`（~4140，含 wm 字段哈希）、`ratio_text`、`sample_parts` / `sample_name_elided`（~4026，优先截断 `{name}`）、`ext_for_sample`、`collect_images`、`probe_dir_writable`、`build_fonts`、`caption_button`、`focus_existing_instance`。

### `preview.rs` 结构

- 常量：`TAG = 0x5350_5631`、`MAX_EDGE = 1600`、`FIT_PAD = 24`、`RADIUS = 12`、`ZOOM_MIN/MAX = 1/8`、`WHEEL_K = 0.0018`、`DRAG_THRESHOLD = 4`、`DOUBLE_CLICK_MS = 400`。
- 后台：`load_preview(path)`（读整文件 → `image::ImageReader` → `into_decoder` → `DynamicImage::from_decoder` → `apply_orientation` → 长边 >1600 用 `thumbnail` → `to_rgba8` → `Bitmap::from_rgba`）；`spawn_loader` 单线程 FIFO；`Msg{serial, outcome}`。
- `PreviewPane`：`theme`、`job_tx/rx`、`waker`、`next_serial/before_serial/after_serial`、`before/after_loading`、`before/after: Option<Layer>`、`before_path/after_path`、`wm_preview/single/mask/blocked/anim_time`、`content_gen`、`split/zoom/pan`、`area`、`revision/snap`。
- `set_paths(before, after)`：**路径一变就清空对应层并立即发解码任务**（before 变化时重置 zoom/pan；after 变化只换结果层）；相同路径直接 return。
- `ui()`：`poll()` → `anim_time` → `handle_input`（`!mask && !blocked && before.is_some()`）→ `prepare_scaled` → `mask` 时每帧 `revision+=1` + `ui.request_repaint()`，否则 `bump_revision()`（`Snap` 比较）→ `custom_area(TAG, FILL, FILL).revision(revision).rounded(RADIUS)`。
- `handle_input`：滚轮锚点缩放；按下：双击复位 + 记录起点；拖动：放大时平移，未放大且 `!single` 时拖分割线（**任意位置拖动都改分割线**，见「后续计划 1」）；光标：放大 `Grab`，否则 `!single` 时 `ResizeHorizontal`。
- `paint`：`frame.rounded(area, RADIUS, theme.muted)`；无 before 时画「无法解码 / 解码中… / 选择一张图片预览」；有内容时棋盘格 `f.checker` → `draw_layer` 左/右（single 模式单张铺满）→ `corner_tag`（原始 / 压缩后 / 水印预览 / 未处理）→ `draw_divider` → `draw_hint`；`mask` 时最后 `draw_mask`（黑 0.42 遮罩 + 旋转弧线 + 「处理中…」）。
- `Layer::prepare`：按目标物理尺寸做定点双线性缓存（`resample_bilinear`），连续缩放时先最近邻、停手补一帧。

---

## 二、下一轮要修复的 6 个问题（用户 2026-12-19 23:23 原话）

> 以下每条先引用户原话，再写现状/根因/建议。**做之前先通读相关函数**；行号只作导航。

### 2.1 队列自动滚动：更平滑 + 不要抢用户的滚动

用户原话：
> 1、队列做了自动滚动，确实有效，希望自动滚动更平滑一点，但是压缩过程中或结束后，需要手动选中队列某一张后，才可以自行滚动；

现状：
- `queue_panel` 里 `let follow = self.auto_follow;`，`.show()` 之后 `if follow && selected < n { ui.scroll_to_row(&list_resp, selected); }`。
- `auto_follow`：`start()` 置 `true`；在 `poll_pool` 的 `Done`/`Failed` 里改 `selected`；在用户点队列行（`clicked`）、点预览「上一张/下一张」、`clear_queue`、`stop` 之外的交互里置 `false`。
- CPUI `ui.scroll_to_row(&resp, row)` 走 `Aim::Reveal`，`plan_rows` 里有 `setup.smooth`（`cpui-0.4.0/src/ui/list.rs`：`ScrollSetup::default()` 是否 `smooth=true`、`List` 是否有 `.animate()/.smooth()` 需确认；`scroll_to_row` 文档说「just enough to show row」，配合 `glide_to_row` 做平滑滚动）。平滑效果目前一般，且只要 `auto_follow` 为真就每帧调用，用户手动滚轮/拖滚动条时会被拉回去。

需求理解（需按此实现，必要时可在回复里向用户确认措辞）：
1. 自动滚动的动画更平滑（不要一跳一跳）；必要时把 CPUI 的 list 平滑滚动参数打开，或自己按 `top_row` + 目标行做缓动，或改成 `set_top_row` + 自主动画偏移。
2. **压缩进行中或结束后，用户用滚轮/滚动条手动滚动队列时，不要再自动拉回选中项**（当前会被每帧 `scroll_to_row` 抢回去）。
3. 用户**手动选中队列某一张之后**，才恢复「自动滚动跟随选中项」的能力（或在手动选中后从该行重新开始跟随；需要决定「压缩结束后选中某张是否继续跟随后续 Done」——建议：手动点选某行 `selected=该行`、`auto_follow=true`（重新锚定跟随）；但用户点选后下一张 Done 会立刻切走选中，可能又不符合预期；更安全的语义：手动滚动只暂停「滚动」，不暂停「选中跟随」？——实现前请把这两种语义理清：用户句子里的「才可以自行滚动」我理解为「才可以自动滚动」，即滚轮手动滚动 → 暂停自动滚动；手动点选某行 → 解除暂停，自动滚动恢复）。
4. 建议加字段：`user_scrolled_away: bool`（或 `follow_scroll_paused: bool`）。检测用户滚动：在 `queue_panel` 记录列表区域 `list_resp.rect()`，若 `ui.input().scroll.abs() > 0.01` 且指针在列表矩形内，或 `ui.top_row(&list_resp)` 在两帧间发生了非我方请求导致的变化，则置 `follow_scroll_paused = true`（并停止调用 `scroll_to_row`）；用户点击某行后清 `false`。暂停期间 `selected` 仍可跟随（左侧高亮换行，但不强制滚动），并可给滚动条外或列表顶部一个「回到当前项」的小按钮（可选，不强制）。
5. 平滑实现：`Aim::Reveal` 只在行不在视口时滚动，滚动距离可能是一整屏；想要平滑需要看 `ScrollSetup::smooth`（`cpui-0.4.0/src/ui/list.rs` 的 `glide_to_row` / `resume_goal` / `List::smooth` 之类方法），以及 `ui.set_top_row(&resp, row, offset)`（`Aim::Top` 立即生效）。先读源码确认可调项。

验收：20 张以上队列处理时，自动滚动平滑；处理中滚轮手动滚动后不再被拉回；手动点某行后恢复自动滚动；处理结束停留在用户最后选择的行。

### 2.2 处理中状态图标 → `IconName::Loader` 旋转；待处理圆圈压淡

用户原话：
> 2、处理中的状态图标改为CPUI图标库里的Loader，即带进度的主色圆圈动态旋转（IconName::Loader），如果不好实现，可以用loading动画图标，待处理圆圈颜色压淡；

现状（`queue_panel` 行末状态列，`Style::row().w(36).justify_center()`）：
- `Working`：`ui.container(Style::row().size(10, 10).rounded(5.0).bg(th.accent))`（实心圆点，静态）。
- `Pending`：`ui.icon(IconName::Circle).size(18).text_color(th.muted_foreground)`。
- `Done`：`ui.icon(IconName::Success).size(20).text_color(th.success)`；`Failed`：`Alert` + `th.danger`；`Skipped`：`Alert` + `th.warning`。

CPUI 0.4.0 事实（`cpui-0.4.0/src/ui/feedback.rs` 446~520）：
- `ui.spinner()` 是**辐条式**转圈（`spinner_leaf`：`SPOKES` 根短线，按 `elapsed` 选 `head` 旋转，颜色取 `ui.text_color.unwrap_or(theme.muted_foreground)`；`ctx.repaint = true` 自动持续重绘）。可用 `Style::text_color(th.accent)` 包一层让颜色变主色：`ui.container(Style::row().text_color(th.accent)).children(|ui| { ui.spinner().size(20); })`（需确认 `text_color` 能传下去；或 `ui.with_theme(ui.theme().with_...?)` 不合适，可用 `ui.row().text_color(...)` 或直接自绘）。
- 图标库自带 `IconName::Loader`（"A ring with a gap: loading."），但 `ui.icon` 不支持旋转。
- 备选 A（最省事）：直接用 `ui.spinner().size(20)`（辐条转圈，动画自带，颜色设为主色）。
- 备选 B（更贴用户说的 Loader 圆环）：`ui.canvas(20.0, 20.0).paint(|p| { ... })` 里用 `p.line(...)` 按 `ui.elapsed()` 画一段 ~0.74 圈的圆弧（照 `preview.rs::draw_mask` 的写法，`ui.request_repaint()` 每帧重绘），主色 `th.accent`、线宽约 2.2px。
- 备选 C：预生成 12/16 个旋转角度的 Loader `Bitmap`，按时间轮换（不建议，费内存）。
- 注意：CPUI 只在事件/重绘请求时出帧，动态图标必须保证每帧 `request_repaint`（`ui.spinner()` 内部已做；自绘要手动 `ui.request_repaint()`）。
- 待处理空心圆「压淡」：`th.muted_foreground.alpha(0.45~0.55)` 或 `th.border_strong`（比现在更浅）。

验收：处理中行右侧是旋转的主色圆环/转圈；待处理更淡；完成/失败/跳过保持纯图标。

### 2.3 预览区加载慢（「解码中…」停留久）

用户原话：
> 3、预览区的加载还是有点慢，无论是否在处理中自动切换预览还是未开始处理时手动选择切换，经常出现解码中这样的提示，egui版我测试觉得比这个快，基本是毫秒级或秒级；

现状与根因（`preview.rs`）：
1. `set_paths` 一变化就 `self.before = None` / `self.after = None`，界面立刻显示「解码中…」（没有旧图保留、也没有占位）；而 egui 版 `sync_preview` 注释明确「不清旧纹理：切到下一张时等新图回来再替换，避免中间空一截」。
2. 加载线程只有**一条**、FIFO（`spawn_loader`），**不跳过已过期任务**：快速切图或自动跟随时，先前排队的多个 `Job` 仍会逐个完整解码，最新那张要等前面全部解完（串行滞后）。`before` 和 `after` 也在同一条线程上先后解码。
3. 无缓存：同一张图每次切回都重新读盘 + 全量解码（先 `std::fs::read` 整个文件，再 `image` crate 纯 Rust 解码 24MP/50MP JPEG，`apply_orientation`、`thumbnail(1600)`、`to_rgba8` 多次拷贝）。G4560 上 50MP JPEG 单张可能 >1s。
4. 预览加载线程与缩略图 Worker 是两套独立线程（这点 egui 也一样），但 egui 的 `PreviewWorker` 把水印渲染也放在同一线程，且结果按 key 丢弃过期；更重要的是「旧图保留」让用户几乎看不到「解码中」。
5. `preview.rs` 的 `load_preview` 用 `image::ImageReader::new(...).with_guessed_format()?.into_decoder()?` → `DynamicImage::from_decoder`，强制拿到 `orientation()` 后 `apply_orientation`，再缩；其中 **EXIF orientation 可在缩略之后再应用** 或直接跳过（预览缩到 1600 后旋转代价很小，但整图 orientation 无大影响）。真正耗时是全量解码。
6. `Bitmap::from_rgba` 拷贝 + `to_rgba8` + `premultiply`（透明图）也在加载线程。

egui 版参照（`src/thumbs.rs` 200~290 行 `PreviewJob`/`PreviewWorker`/`load_scaled`；`src/main.rs` 1290~1360 `sync_preview`）：
- `load_scaled`：`image::open` → 长边 >1600 `thumbnail` → `to_rgba8`（没有 `fs::read` 整文件 + decoder 手工流程）。
- 结果 key 不匹配直接丢弃（`poll_preview` 里 `Some(msg.key) != self.preview_for`）。
- 拖滑块/按鼠标时（`ctx.input(|i| i.pointer.any_down())`）**不重新下单**，80ms 后再试；下一张到来前保留旧纹理。

建议（按收益排序）：
1. **保留旧图层直到新结果到达**：`set_paths` 不要立即 `before=None`；改为保留旧 `before`（给 `Layer` 记一个 `path` 或 `stale: bool`），等新 `before` 解码完成再替换；在旧图画面上可叠加一个很轻的加载指示（角落小 spinner 或标题栏转圈），而不是整块「解码中…」。切图时缩放/平移是否复位可保留现状（只在 before 真正切换时复位）或立即复位。
2. **加载器 latest-wins**：Job 队列只保留最新请求（`Mutex<Option<Job>> + Condvar`，新 Job 覆盖旧的；解码完 `before` 后检查 `serial == latest_before`，过期就丢弃并不再发 IO）；`before` 与 `after` 用两条线程/线程池并行解码。
3. **预览缓存（LRU）**：`HashMap<(PathBuf, mtime, len), (u32,u32,Arc<[u8]>)>` 或直接缓存 `Loaded`/`Bitmap`（限制 8~12 张、按总像素内存约 64~128MB 上限）；切回、参数变化（水印实时预览）不必重新读盘解码。
4. **更快的解码路径**：测一下 `image` crate 的 jpeg 解码耗时（临时 `eprintln!` 打点：`fs::read` / `from_decoder` / `thumbnail` / `to_rgba8` 各多少 ms）。若全量解码是瓶颈，可考虑：给 `image` 加 `rayon` feature（多线程解码，G4560 4 线程可快 ~2x，视 image 0.25 支持）；或引入 `zune-jpeg`（解码比 `zune`/`image` 默认 jpeg 快）；或做 **JPEG DCT 缩放解码**（只解 1/2、1/4、1/8 分辨率，类似 libjpeg-turbo `scale_num/denom` / libcaesium 的做法），预览只要 1600px，2400×3600 只需 1/2 或 1/4，快 4~8 倍；PNG/WebP 继续走 `image`。注意新增依赖对编译时间/体积的影响。
5. 处理中自动跟随（`poll_pool` 每次 `Done` 切 selected）导致高频解码：配合 2.1/2.2 的平滑跟随 + 缓存会明显改善；`preview_key` 已做路径去重。
6. 去掉重复拷贝：`load_preview` 里 `to_rgba8` 可只在需要 alpha 时走 RGBA；不透明 JPEG 直接 `into_rgb8` 再扩一份 RGBA 给 `Bitmap`（CPUI `Bitmap` 只吃 RGBA）。`premultiply` 仅透明图做。

验收：手动连续切图 / 处理中自动跟随，几乎不再看到整块「解码中…」；首张加载明显变快（目标 <200ms 级）；切回看过的图即时显示。

### 2.4 输出区胶囊开关位置：标签在左、胶囊在右

用户原话：
> 4、右侧输出区胶囊开关的位置放在右侧，说明文字放在左侧；

现状（`output_card`，~3204）：
```rust
ui.text(t("保存位置")).text_sm().muted();
let same = is_same_dir(&s.out_dir);
let pending = out_ask_at.is_some() || out_dialog_open;
let mut pick = if pending || !same { 1u8 } else { 0u8 };
ui.segmented(&mut pick).w_fill().children(|g| {
    g.item(0u8, t("原文件夹"));
    g.item(1u8, t("指定文件夹"));
});
```
目前「保存位置」单独占一行在上、分段控件另起一行撑满宽。改成同一行：左边 `ui.text(t("保存位置")).text_sm().muted()`，中间 `ui.spacer()`，右边固定宽度（例如 `.w(210)` 或不撑满、按内容宽）的分段控件；保持 32 高、和压缩卡片「指定质量 / 目标体积」同尺寸（此处右侧不撑满，但高度/圆角/字号一致）。注意保持原有延迟弹框逻辑不变（`pending/pick` 的计算要在 `segmented` 之前，`pick` 在 `segmented` 之后判 `pick==1 && same && !pending` 设 `out_ask_at`）。检查窄窗口（SETTINGS_W=352 内宽 328）够不够放。

### 2.5 自定义强调色下前景色判断（开关圆点/主按钮文字）

用户原话：
> 5、胶囊开关的颜色除了主题色跟随系统模式下，设置其他颜色后，胶囊里的圆点都会变成黑色（浅色模式下），主要按钮的背景颜色自动随主题色变动后，按钮上的文字颜色做判断，浅色按钮背景用黑色字，深色按钮背景用白色字；

现状与根因：
- `sync_appearance`（main.rs ~333）：
  ```rust
  let (light, dark) = match want_accent {
      Some(v) => {
          let c = Color::hex(v);
          (Theme::light().with_accent(c), Theme::dark().with_accent(c))
      }
      None => (Theme::light(), Theme::dark()),
  };
  ui.set_themes(light, dark);
  ```
- CPUI 0.4.0 `Theme::with_accent`（`cpui-0.4.0/src/theme.rs:397`）：
  ```rust
  let accent_foreground = if contrast(accent, white) >= contrast(accent, black) { white } else { black };
  ```
  `contrast` 是 WCAG 对比度（theme.rs:730）。对中亮度强调色（如我们色板里的 `0x2F6BFF`：对白 4.50、对黑 4.66）会选黑；`#7A5AF8` 灰紫、绿、橙等也会选黑 → 浅色模式下开关（`switch.rs:135` 开态 thumb 用 `theme.accent_foreground`）、主按钮文字、primary badge 等变成黑色。且浅色/深色两套主题都调 `with_accent`，结果一致变成黑（深色主题 CPUI 默认 `accent_foreground` 本来就是黑，见 `Theme::dark()` line 187）。
- 默认「跟随系统」不走 `with_accent`：浅色主题默认白字（`Theme::light()` line 144，默认蓝 #2563eb），深色主题默认黑字（line 187）——所以用户只在自定义颜色时看到异常。

修复建议：
1. 在 `sync_appearance` 里，对 `with_accent` 的结果**手动覆盖** `accent_foreground`（以及必要时 `danger_foreground` 不用动）：按强调色背景的感知亮度二选一 —— 亮底黑字、暗底白字：
   ```rust
   fn accent_fg(c: Color) -> Color {
       // 感知亮度（sRGB 线性化后加权）：> ~0.42 视为浅色背景用黑字，否则白字
       let lin = |v: f32| if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
       let l = 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b);
       if l > 0.42 { Color::hex(0x000000) } else { Color::hex(0xffffff) }
   }
   ```
   阈值用实测调：`#2F6BFF` 线性亮度约 0.18→白字 ✓；`#E07A1F`（橙）约 0.30~0.38→？；`#189A70` 约 0.25→白；`#7A5AF8` 约 0.20→白；亮黄/浅绿 → 黑。用户要求「浅色按钮背景用黑色字，深色按钮背景用白色字」，也可用简单 YIQ `0.299r+0.587g+0.114b > 0.6`（0~1）判断，但线性亮度更稳；建议把 6 个色板 + 常见颜色列出来目测确认对比度。
2. 同时覆盖 `accent_hover`/`accent_active` 对应的前景色？`accent_foreground` 只有一个字段（hover/active 时按钮文字仍用同一个 `accent_foreground`），只需保证 hover/active 变暗/变亮后仍可读；`with_accent` 在浅色主题下 hover/active 是 mix black 14%/28%，会比 accent 更暗，若 accent 本来选白字则 hover 后白字更稳；若 accent 选黑字，hover 变暗可能降低对比，可接受或自行计算。
3. 检查所有用到 `accent_foreground` 的控件：`button.primary()`、`badge.primary()`、`switch` 开态 thumb、`checkbox`/`radio`/`slider` 选中态、`segmented` 选中卡片（看 `segmented.rs` 是否用 `accent_foreground` 还是 `foreground`）、`progress` 等，改完在浅色/深色下分别用 6 个色板 + 系统色截图确认。

### 2.6 水印实时预览（参考 egui 版）

用户原话：
> 6、水印没有实时在预览区体现出来，你参考egui版的实现，注意调整水印参数后预览区的更新策略；

现状：
- `preview.rs` 只从磁盘读 `before_path` 和 `after_path`；没有「原图 + 当前水印设置」的合成预览。`paint` 里右层在没有 after 时画的是原图，只在角标写「水印预览」；`wm_only`（single）同样只显示磁盘上的 after（若有）或原图。
- `sync_preview`（main.rs ~1016）：
  ```rust
  let rev = settings_rev(&self.settings); // 已含 wm_on/wm_only/wm_text/wm_size/.../wm_angle
  let before = item.path;
  let after = if item.out_path.is_some() && self.last_run_rev == Some(rev) { item.out_path } else { None };
  let key = (selected, before, after, rev);
  if same return;
  preview.set_paths(before, after);
  ```
  改水印参数时 `rev` 变了、`after` 为 None（与上次相同）→ `key` 变了会调用 `set_paths(before, None)`，但 `set_paths` 里 `before == self.before_path && after == self.after_path` 直接 `return` → **什么都没发生**，预览不会重绘水印。
- `settings_rev` 已哈希 wm 字段（`wm_on/wm_only/wm_kind/wm_size/wm_opacity/wm_pos/wm_margin/wm_tile/wm_gap/wm_img_scale/wm_color/wm_angle/wm_text/wm_image`），key 层没问题，问题在 PreviewPane 不支持水印合成层。
- `watermark.rs::apply(img: DynamicImage, s: &Settings, stem: &str) -> DynamicImage` 已在本 crate 可用（文字用 GDI 栅格化，图片水印读 `s.wm_image`；`stem` 用于 `{name}` 占位符）。

egui 版实现（参照）：
- `src/thumbs.rs` 208~270：`PreviewJob { epoch, key, src, out, wm: Option<Settings> }`；`PreviewWorker` 在解码 `src`（`load_scaled`，长边 ≤1600 的 RGBA）后，如果 `out` 为空且 `wm.wm_on || wm.wm_only`，把缩放后的 RGBA 包成 `DynamicImage` 调用 `crate::watermark::apply(img, wm, &stem)`，把结果作为 `out` 发给界面；`poll_preview` 以 key 过滤过期结果。
- `src/main.rs` 1290~1360：`sync_preview` 把 `wm_rev`（水印字段哈希）与压缩参数一起哈希进 key，key 变为 `(selected, has_output, settings_rev)`；**同一张图、参数变了 → 忽略磁盘旧输出，按当前设置重新算**（`settings_changed` → `out=None`）；**正在拖滑块/按住鼠标时不重新下单**（`pointer.any_down()`，80ms 后再试）；切下一张不清旧纹理（等新图回来替换）。
- `compare_view`（`src/widgets.rs` 938+）：`single`（wm_only）时整张显示右层（带水印的预览）；右角标：有真实输出 →「压缩后 + 体积」绿色；否则水印开着 →「水印预览」无体积；否则「未处理」。

建议实现（CPUI 版）：
1. `PreviewPane` 增加水印输入：例如 `pub fn set_watermark(&mut self, wm: Option<WatermarkCfg>)`，`WatermarkCfg` 可直接传 `Settings` 克隆（只在 wm 开着时有意义），或传 `(Settings, wm_hash)`；`sync_preview` 里无论 `after` 是否变化，只要 wm 指纹变化就通知 PreviewPane。
2. 预览加载器 `Job` 增加 `wm: Option<Settings>` 与 `kind`（Before / After / WmPreview）：当 `after` 不存在且 wm 开着时，后台用 `before` 的缩略图（**直接用已解码的原图预览尺寸 RGBA/RGB，不要再读盘**）调用 `watermark::apply`（注意 `watermark::apply` 会 `to_rgba8()` 拷贝一次；预览尺寸 1600px 内，几十 ms 级；可接受，或直接在预览线程里做），把结果作为 after 层发回。`wm_preview` 角标保留；`wm_only` 时 single 模式显示这层水印预览（有真实输出时显示输出）。
3. 更新策略（关键）：
   - **只改水印参数、原图未变**：不重新读盘/解码原图；用缓存的原图预览像素（可在 `PreviewPane` 里缓存 `before` 解码后的 RGBA，或在加载线程缓存 latest）重新跑 `watermark::apply`，生成新的 after 层；按 `serial`/`wm_rev` 丢弃过期结果（latest-wins）。
   - **拖滑块/连续输入时防抖**：`ui.input().down` 期间不下单或每 ~80–120ms 下一单，松手后补最后一单（egui 是 `any_down` 时直接 `request_repaint_after(80ms)` 且不更新 `preview_for`）；避免每帧排几十个水印任务。CPUI 无 `request_repaint_after` 可靠触发，可在拖拽期间由预览区自己 `ui.request_repaint()`，或记录 `pending_wm_at: Option<Instant>` 并在 `ui()` 里每帧 `request_repaint` 直到松手。
   - **水印参数影响结果层**：改参数后 `last_run_rev != Some(rev)` → `after=None` → 自动退回水印预览层；已有输出文件时同理。
   - **水印无效时**（`wm_problem()`：文字空 / 图片路径不存在）：不画水印层（或画原图 + 角标未处理），不要让 `watermark::apply` 读失败路径 panic（它内部 `build_image_stamp` 失败会返回 `None` 原样返回，确认）。
   - 文本水印 `{name}` 占位符：预览用 `before` 文件的 stem（与 egui 一致，`watermark::apply(&img, &wm, &stem)`）。
4. `settings_rev` 已包含 wm 字段，`sync_preview` 的 `key` 里再加 wm 指纹或直接复用 `rev`；注意 `set_paths` 的早退条件，要拆成「路径变了」和「水印配置变了」两条独立触发。

验收：打开水印开关、改文字/字号/颜色/透明度/位置/旋转/平铺/边距/图片水印/只加水印，预览右层（或 single 层）在 ~百毫秒内实时更新；拖动滑块不卡顿、不闪、不排队；切到下一张图也带当前水印；压缩完成且参数未变时显示真实输出。

---

## 三、后续开发计划（用户要求记下，之后按此推进）

> 用户原话：
> 另外你记一下下一步的开发计划：
> 1、预览区改成只有中间按钮能拖动调节对比区域，滚轮放大后，鼠标可以拖动预览，在放大状态下，依然要可以拖动对比按钮，方便在放大预览后仔细对比压缩前后的细节；
> 2、弹窗尝试做成右侧面板覆盖弹出；
> 3、文字水印支持选择字体（调用系统自带的字体库）；
> 4、仔细完善压缩算法，确保在各种情况下都尽量不压的更大，caesium image compressor的压缩算法就非常好，只是UI界面比较老派，它也是开源的，你尝试参考它的压缩算法；
> 5、增加更多格式的支持；
> 6、亚克力、Mica、Mica Alt等效果的支持（做在设置页）。

### 计划 1：对比手柄的拖动语义（`preview.rs::handle_input`）

- **未放大（zoom ≤ 1.001）**：只有中间手柄（白色圆盘，半径 18px + 阴影/命中范围可放宽到 ~22px，圆心 `(img.x + img.w * split, img.y + img.h * 0.5)`）可按按下并拖动 `split`；点击/拖动图片其它区域不改分割线。
- **放大后（zoom > 1.001）**：在图片其它位置按下拖动 → 平移 `pan`；按在手柄上（把手柄位置按放大后的 `img` 矩形和 `pan` 计算）→ 拖动 `split`，不触发平移；滚轮缩放仍以光标为锚点。光标：悬停手柄 → `CursorIcon::ResizeHorizontal`；放大后非手柄 → `Grab`；拖动中保持对应光标。
- 手柄命中测试要用当前 `layout(area, dims, zoom, pan)` 算出 `img` 与圆心；`single`（wm_only）模式没有手柄、禁止 split 拖动。
- `draw_divider` 在放大/平移后保持画在 `img` 内（现有 `div_x = img.x + img.w * split` 已随 pan/zoom 走，但注意 `draw_divider` 目前按 `img.y..img.y+img.h` 画整条线，若放大后图超出预览区需按 `area`/`clip` 裁剪，现在 `f.rect` 未传 clip 参数，检查是否需要 `within(area)` 或裁剪）。
- 建议 `handle_input` 里先判断 `pressed` 时的命中（记住 `drag_mode: Option<DragMode::{Split,Pan}>`），拖动中沿用该模式，避免鼠标移出手柄后丢拖。

### 计划 2：弹窗改为右侧覆盖面板

- 目标：设置 / 关于不再用模态 `ui.dialog`，改成在右侧栏位置弹出覆盖面板（宽 `SETTINGS_W=352`，从标题栏底到状态栏上方全高，覆盖参数功能区；带标题 + 关闭按钮 + 自己的滚动），避免「预览区有内容时弹窗上鼠标始终 ↔」这类层级/交互问题。
- CPUI 0.4.0 可调研 API：`ui.overlay(Place)` / `ui.floating_panel(&mut (pos, size))` / `ui.drawer` / `ui.sheet("key")`（`cpui-0.4.0/src/ui/popup.rs`、`floating_panel.rs`、`app.rs`；确认 `Sheet`/`Drawer` 是否有 side/size 参数），或直接用绝对定位容器（`Style::absolute()`/`inset`/`right`/`top`/`bottom`）叠在右侧栏上方，手动管理开关状态与 `Esc` 关闭。
- 保留模态对话框的：存为预设、恢复初始设置确认、处理中关闭确认（这几个需要阻塞式确认）。
- 打开覆盖面板时预览仍应禁止交互（沿用 `set_blocked(modal)`），`Esc` 关闭，切换「设置 ↔ 关于」互斥。
- 注意 CPUI 布局两遍式：绝对定位/overlay 尺寸需实测，启动预热 3 帧与 `warmup` 逻辑保持。

### 计划 3：文字水印字体选择（系统字体库）

- `watermark.rs` 文字水印已用 GDI `CreateFontW`（~224 行）栅格化，只需要把字体名从写死改为设置项：`Settings` 增加 `wm_font: String`（默认空 = 现有默认字体/微软雅黑），透传到 `build_text_stamp` 的 `CreateFontW` 的 `pszFaceName`（宽字符，注意 GDI 字体名用英文族名或本地化名；`fontlist.rs` 能枚举系统字体族名，可复用）。
- `model.rs::Settings` 加字段 + `Default`；`persist.rs` 的 `Profile`（若水印参数不在 Profile 里则不用改；当前 Profile 只有压缩参数）+ kv 读写 + 重置逻辑；`watermark_card` 增加字体选择（复用设置页 `font_picker` 的 popover + 搜索列表形式，列表用 `fontlist::family_names(fontlist::system())`，外加「默认」空串项）；i18n 新词条（中/英/繁）；`settings_rev` 要哈希 `wm_font` 否则改了字体预览不刷新。
- 可选：把 `wm_font` 加入实时预览（见 2.6）。
- 注意 GDI `CreateFontW` 的 `lfHeight` 是像素高，字体族名不存在的回退；中文/日文/emoji 字形回退由 GDI 处理。测试：选「Microsoft YaHei」「SimSun」「Arial」「Noto Sans CJK」等看渲染与预览一致。

### 计划 4：完善压缩算法（参考 Caesium Image Compressor）

- 目标：各种情况下尽量不把文件压大，质量/体积策略更优；参考 Caesium Image Compressor（开源，GitHub: Lymphatus/caesium-image-compressor，以及其压缩引擎 libcaesium；开新对话时可先查其仓库当前实现/参数思路再动手）。
- 现状（`encode.rs`）：
  - JPEG：`mozjpeg-rs`（trellis、progressive、优化霍夫曼、过冲去振铃）；`quality_profile`：KeepDetail 90/92/100，Smaller 用用户质量，TargetSize 82 起；`encode_full`、`encode_chroma`；88 及以上 4:4:4；`encode_wm_budget`（带水印回退，地板 70 / 只加水印地板 50 已废弃）、`shrink_to_budget`（缩放后回退，地板 60）；同格式且未缩放、体积没占便宜 → 沿用原文件（`plain_compress_still_keeps_original_bytes`）。
  - PNG：`png::encode_lossless`（oxipng）+ `png::encode_palette`（quantette）做目标体积；`fit_target_png`（无损装不下先量化、色数下限 16；还装不下才缩尺寸）。
  - WebP：`libwebp-sys2` 有损，同走 `fit_target_lossy`（质量二分+插值）。
  - 目标体积：`fit_target_lossy` 4 轮缩尺寸，`search_best` 对数插值，`LOSSLESS_SHRINK_MARGIN` 等。
  - 尚未覆盖/可改进：带水印或缩放的 PNG 变大场景、WebP 输出质量与 effort/method（libwebp `config.method`、`use_sharp_yuv`、`near_lossless`）、JPEG 色度采样自动选择（按 bpp/内容）、渐进式开关、EXIF/ICC 处理（当前 keep_exif 保留 EXIF，ICC 可能被丢）、无损 PNG 的 filter/optimize 级别、目标体积搜索的速度（每次试编都很贵）、小图/已高度压缩图的「直接沿用原文件」判定扩展（不仅同格式未缩放）、`no_upscale`/`sharpen` 交互、`wm_only` 质量策略（当前 q92）、失败/边界（>16383 像素 JPEG、CMYK JPEG、16-bit PNG、动画 WebP/GIF 首帧）、多线程下编码器线程安全与内存峰值。
  - Caesium 的常见思路（需去仓库确认细节）：按格式/内容做质量估计与最小体积保护（输出不得大于输入时自动降质或原样复制）、JPEG 自动色度子采样（<90 用 4:2:0，>90 用 4:4:4 或扫描后比较）、可选的「lossless」模式（仅重压，不降质量）、PNG 无损优化（oxipng 级别）/有损调色板量化、WebP 有损质量+方法、保留 EXIF/ICC 选项、批量进度/取消。
- 要求：每条新策略配单测（用 `photo_rgb`/`make_jpeg_photo`/`gradient_png` 等夹具），保证 `out_size <= src_size`（用户明确要求「尽量不压得更大」——除 `wm_only` 只加水印与用户显式覆盖/目标体积无法满足等场景）；必要时在 UI 显示实际质量/回退说明（已有 note 机制）。
- 注意改 `encode.rs` 后跑全量 `cargo test --release`（很多回归测试依赖具体行为），并更新 README。

### 计划 5：更多格式支持

- 当前输入：`jpg jpeg jpe jfif png webp gif bmp tif tiff ico`（`is_supported`、文件对话框 filter、`collect_images`）；输出（`OutFormat`）：`Keep / Jpeg / Png / Webp / Avif`（**Avif 只有枚举、无编码器**，`format_desc` 写「AVIF 体积最小，目前还没接入编码器」）。
- 候选：输入增加 PNM/TGA/QOI/JPEG XL/HEIC 等（看 `image` 0.25 features：`pnm`、`tga`、`qoi`、`exr`、`hdr`、`avif`（解码 via dav1d/rav1e? image 的 avif feature 是解码还是编码？需确认）、`jxl` 无）；输出增加 AVIF（`ravif` crate 纯 Rust 编码，体积/编译耗时需评估；或 `libavif`/`libaom` 太重）、可选 GIF/BMP/TIFF 输出（一般没需求）、JPEG XL（`jpegxl-rs`/`libjxl` 重）。
- 改动面：`model.rs::OutFormat` + `encode.rs` 格式解析/`resolve_format`/`Format::container`/`ext`/`quality_profile`/`fit_target` 分支/`decode`（若加输入格式）+ `main.rs` 的格式下拉 `compress_card`、`ext_for_sample`、`format_desc`、`sample_name`、图标/预览解码（`preview.rs::load_preview` 用 `image` 解码，需同步 features）、i18n 词条（中/英/繁）、状态栏/测试。
- 先做技术选型（体积增量、构建时间、G4560 上编码速度、许可证），建议优先 AVIF 输出 + 轻量输入格式（QOI/TGA/PNM 成本低）；每加一个格式补往返测试。

### 计划 6：亚克力 / Mica / Mica Alt 窗口背景（设置页）

- 目标：设置页增加「窗口效果 / 背景材质」：关闭（默认，纯色）/ Mica / Mica Alt / 亚克力（Acrylic）；持久化到 `settings.ini`（`persist::Store` 加字段 + `reset_everything` 重置 + kv 解析），应用时调用 Windows DWM API。
- Windows API（`windows-sys` 已有 `Win32_Foundation`、`Win32_Graphics_Gdi`、`Win32_UI_WindowsAndMessaging`、`Win32_Globalization`、`Win32_System_Threading`；需要加 `Win32_Graphics_Dwm` 以及 `Win32_UI_Accessibility`? 不需）：
  - Windows 11 22H2+：`DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE=38, &value, 4)`，`DWMSBT_MAINWINDOW=2`（Mica）、`DWMSBT_TABBEDWINDOW=4`（Mica Alt / Tabbed）、`DWMSBT_TRANSIENTWINDOW=3`（Acrylic）；配合 `DWMWA_USE_IMMERSIVE_DARK_MODE=20` 与 `DWMWA_BORDER_COLOR=34`、`DWMWA_CAPTION_COLOR=35`（可选）。需要窗口有透明/非客户区延展：CPUI 是 `decorations(false)` 无边框自绘窗口；要 Mica 透出来，需窗口本身支持透明背景（调研 CPUI `Options::transparent(true)` 是否可用、客户区是否必须 `WS_EX_LAYERED` 或用 `DwmExtendFrameIntoClientArea(MARGIN{-1})` 让 DWM 把背景画进客户区，CPUI 的分层表面会不会盖住 Mica —— 这是最大风险点，先做 spike）。
  - Windows 10 / Win11 旧版：亚克力可用 `SetWindowCompositionAttribute`（`ACCENT_ENABLE_ACRYLICBLURBEHIND`，user32 未文档化 API，需手写结构体，`windows-sys` 里没有）或 Dwm 模糊；Mica 不可用则回退到亚克力/关闭。
  - 系统版本判断：`RtlGetVersion` 或 `GetVersionEx` 不可靠（manifest），可用 `ntdll!RtlGetVersion` 或注册表 `CurrentBuildNumber`。
- CPUI 侧：材质开启时主题背景/表面需改为半透明（例如 `Theme.background` alpha 0 或小 alpha，`surface` 用半透明，卡片/侧栏半透明让 Mica 透出），文字对比度仍要保证（浅色/深色模式都要）。用户机器是 Windows 10 还是 11 需确认（G4560 可能跑 Win10 或 Win11；先检测/测试）。
- 设置页 UI：下拉选择 + 说明 + 不支持时的禁用原因；i18n 中英繁；应用时机（启动 `main()` 建窗后需拿到 HWND —— CPUI `App` 里如何拿窗口句柄？查 `cpui::Window` / `ui` 是否有 `hwnd()` 或 `Window` 事件；或 `FindWindowW` 找标题 "SpryPic"——注意单实例与自定义标题）。若 CPUI 没暴露 hwnd，用 `windows_sys` `FindWindowW` 在首帧后取一次。
- 风险高，排最后；先做最小 spike（单独分支/实验代码）验证 CPUI 窗口 + Win 版本能否透出 Mica，再决定是否落地。

---

## 四、用户偏好与工作方式（必须遵守）

- 用户会自己完整测试，明确说过：「你不用自己测试，完成一个较大的阶段，打包一个绿色版给我，我来测试就行。」
  → 每个较大阶段：`cargo test --release` 通过 + 自己用 `drive.py`/`shot.py` 做关键走查（防止低级回归）→ 升版本号 → 复制 `dist/sprypic-<ver>.exe` → 更新 `docs/CHANGELOG_CPUI.md` 与项目日志 `D:/AI Agent/WorkBuddy/2026-12-19-10-05-55/.workbuddy/memory/2026-12-19.md`（新对话若日期变了写当天文件）→ `present_files` 交付 exe + 关键截图。
- 界面原则：优先使用 CPUI 原生组件与图标库，尽量减少自绘；自绘图标要符合 cpui-icons 规格（24×24 网格、2 单位描边、圆头圆角）。
- 已有 UI 规范：`D:/AI Agent/SpryPic/spry-pic/docs/UI-SPEC.md`（间距、颜色、状态叠加、光标、进度条、队列行、标题栏、布局等）；**与 CPUI 默认值冲突时以 CPUI 规范为准**。
- 回复语言：简体中文。用户要的是可直接双击运行的绿色 exe。
- 资源管理器右键菜单：明确暂不做。

---

## 五、测试、走查与打包流程

```bash
cd "D:/AI Agent/SpryPic/spry-pic/sprypic"
export PATH="/c/Users/Administrator/.cargo/bin:$PATH"
cargo check --release            # 快速类型检查（~2s，增量）
cargo test --release             # 70 个测试；注意 i18n 扫描测试会检查 src/*.rs 里所有中文字面量
cargo build --release            # 约 3 分钟（lto="thin", codegen-units=1, strip=true）
ls -l target/release/sprypic.exe
```

截图 / 驱动工具（在 `D:/AI Agent/SpryPic/spry-pic/spike/tools/`）：
- `shot.py`：启动 exe、找到标题含 `SpryPic` 的窗口、`SetWindowPos(24,24)`、等 `--wait` 秒后截客户区。
  `python spike/tools/shot.py --exe <exe> --title "SpryPic" --out <png> --wait 2.0 [--env K=V] [--arg ...]`
- `drive.py`：按客户区坐标驱动点击/截图；支持步骤：
  - `wait:S`、`click:X,Y`、`rclick:X,Y`、`move:X,Y`、`wheel:X,Y,DELTA`（负值向下滚）、`key:0x1B`（Esc）、`shot:<png>`（客户区）、`fullshot:<png>`（整屏，含系统文件对话框）。
  - `--env APPDATA=D:/.../spike/tmp-appdataN` 隔离配置；`DRIVE_ERR=<log>` 捕获 stderr；`CPUI_TRACE=1` 让 CPUI 输出帧/文件对话框 trace。
  - 用完 `taskkill //F //IM sprypic.exe` 收尾，并清理 `spike/tmp-appdata*`、`spike/out-cpui`、`spike/trace.log`、`spike/screens/_*.png`。
- 样本：`spike/samples/{01_preview, 06_broken, 07_names, 08_queue_1000, 09_switch_20}`。
- 注意：`dist/` 里运行 dist 产物时若 APPDATA 不可写会回退把 `settings.ini`/`session.txt` 写到 exe 旁边，打包后记得检查并清理 `dist/settings.ini`、`dist/session.txt`。

常用端到端命令：
```bash
dist/sprypic-0.4.0.exe --auto --out "D:/tmp/out" spike/samples/01_preview   # 自动压缩
SPRYPIC_BENCH=out.json SPRYPIC_BENCH_FRAMES=120 SPRYPIC_BENCH_DIR=spike/samples/07_names SPRYPIC_BENCH_AUTO=1 dist/sprypic-0.4.0.exe
```

---

## 六、CPUI 0.4.0 踩坑清单（已解决，别再踩）

CPUI 源码位置：`C:/Users/Administrator/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/cpui-0.4.0`（依赖 `cpui-icons-0.4.0`、`cpui-render-0.4.0`）。

1. **布局两遍式**：「上一帧量、这一帧排」，`fill()` / `h_fill()` 的高度下一帧才收敛 → `SpryApp` 启动空转 3 帧（`warmup` + `ui.request_repaint()`）。给固定栏位固定高度（标题栏 44、状态栏 64）；根结构：`ui.column().fill().bg(...)` → 顶栏 → `ui.row().fill()`（三栏）→ 状态栏。若改三栏结构，务必首帧截图确认没有塌陷。
2. **只在有事件时出帧**：后台线程完成用 `ui.waker()` 唤醒；`Waker` 必须拿到后存起来给 Worker/Pool/PreviewLoader。动画（遮罩转圈、折叠淡入、延迟弹框等待）要么每帧 `ui.request_repaint()`，要么用自带重绘的组件（`ui.spinner()`、`ui.progress` 等）。`request_repaint_after` 在 Windows 上不到点触发，不要依赖。
3. **模态文件对话框**：`ui.show_file_dialog(key, dlg)` 是**非阻塞**的，提交后下一帧才由事件循环弹出；对话框打开期间再调用会被忽略。结果在关闭那一帧通过 `ui.file_dialog_outcome(key) -> Option<FileDialogOutcome::{Chosen,Cancelled,Unavailable}>` / `ui.file_dialog_result(key)` 拿到。不要每帧重复调用（会连点/提示音/出问题）；需要延迟弹出时自己记 `Option<Instant>` + `ui.request_repaint()` 等动画走完、鼠标松开（`!ui.input().down`）再调一次（见 `out_dir_ask_at` / `wm_kind_ask_at` 写法）。
4. **自定义主题 `with_accent` 的前景判断**：`Theme::with_accent` 用 WCAG 对比度二选一，中等亮度色会选黑（见 2.5）。需要自行覆盖 `accent_foreground`。
5. **Dialog**：`ui.dialog("key")` 需要配合 `ui.open_dialog("key")/close_dialog("key")/dialog_dismissed("key")`；从窗口事件（`close_requested` 没有 Ui 句柄）触发弹窗时，首帧要补一次 `ui.open_dialog`（`close_confirm_dialog` 已处理）。
6. **`ui.icon` 只支持 `IconName` 或 `&Bitmap`**（`IconSource`），无旋转；要旋转/组合图标用 `ui.canvas(w,h).paint(|p| ...)` + `request_repaint()`，或预生成 `Bitmap`（`Bitmap::from_rgba(w,h,px)`，`ui.image(&bmp)` / `.icon(&bmp)`）。
7. **`ui.list` 虚拟列表**：`show(|ui,i| ...)` 只构建可见行；`.show()` 返回 `Response`，配合 `ui.scroll_to_row(&resp,row)`、`ui.top_row(&resp)`、`ui.set_top_row(&resp,row,offset)`；行高固定用 `row_height()`；`.fill()` 撑满剩余高度。`ui.list` 不给不可见行发缩略图请求 → 需要自己预取（`THUMB_PREFETCH`）。
8. **Toast**：`ui.toast(msg).key(hash).duration(...).success()/warning()/danger()/primary()`，Drop 时入栈；位置 `ui.set_toast_position(ToastPosition::BottomCenter)` + `ui.set_toast_insets(Edges{left,right,top,bottom})`；当前设成在预览区底部居中（left=SIDE_W, right=SETTINGS_W, bottom=STATUS_H+14；全屏预览时 left/right=0）。
9. **文本截断与 tooltip**：`ui.text(x).truncate()` 需要父容器约束宽度；`Element::response()` 落位拿 `Response`，再 `ui.tooltip(&resp, full_text)`。`ui.text(...).response()` 在队列行里已用。
10. **`Theme` / 颜色**：`ui.theme()` 返回 `Copy` 的 `Theme`；`Color::hex(0xRRGGBB)`、`.alpha(f32 0..1)`、`.mix(other, t)`；`th.is_dark()`；`ui.set_appearance/ set_themes / set_locale`。`Theme` 字段见 `cpui-0.4.0/src/theme.rs`（`background/foreground/surface/muted/muted_foreground/border/border_strong/accent/accent_hover/accent_active/accent_foreground/danger/success/warning/radius/...`）。
11. **样式链**：`Style`/Container 的 `.hover(|s| ...)`、`.active(|s| ...)` **必须在 `container(style)` 之后**（不是 `Style` 的方法）：`ui.container(style).hover(...).active(...).children_with_response(...)`。`Style::rounded(r)` 取代 `rounded_lg()` 之类；无 `rounded_full()`，用 `.rounded(r)`。
12. **文字 `t` 遮蔽**：`preview.rs::paint` 里不要写 `let t = self.theme;`（会遮蔽 `crate::i18n::t` 函数），历史已改名 `theme`。
13. **`i18n` 测试**：`src/*.rs`（除 `i18n.rs`）所有含 CJK 的字面量必须直接包在 `t("…")` / `tf("…")` 里且 key 同时存在于 `i18n_en.tsv` 与 `i18n_zh_hant.tsv`（占位符 `{}` 数量要一致；繁中为台湾用语）。新增中文文案时三处一起加。`i18n_en.tsv` 没有的 key 回退显示原文；测试 `hant_table_covers_every_key` 要求两个词典 key 完全一致。
14. **水印设置不落盘**：`persist.rs` 故意 `wm_on=false` / `wm_only=false`（不恢复开关，避免启动就带水印），但 `wm_text/wm_size/...` 会保存；测水印相关 UI 要在界面上点开关，不能靠改 ini 的 `wm_on=true`。
15. **系统字体**：`fontlist.rs::family_names(fontlist::system())` 返回族名列表（设置页字体选择器 `font_picker` 用 popover + `ui.list(...).h(240)`，别加 `.fill()` 否则高度被覆盖）。字体只在建窗时通过 `Options::fonts(FontSet)` 设置，改字体重启生效；若以后需要运行时换字体，先查 CPUI 是否支持（大概率需重建窗口/不支持）。
16. **图标缺口**：cpui-icons 没有「排序+筛选」组合图标、没有 resize 图标；0.4.0 已用自绘 `sort_filter_bitmap`（64px 胶囊距离场：线段+圆头）与 `IconName::Shrink`。`IconName::Success`=圆+对勾、`Alert`=圆+感叹号、`Circle`=空心圆、`Loader`=缺口圆环（`ui.spinner()` 是辐条转圈，不是 Loader 形状）。
17. **输入**：`ui.input()`（`pointer: Option<(f32,f32)>`、`pressed/down/scroll/secondary/middle_pressed`、`keys`、`shift/command`、`dropped/file_hover`…）；滚轮向下为正（`preview.rs` 取负号）。空格快捷键需 `self.text_focused` 与模态判断，避免输入框聚焦/弹窗时误触发。
18. **`ui.animate(key, target)`**：控制卡片正文淡入淡出；动画期间 CPUI 自己重绘。
19. **预览区快照**：`custom_area(TAG, FILL, FILL).revision(n)` 只在 `revision` 变化时重画 `paint`；内容变化（图层解码完成/失败/清空）要 `content_gen += 1` 并进 `Snap` 比较；遮罩动画期间每帧 `revision += 1` + `request_repaint()`。`paint` 里 `frame.rounded/rect/checker/text/stroke/pixels_scaled/measure/metrics` 等 API 见 `preview.rs` 现有用法。
20. **`struct App` 不能叫 `App`**（与 `cpui::App` trait 冲突），本版叫 `SpryApp`；`impl App` 有 `ui`、`paint`、`update`、`close_requested`。`cpui::run(options, app)`；`Options::new("SpryPic").size(w,h).min_size(...).decorations(false).fonts(...).position/centered/maximized/icon`。
21. **单实例**：`CreateMutexW("SpryPic_SingleInstance_v1")` + `FindWindowW("SpryPic")` 拉前已有窗口（`focus_existing_instance`）；改窗口标题会破坏它。
22. **自定义窗口按钮**：`caption_button` 用 `container(Style::row().size(46,44))` + `hover/active`；整条标题栏 `drag_window()`；按钮点击区在标题栏内仍可点；`close_requested` 里 `flush_settings + save_session`，处理中拦下并暂停弹确认；`ui.minimize_window / set_window_maximized / window_maximized / request_close / close_window`。
23. **`watermark::apply`**：签名 `apply(img: DynamicImage, s: &Settings, stem: &str) -> DynamicImage`；文字水印内部用 GDI（仅 Windows，`windows-sys` `Win32_Graphics_Gdi`），按图片宽高比例算字号（`wm_size`%），所以预览图（1600px）与最终输出（原尺寸）视觉比例一致（egui 就是在预览缩放图上 apply 的）。
24. **打包**：`dist/` 只放 exe，别提交运行残留；`Cargo.toml` 里 `[profile.release] opt-level=3, lto="thin", codegen-units=1, strip=true`，改依赖后编译约 3 分钟；`windows-sys` features 当前：`Win32_Foundation, Win32_Graphics_Gdi, Win32_UI_WindowsAndMessaging, Win32_Globalization, Win32_System_Threading`。发布版依赖：`cpui = "=0.4.0"`、`image 0.25`（jpeg/png/webp/gif/bmp/tiff/ico）、`mozjpeg-rs 0.9`、`libwebp-sys2 0.2 (static)`、`oxipng 10`、`quantette 0.6`、`palette 0.7`、`libdeflater "=1.25.2"`；`[dev-dependencies] jpeg-encoder = "0.7"`。
25. **dev 小技巧**：临时加 `eprintln!` 调试时用 `DRIVE_ERR=spike/trace.log` 收集 stderr；`CPUI_TRACE=1` 看 CPUI 内部 trace（帧绘制、file dialog 等）。改 `--release` 编译慢时先用 `cargo check --release` 过类型，再一次性 `cargo build --release`。

---

## 七、新对话开场建议

新开对话时可直接说：

> 读 `D:/AI Agent/SpryPic/spry-pic/HANDOFF.md`，按「二、下一轮要修复的 6 个问题」开始做 0.5.0；做完打包 `dist/sprypic-0.5.0.exe` 给我测试。规则照文档「四、用户偏好」来。

先做 2.1~2.6（顺序建议：2.5 颜色判断 → 2.4 输出卡片布局 → 2.2 状态图标 → 2.1 自动滚动 → 2.3 预览加载 → 2.6 水印实时预览；2.3 和 2.6 都动 `preview.rs`，可一起设计）。全部完成并自测 `cargo test --release` 后升版本到 **0.5.0**，再视剩余时间推进「三、后续开发计划」。

---

## 八、已修 bug（2026-12-21 用户反馈：深色模式可读性；0.7.0 已修复，保留根因记录）

> 用户原话要点：预览区 `{原始 xx KB}` / `{压缩后 xx KB}` 角标文字在深色模式下几乎不可见；各滑动条在深色模式下几乎不可见；
> 胶囊开关打开状态下只能看见白色圆点，hover 才能看见胶囊；深色模式下「添加图片」「开始压缩」按钮无边框无背景色可见。
> **0.7.0 已修复**，根因结论：
> 1. 角标 = 我们的问题（`corner_tag` 固定白底 + 主题前景色）→ 改固定深色墨，绿色角标按对比度选墨色。
> 2. 滑条未填充轨道 = CPUI 深色主题 token 问题（`muted` #27272a vs `surface` #1f1f23 对比 1.10）→
>    `dark_theme()` 把 `muted` 抬到 #40404a（对比 1.60）。
> 3. 开关打开只剩白点 / 主按钮无背景 / 滑条填充看不见 = 我们的问题：自选强调色（尤其深色）直接套到
>    深色主题上，与背景融在一起（用户多选深色强调色即可复现，如 `accent=1E3A8A`）。→ `sync_appearance`
>    按主题调色：`accent_for_dark`（对比 <3:1 向白提亮）、`accent_for_light`（<2.2:1 向黑压暗），
>    浅色前景用 `accent_fg`；**深色前景（开关圆点 / 主按钮文字）统一黑色**（用户反馈白点在彩色胶囊里突兀）。
>    单测：`dark_accent_is_lifted_before_use`、`dark_theme_accent_ink_is_black` 等 5 个。

初步排查线索（未改代码）：

1. **预览角标（大概率是我们的问题）**：`preview.rs::corner_tag` 固定用白底（`Color::hex(0xffffff).alpha(0.93)`），
   文字却用主题前景色 `t.foreground` / `t.muted_foreground`——深色主题下前景是浅色，白底浅字不可见。
   应改成固定深色墨水（如 `0x18181B` / `0x3F3F46`），或按角标底色的亮度选字色；绿色「压缩后」角标（success 底 + 白字）也需在深色下复核对比度。
2. **滑动条 / 开关 / 主按钮（待做最小复现判定）**：`sync_appearance` 用 `Theme::light()/Theme::dark()` + `with_accent`，
   深色下 `Theme::dark()` 的 `accent=0x3b82f6`、`accent_foreground` 默认黑色（我们自定义 accent 时才走 `accent_fg`）。
   先查 CPUI 自带深色主题下 Slider 轨道/已选段、Switch 轨道、Primary 按钮背景是否正常（可跑 `cpui` 自带 gallery / 最小例子），
   若 CPUI 正常则检查我们是否在某处覆盖了主题颜色（`set_themes` 与 `set_appearance` 顺序、`with_accent` 返回值、自绘颜色用了固定值）；
   若 CPUI 深色主题本身如此，则在 `sync_appearance` 里修补主题色字段或改用可控颜色。
3. 另外注意 `preview.rs` 内还有少量固定颜色（分割线阴影、手柄白盘/灰箭头、提示胶囊 `surface.alpha`），深色下可一并走查。
4. **（2026-12-21 基准测试新发现，计划 4 一并处理）目标体积贴边时过度降质**：`target_200kb` 下 `photo_medium_q78`
   （210.1 KB）只输出 26 KB / q42（q81=197 KB、q82=200.3 KB 仅超 204,800 约 307 B）；WebP 源同理。
   `search_best` 起手 85 略超后落到 q42，随后对数插值连续在 84/83/82 撞墙，5 次探点耗尽停在 q42。
   详见 `docs/CAESIUM_RESEARCH.md` 第 6 节；基准脚本 `spike/tools/bench_compress.py`。

---

## 九、2026-12-22 本地改进与真机回归（已并入 2.0.0 发布）

1. **错扩展名编码修正**：`encode::source_format` 改读文件头魔数（`sniff_format_bytes`，JPEG/PNG/WebP/AVIF），
   `run_at` 复用一次 `src_fmt`；假 `.png`（实为 JPEG）在 Keep 下正确按 JPEG 压并输出 `.jpg`（旧版 4K 假 PNG「保持清晰」耗时 20.1s、新版 1.0s）。
2. **缩略图降采样**：`thumbs.rs` 重写按魔数分流：JPEG 用 zune-jpeg DCT 降采样（短边 ≥72 的最小档位）、PNG 用 png 0.18 流式逐行采样
   （小图重复源行一次填满）、BMP 直接 seek 需要的 128 行（24/32 位无压缩）、WebP 用 `WebPDecoderConfig.options.use_scaling`、
   AVIF 兜底 avif-decode；其余走通用解码。`add_files` 首屏只推前 12 张并标 `thumb_req` 去重；队列面板预取改为
   「可见行 + 4 行」。实测：4K JPEG 79→25ms、4K WebP 239→65ms、23.7MB BMP 110→1ms、8.2MB PNG 117→93ms。
3. **暂停/停止回收 + 暂停改参数**：`encode::Pool` 重写为可打断（线程局部 `CANCEL_TOKEN` + `cancelled()`，在解码后/各搜索探点/
   PNG 量化循环/写盘前检查；`CANCELLED` 专用错误标记）；暂停/停止置 `abort`，在途任务放回队首（停止丢弃），worker 用
   Condvar 等待（0 CPU），`EmptyWorkingSet` 回收工作集；`Pool::reconfigure` 改写队列参数并按目标并发补/退 worker（retiring 列表）。
   `main.rs`：`Msg::Interrupted`、`item.run_rev`、`pause_run/resume_run/stop` 清 `PreviewPane` LRU 缓存与工作集、
   `settings_panel` 在 Paused 时检测 `settings_rev`/并发变化立即 reconfigure。实测：26 张 4K 批处理中暂停，WS 968MB→5MB、
   1s CPU 增量 0.00s、输出 4→4 不再增长；恢复后按新预设 22 张（JPEG ≤1080）3.64s 完成；停止 456MB→9MB、CPU 0。
4. **JPEG 系数级无损重压**：新增 `src/jpegopt.rs`（mozjpeg-sys，`unwinding`+`jpegtran` 特性，no SIMD 免 nasm；`catch_unwind` 包 C 回调），
   同时试 baseline 与 `jpeg_simple_progression` 取小；`keep_exif` 决定 `JCOPYOPT_ALL` 或只保 ICC（`JCOPYOPT_ICC`）；损坏文件（num_warnings>0）拒绝重写。
   `Settings.jpeg_lossless`（Profile/ini/`settings_rev` 同步）+ 「其他」卡片开关 + CLI `--jpeg-lossless`；仅对未缩放、未加水印、
   非 TargetSize、源与输出都为真 JPEG 生效。实测真实 JPEG 省 3.6%~9.8%，像素逐字节一致，0.5~2.7s。
5. **AVIF 输出**：新增 `src/avif.rs`（`ravif 0.13` 编码，`avif-decode 3` + `rav1d` 解码）；`Format::Avif` / `OutFormat::Avif` 全链路接通
   （下拉选项、`format_desc`、命名示例扩展名、persist `format_of_key("avif")`、EXIF 用线程局部 `set_exif` 交给 ravif `with_exif`，ICC 暂不写入）；
   预览 `load_preview` 对 AVIF 走 avif-decode（右侧能正常显示压缩结果）；速度档 10，线程预算 = 硬件线程 ÷ 当前 worker 数
   （Pool 在取任务时 `avif::set_threads`），目标体积 AVIF 探点 6→4。实测 4K 1.2MB→213KB/3.6s/PSNR42.8，2.8MP 771K→384K/1.9s，
   1080p PNG 1.6M→164K/1.3s，目标 200KB 15.2s→186KB/q77。构建新增 NASM 依赖（rav1d asm）。
6. 测试 **101 passed + 1 ignored**（新增 jpegopt 3、avif 2、thumbs 快速路径/小图、encode 假 PNG/无损开关/Pool 暂停重配等）。未改版本号/未打包。

---

## 十、2026-12-23 P0：预览真实 1:1 细节层 + ICC 色彩管理

> 仍未提交 / 未升版本 / 未重新打包；`cargo test --release` 109 passed + 1 ignored。

1. **真实缩放语义**（`preview.rs`）：`layout` 改用 `Content.full_dims`（原图方向纠正后的真实尺寸），不再用缩到 1600 的 `preview_dims`；
   `zoom_percent` 按物理像素计算（`img.w * pixel_scale / 原图宽 * 100`），100% = 1 图像像素对 1 屏幕物理像素；`pixel_scale` 每帧取
   `ui.scale_factor()`。`max_zoom` 动态允许最多 800% 原始像素（至少 2× 适应）；`show_actual_pixels` / `fit_to_window` /
   `is_actual_pixels` 提供 1:1 / 适应切换：顶栏百分比改成 ghost 按钮（悬停提示含快捷键）、键盘 `1` / `0`（`ui.input().text`，无焦点且无弹窗时）、
   双击仍回适应；底部提示改显示真实百分比。
2. **按需 1:1 细节层**：`Content` 增 `full_dims`，`is_full()` 判是否全分辨率。`load_detail(path)`：
   - JPEG 走 `decode_jpeg_detail`：≤36 MP 全量 zune 解码；超过上限用 `pick_jpeg_scale` 选 DCT 档位直接降采样到 4096 附近（48 MP 8000×6000 → Half 4000×3000，避免全量解码 + Lanczos）；
   - PNG/WebP/AVIF 等：完整解码，超 `DETAIL_MAX_PIXELS`（36 MP）缩到 `DETAIL_CAP_EDGE`（4096）；解码后统一应用 ICC。
   触发：`wants_detail(base, 屏幕物理像素)`（`target > preview_dims * 0.92` 且基础层非全分辨率）→ `schedule_details` 向
   `before_detail_slot` / `after_detail_slot` 提交（latest-wins + serial 校验）；`pick_layer` 在基础层与细节层间按当前目标像素选择，
   `prepare_scaled` / `paint` 同步。水印预览：原始图细节到位后 `wm_detail_slot` 以细节层为底重算 `make_wm_content`（按原图全分辨率），
   `wm_detail_layer` 在放大时替代基础水印层。顶栏 `detail_note()` 显示「正在加载 1:1 细节… / 细节加载失败，当前为快速预览 / 超大图细节上限 N px」。
   暂停 / 停止 `trim_caches()` 清空三层细节并取消槽位，`detail_suppressed` 防止暂停期间自动重载，直到用户再次缩放 / 切图。
3. **ICC 预览色彩管理**（`icc.rs`）：`Icc::from_bytes` 从已读入文件字节抽取（APP2/iCCP/ICCP），新增
   `to_srgb_rgba(&mut [u8], width)`：`moxcms::ColorProfile::new_from_slice` → `new_srgb()` → `create_transform_8bit`
   （`Layout::Rgba` 两侧，alpha 保持），逐行转存；失败不改原像素。`Cargo.toml` 加 `moxcms = "0.8"`（image 间接已依赖 0.8.2，无新增下载/C 依赖）。
   `preview.rs` 的 `content_from_rgba(..., Some(&Icc))` 统一 `apply_preview_icc`：基础层 / 细节层 / AVIF 分支 / 通用兜底全部经过。
   注意：`apply_preview_icc` 接收已解析的 `&Icc`（不能拿 profile 裸字节再 `from_bytes`，那是容器格式提取）。
4. **真机实测**：
   - AdobeRGB（系统 CNZARGB.ICC）JPEG 预览色块：原始 (200,100,50)/(50,150,200)/(180,180,40) 显示为 (227,100,42)/(0,151,203)/(180,182,0)，与 LittleCMS 参考 (227,100,42)/(0,151,203)/(181,181,0) 一致（±1 为 JPEG 解码误差）。
   - 3840×2160 JPEG：15% 适应 → 点击百分比 / 按 `1` 到 100%，中心 1px 棋盘格截图像素逐点纯 0/255 交替（确认用了全分辨率细节层，不是 1440 基础层上采样）；压缩后（JPEG q60）左右两侧 1:1 均为真实像素（左纯 0/255，右 q60 近似黑白且均值 128）；按 `0` 回 15%。
   - 8000×6000（48 MP）JPEG：100% 后 ~3s 内加载完成，顶栏提示「超大图细节上限 4000 px」。
5. **新增单测**：`detail_layer_is_full_resolution_and_capped_for_huge`、`detail_trigger_and_pick_layer`、`layout_uses_original_dims_for_true_scale`、
   `preview_icc_bad_profile_keeps_pixels`；`icc.rs` 的 `srgb_profile_transform_keeps_alpha_and_colors`（系统 profile，可选跳过）、
   `adobe_rgb_profile_is_converted_for_preview`、`from_bytes_extracts_profiles_from_containers`、`invalid_profile_transform_is_noop`。
6. **已知限制**：>36 MP 的非 JPEG 图（PNG/WebP/AVIF）细节层仍需完整解码后再缩小，超大图会有内存/耗时峰值；AVIF 无 ICC 透传（预览按原值）；
   细节层不做磁盘/跨项缓存（切图即释放）；暂停后恢复若仍停在 1:1 需再动一下缩放 / 按 `1` 才重载细节。

---

## 十一、2026-12-23 六项界面细节修复（未提交 / 未升版本 / 未打包）

1. **预览手柄 / 角标锚定可见区域**（`preview.rs`）：`handle_input` 与 `paint` 统一先取 `vis = img.intersect(clip)`；分割线 x = 可见区域按 `split` 位置、垂直跨可见画面高度，手柄圆心 y 固定 `clip.y + clip.h/2`；
   拖动分割线按可见区域坐标换算 `split`。`corner_tag` 改为传 `vis`（适应窗口时=图片矩形，放大后=预览区），左右角标始终可见、不随缩放平移跑出视口。
2. **右侧面板文字层级**：新增 `hint(ui, text)`（`text_size(11.0).muted()`）用于说明 / 注释 / 例名 / 换算统计等小字；卡片内部小标题（预设、压缩等级、输出格式、保存位置、重命名格式、重名时）改 `font_semibold()`（字号不变）；设置页两处说明同样降为 `hint`。
3. **开关与滑条右缘对齐**：CPUI 空标签 `ui.switch(on, "")` 会为空的文字节点多留一个 8px `LABEL_GAP`，导致轨道整体左缩；新增 `compact_switch` 用 `Style::row().w(36).h(20)` 固定容器包住，`card_header` 与 `switch_row` 统一改用。实测"其他"卡片开关轨道右缘 x=1291 与滑条轨道末端 x=1291 完全对齐。
4. **自定义宽高不再溢出**：`resize_card` 的 Exact 分支改为「宽」「高」各占一行（标签左 + `number_input(...).small().w(124)` 右），英文界面 + 1040×640 窗口下两行输入框完整显示。
5. **锁定宽高比例联动**：`linked_height` / `linked_width` 按选中图比例换算并夹在 16..=20000；锁定开启时改宽自动算高、改高自动算宽，打开锁定开关时由宽同步一次高；开关 tooltip 与下方小字说明「按选中图比例联动；其它比例图等比放入框内」（保留 `PxMode::Contain` 对批量的框内适配语义）。实测 3840×2160 图：宽 1580→高 889，点 + 后 1590×894 同步更新，摘要/换算预览同步。
6. **主按钮回到初始文案**：`is_restart_ready(phase, has_out, has_pending_checked)` = 非运行/暂停 且（勾选里已有输出 或 （整批 Done 且勾选里没有 Pending））。已完成图片被取消勾选、勾选换成新待处理图片时显示「开始压缩（+水印）」，同时进度回到 0%、隐藏「打开输出目录」按钮（`fresh_pending`）。新增单测 `restart_button_only_when_checked_has_results_or_batch_finished`、`locked_size_links_other_side_by_selected_image_ratio`。
7. 测试 **111 passed + 1 ignored**；临时脚本与截图已清理。


---

## 十二、2026-12-24 预览/界面收尾 + AVIF ICC + PNG 档位，打包 2.1.0（未提交）

1. **尺寸输入窄窗裁切**：`resize_card` Exact 两行输入改 `.w_fill()`；`center_panel` 加 `compact_bar`（窗口宽 < 1000 时隐藏顶栏尺寸 / 缩放 / 细节提示，只留标题与全屏），中心栏最小宽度从 ~216 降到 ~50，右侧 352 宽参数栏在 784 px 客户区宽度下也完整可见（实测 800×560 窗口「其他」「尺寸」卡片不再被挤出窗口）。
2. **AVIF ICC**（`avif.rs`）：新增线程局部 ICC + `set_icc`（RAII，`encode::run_at` 在 `icc = Icc::load(src)` 后设置）；`encode` 得到 ravif 文件后 `attach_icc`：
   解析 ISOBMFF 顶层 / meta / iprp / ipco / ipma，`colr(prof)` 盒写入 ICC（已有 colr 则替换、否则追加属性并给主图 item 1 的 ipma 追加关联），重建盒长并修正 `iloc` 所有 extent 绝对偏移（meta 变大后 mdat 后移）；结构异常原样返回不失败。
   实测 AdobeRGB PNG → AVIF（640×480）：`colr` 盒大小 = 12 + 7940，Pillow 13 打开 `info['icc_profile']` 与源 profile 逐字节相等、解码正常。AVIF 目标体积探点 `4 → 6`（`fit_target_lossy` 统一 `probes = 6`）。
   `pause_run`：输出 AVIF 且有 Working 项时暂停提示改为「已暂停：AVIF 编码较慢且不可中途打断，当前这张会先编完再停下；其余任务已停下等待」（`ToastTone::Warning`）。
3. **PNG 压缩强度**：`Settings.png_effort: u8`（0 快速 / 1 标准 / 2 极致，默认 1），并入 Profile 15 项 kv、persist 读写、`settings_rev`；`png.rs` 线程局部 `EFFORT` + `set_effort` 守卫（`run_at` 设置），`encode_lossless` 选 oxipng preset 1/3/5，`encode_palette` 的 `encode_indexed` deflate 级别 5/10/12；UI 在「其他」卡片加三段胶囊（快速/标准/极致 + tooltip），CLI 加 `--png-effort 0|1|2`。
   实测：1320×820 界面截图（258,554 B）快速 214,567 B / 485 ms、标准 203,442 B / 1,402 ms、极致 196,813 B / 10,203 ms，像素逐字节一致；随机噪声 PNG 三档体积几乎相同（标准/极致同为 3,330,876 B）。
   新增单测 `png::effort_levels_are_all_lossless_and_valid`、`avif::avif_icc_is_written_as_colr_prof_and_still_decodes`、persist 往返断言 `png_effort`。
4. **版本与打包**：`Cargo.toml` / `installer/SpryPic.iss` / `installer/build.ps1` 升到 **2.1.0**；`installer/build.ps1 -Version 2.1.0` 产出 `dist/installer/SpryPic-Setup-2.1.0.exe`（6.82 MB）与 `target/release/SpryPic.exe`（17.53 MB）。测试 **113 passed + 1 ignored**。
5. **仍待做**：窗口云母 / 亚克力（需要 CPUI 暴露 HWND 与透明呈现，当前纯 CPU + GDI 路径不宜硬改）；超大非 JPEG 细节层完整解码内存峰值；AVIF 单张编码不可中断（已加提示）；GIF 动图 / RAW / JXL 仍属 1.x 长期候选。

# SpryPic · 轻捷

> 本地批量图片压缩工具 · 轻快不臃肿

[![License: MIT](https://img.shields.io/badge/license-MIT-3b82f6.svg)](LICENSE)
[![Platform](https://img.shields.io/badge/platform-Windows%2010%20%2F%2011-lightgrey.svg)](#下载安装)
[![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)
[![No telemetry](https://img.shields.io/badge/%E4%B8%8D%E8%81%94%E7%BD%91-%E4%B8%8D%E4%B8%8A%E4%BC%A0-22c55e.svg)](#隐私)

Windows 上的批量图片压缩工具。**Rust + egui/eframe**，纯原生 GPU 渲染，没有 Electron / WebView2；
不联网、不上传，一个 exe 跑起来就能用。压缩走真实编码器，界面上显示的体积、耗时都是实际结果。

| 浅色 | 深色 |
|---|---|
| ![](docs/screenshot-light.png) | ![](docs/screenshot-dark.png) |

## 特性

- **两档压缩**：按质量（0–100，100 = 无损）或按目标体积（KB）；质量下面有 45 / 68 / 78 / 90 / 100 五个常用档位
- **输出格式**：保持原格式 / JPEG / PNG / WebP，选完有适用场景说明
- **前后对比**：拖动分割线看原图与结果，带真实体积、节省率、耗时
- **批量**：拖入文件夹递归收集、后台并行压缩、队列虚拟滚动、每张自己的进度与节省率
- **尺寸调整**：按百分比 / 最长边 / 指定宽度 / 指定高度 / 自定义宽高，可勾「锁定宽高比例」「不放大」
- **EXIF 搬运**：方向归零、宽高按新尺寸改写，相机 / 镜头 / 时间 / GPS 原样带走
- **不会把文件压大**：同样格式重编码没占到便宜时直接沿用原文件字节
- **文件名模板**：{name} {suffix} {index} {date} {width} {height} {foldername} 自由组合，自动避开非法字符\n- **设置记忆 + 预设**：参数自动落盘；内置几种常用预设，也能把自己的参数存成预设
- **界面**：深浅色跟随系统、强调色可选、界面字体可换；标题栏自绘，窗口按钮跟随 Windows 习惯
- **中断恢复**：队列写进 `session.txt`，进程被杀或关机后重开，队列与已完成结果都还在
- **写入自检**：输出目录不可写（只读 / 受控文件夹访问）时会提前拦下，并给一键「改到程序目录」

### 设置页

外观、字体、并发、维护都在这里。

![设置页](docs/screenshot-settings.png)

## 下载安装

| 方式 | 文件 | 说明 |
|---|---|---|
| 安装包 | `SpryPic-Setup-x.y.z.exe` | Inno Setup 打包，装到 `Program Files\SpryPic`（也支持免管理员装到用户目录），带开始菜单和可选桌面快捷方式，可正常卸载升级 |
| 绿色版 | `SpryPic.exe` | 单文件，拷到哪儿都能跑，配置写在 exe 旁边 |

**系统要求**：Windows 10 / 11（x64）。不需要 .NET、不需要 WebView2。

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

## 更新日志

### 0.9.4

- 文件名模板：{name} {suffix} {index} {date} {width} {height} {foldername}，输入框里点胶囊即可插入，下方实时显示会生成的文件名

### 0.9.3

- 预览区支持滚轮缩放（1~8×，以光标为锚点）、放大后拖动平移、双击复位，底部有操作提示
- 单实例：重复启动会激活已有窗口
- 启动默认清空队列；窗口在桌面居中
- 换用新图标（黄色闪电版）
- 队列两行文字再上移，和缩略图对齐

### 0.9.2

- 换用新图标（蓝底照片 + 橙色闪电），重新生成 ico / svg / png 全套

### 0.9.1

- 图标改为新 logo：六边形相机 + 闪电，加浅蓝渐变底（不再透明）
- 队列两行文字整体上移 4px，和缩略图对齐更准
- 「添加」按钮里的加号下移 2px，与文字同一水平线
- 预览区的尺寸与分割百分比改用拉丁字体，数字更整齐
- 关于页补上中文名「轻捷」

### 0.9.0

- 新图标：渐变底 + 白色羽毛（ico / svg / png），应用内 logo 同步
- 队列行：三行文字严格垂直居中，行与行无缝衔接；窄窗口自动切换成两行
- 悬停队列行显示完整文件名
- 关于页补充作者与开源仓库地址
- 设置页去掉字体搜索框；设置图标与「关于」统一成线性风格

### 0.8.x

- 参数面板按「压缩等级 / 输出格式 / 尺寸调整 / 保存位置 / 其他」重组
- 修复开关切换后参数面板滚动位置跳动
- 三栏比例改为 22% / 自适应 / 24%
- 预览手柄加描边与投影，箭头改实心

## 构建

```bash
cargo run --release                 # 直接跑
powershell -File installer\build.ps1  # 出安装包（dist\installer\）
```

需要 Rust stable + MSVC 工具链；打包需要 Inno Setup 6（脚本会自动找）。

## 隐私

不发起任何网络请求，没有遥测、没有更新检查。所有文件读写都在你本机。

## 致谢

字体与图标资源见 [Cargo.toml](Cargo.toml) 与 `assets/`；界面用 [egui](https://github.com/emilk/egui)。
第三方许可与版权归各自作者所有。

## 许可

MIT，见 [LICENSE](LICENSE)。

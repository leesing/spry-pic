# 1.3.0 已知问题：输出格式改为 WebP + 高质量时个别图片体积反而变大（下一版修复）

> 记录时间：2026-12-18，**下一版处理**。

## 复现信息（用户实测）

- 原图：两张 JFIF（`.jfif` / JPEG）图片
- 参数：压缩质量 **95**、输出格式改为 **WebP**
- 现象：其中一张输出比原图体积增大 **70% 多**（另一张正常变小）

## 原因分析（代码）

`src/encode.rs` 的 `run_at` 里，体积守卫只对「同格式」生效：

```rust
let same_format = source_format(src) == Some(fmt);
if same_format
    && !resized
    && !s.wm_on
    && !s.wm_only
    && !matches!(s.mode, CompressMode::TargetSize)
    && enc.bytes.len() as u64 >= src_size(src)
{
    // 沿用原文件字节
}
```

1. 输出格式改成 WebP 后 `source_format(src) == Some(Format::Jpeg)`，`same_format == false`，整段守卫被跳过；
2. 质量 95 的 libwebp 有损编码（`encode_webp` 直接把 quality 交给 `WebPEncodeRGBA`）对「原图本身很小、已经很压得动、或色彩/纹理对 WebP 不友好」的图，完全可能比源 JPEG 更大（+70% 也能出现）；
3. 带水印路径的 `encode_wm_budget` 也只在 `wm_on && same_format && !resized` 时启动，跨格式 + 水印同样没有体积兜底。

## 下一版修复方向

- 把「输出不得大于原图」从「同格式」推广到**跨格式 / 普通压缩模式**：
  - `Keep` 同格式：维持沿用原文件；
  - 指定了其它输出格式（如 JPEG → WebP）：用 `encode_wm_budget` 同款质量回退（JPEG / WebP 有效），从用户质量往下找，直到 ≤ 原图体积；PNG 输出不适用有损回退时按约定给说明；
  - `TargetSize` 模式维持现状（用户明确要某个目标体积）；
  - 回退到下限仍偏大时，在 `note` 里写明「转换后体积大于原图」。
- 回退搜索复用 `encode_wm_budget`（可改名 `encode_under_budget` 并去掉水印专属命名），注意 JPEG 88 档 4:4:4 断点的处理。
- 补回归测试：小尺寸 / 已高压缩 JPEG（或直接造低熵图）→ 输出 WebP q95，断言 `out_size <= 原图`；再来一组 JPEG → PNG / WebP 的跨格式守卫用例。

## 关联代码位置

- `src/encode.rs`：`run_at` 里的 `same_format` 守卫（`same_format && !resized && !s.wm_on && !s.wm_only && !TargetSize`）
- `src/encode.rs`：`encode_wm_budget`、`encode_webp`、`quality_profile`
- `src/model.rs`：`OutFormat`、`CompressMode`

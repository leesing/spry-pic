//! 轻量基线钩子：给批处理 / 性能对照用的帧耗时采样。
//!
//! 只有设置了环境变量 `SPRYPIC_BENCH`（输出 json 路径）才生效；生效时不读写用户配置。
//! - `SPRYPIC_BENCH_FRAMES`：采多少帧后写出并退出（默认 120）
//! - `SPRYPIC_BENCH_DIR`：启动时把该目录的图片入队（不受单次 500 张上限限制）
//! - `SPRYPIC_BENCH_AUTO=1`：入队后直接开始压缩
//!
//! 输出与 CPUI 的 `Ui::frame_trace()` 相同：`{"frames":[{"input":..,"layout":..,"paint":..,"total":..}]}`（毫秒）。

use std::path::PathBuf;

use cpui::Ui;

pub struct Bench {
    pub out: PathBuf,
    pub frames: u32,
    pub seen: u32,
    pub auto_run: bool,
    pub dir: Option<PathBuf>,
}

impl Bench {
    pub fn from_env() -> Option<Self> {
        let out = std::env::var_os("SPRYPIC_BENCH")?;
        if out.is_empty() {
            return None;
        }
        let frames = std::env::var("SPRYPIC_BENCH_FRAMES")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(120);
        let auto_run = std::env::var("SPRYPIC_BENCH_AUTO").is_ok_and(|v| v == "1");
        let dir = std::env::var_os("SPRYPIC_BENCH_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        Some(Self {
            out: PathBuf::from(out),
            frames,
            seen: 0,
            auto_run,
            dir,
        })
    }

    /// 把目录里的图片全部入队（不受 500 张上限限制）
    pub fn collect_all(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else {
                continue;
            };
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    stack.push(p);
                } else if crate::is_supported(&p) {
                    out.push(p);
                }
            }
        }
        out.sort();
        out
    }

    /// 每帧调用：返回 true 表示采样够了，调用方写完就退出
    pub fn tick(&mut self, ui: &mut Ui<'_>) -> bool {
        ui.profile_frames(true);
        self.seen += 1;
        if self.seen >= self.frames {
            let trace = ui.frame_trace();
            if let Some(parent) = self.out.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&self.out, trace);
            return true;
        }
        ui.request_repaint();
        false
    }
}

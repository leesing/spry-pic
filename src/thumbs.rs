//! 后台图片预处理：读尺寸、读 EXIF 方向、生成缩略图。
//!
//! 为什么要有这个模块：91 张 6–10 MB 的相机照片，如果每张都在 UI 线程上
//! `image::open()` 一遍（24 MP 全解码）再缩成缩略图，导入就是几十秒的假死。
//! 这里把解码全部扔到后台线程，主线程只做两件事：发任务、把回传的像素上传成纹理。
//!
//! 任务分两级，同一个 FIFO 队列：
//!
//! - `Meta`：只读文件头拿宽高 + EXIF 方向，几毫秒一张，导入时对所有图全量发一遍，
//!   所以列表的尺寸信息瞬间就齐了
//! - `Thumb`：全解码后缩到 128px，**只对当前可见的行发**，滚到哪补到哪。
//!   90 张图全解码要十几秒，但用户一屏只看得到十几行，没必要替他算完。
//!
//! 主线程用 `epoch` 过滤过期结果：清空队列时 epoch 加一，之前排队的任务回来也认不出。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use eframe::egui;
use image::GenericImageView;

/// 缩略图取样边长（像素）。队列里画 38px，留三倍余量给高分屏
const THUMB_EDGE: u32 = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 只读文件头
    Meta,
    /// 全解码 + 缩略
    Thumb,
}

struct Task {
    epoch: u64,
    idx: usize,
    path: PathBuf,
    kind: Kind,
}

/// 后台回传的一条结果
pub struct Msg {
    pub epoch: u64,
    pub idx: usize,
    pub dims: Option<(u32, u32)>,
    /// (宽, 高, RGBA 字节)
    pub pixels: Option<(u32, u32, Vec<u8>)>,
}

struct Shared {
    queue: Mutex<VecDeque<Task>>,
    cv: Condvar,
}

pub struct Worker {
    shared: Arc<Shared>,
}

impl Worker {
    /// 起 N 个后台线程。N 取 min(3, 核数)：再多也是抢同一个磁盘，收益有限
    pub fn new(ctx: &egui::Context) -> (Self, Receiver<Msg>) {
        let (tx, rx) = channel::<Msg>();
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
        });

        let n = thread::available_parallelism()
            .map(|x| x.get())
            .unwrap_or(2)
            .clamp(1, 3);

        for _ in 0..n {
            let shared = shared.clone();
            let tx: Sender<Msg> = tx.clone();
            let ctx = ctx.clone();
            thread::spawn(move || loop {
                let task = {
                    let mut q = shared.queue.lock().unwrap();
                    loop {
                        if let Some(t) = q.pop_front() {
                            break t;
                        }
                        q = shared.cv.wait(q).unwrap();
                    }
                };

                let msg = run_task(task);
                if tx.send(msg).is_err() {
                    break;
                }
                // 后台线程算完喊一嗓子，界面才不会等到下一次输入才刷新
                ctx.request_repaint();
            });
        }

        (Self { shared }, rx)
    }

    pub fn push(&self, epoch: u64, idx: usize, path: &Path, kind: Kind) {
        let mut q = self.shared.queue.lock().unwrap();
        q.push_back(Task {
            epoch,
            idx,
            path: path.to_path_buf(),
            kind,
        });
        self.shared.cv.notify_one();
    }

    /// 清空待办（用户清空队列时，前面排的几十个任务没意义了）
    pub fn clear(&self) {
        self.shared.queue.lock().unwrap().clear();
    }
}

fn run_task(t: Task) -> Msg {
    let dims = read_dims(&t.path);
    let pixels = if t.kind == Kind::Thumb {
        make_thumb(&t.path)
    } else {
        None
    };
    Msg {
        epoch: t.epoch,
        idx: t.idx,
        dims,
        pixels,
    }
}

/// 只读文件头：像素尺寸 + EXIF 方向换算后的显示尺寸
fn read_dims(path: &Path) -> Option<(u32, u32)> {
    let (w, h) = image::image_dimensions(path).ok()?;
    Some(orient_dims(path, w, h))
}

fn make_thumb(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::open(path).ok()?;
    let t = img.thumbnail(THUMB_EDGE, THUMB_EDGE);
    let rgba = t.to_rgba8();
    let (w, h) = rgba.dimensions();

    // 界面里缩略图是按 cover 铺进正方形的，这里先裁成正方形，
    // 再把圆角直接烤进 alpha：只在界面上用 corner_radius 遮罩时，
    // 边缘按屏幕像素走，44px 下锯齿明显；在 128px 源图上做好抗锯齿，
    // 缩放下来就平滑了。
    let side = w.min(h).max(1);
    let x0 = (w - side) / 2;
    let y0 = (h - side) / 2;
    let radius = (side as f32) * 0.14;
    let raw = rgba.as_raw();
    let mut out = vec![0u8; (side * side * 4) as usize];
    for yy in 0..side {
        for xx in 0..side {
            let src_i = (((y0 + yy) * w + (x0 + xx)) * 4) as usize;
            let dst_i = ((yy * side + xx) * 4) as usize;
            out[dst_i..dst_i + 3].copy_from_slice(&raw[src_i..src_i + 3]);

            let fx = xx as f32 + 0.5;
            let fy = yy as f32 + 0.5;
            // 把像素投到圆角矩形的内侧：角区得到圆弧距离，边/中间得到 0
            let cx = fx.clamp(radius, side as f32 - radius);
            let cy = fy.clamp(radius, side as f32 - radius);
            let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let cov = (radius - d + 0.5).clamp(0.0, 1.0);
            out[dst_i + 3] = (raw[src_i + 3] as f32 * cov).round() as u8;
        }
    }
    Some((side, side, out))
}

/// 读 EXIF 方向后换算成显示用的宽高（竖拍照片会交换宽高）
pub fn orient_dims(path: &Path, w: u32, h: u32) -> (u32, u32) {
    use image::ImageDecoder;

    let swapped = image::ImageReader::open(path)
        .ok()
        .and_then(|r| r.with_guessed_format().ok())
        .and_then(|r| r.into_decoder().ok())
        .and_then(|mut d| d.orientation().ok())
        .map(|o| {
            matches!(
                o,
                image::metadata::Orientation::Rotate90
                    | image::metadata::Orientation::Rotate270
                    | image::metadata::Orientation::Rotate90FlipH
                    | image::metadata::Orientation::Rotate270FlipH
            )
        })
        .unwrap_or(false);

    if swapped {
        (h, w)
    } else {
        (w, h)
    }
}

// ---------------------------------------------------------------- 大图预览

/// 预览图长边上限：对比视图最大也就 900px 宽，存 1600 够用，
/// 关键是把 24 MP 的 RGBA（96 MB）挡在纹理上传之外
const PREVIEW_EDGE: u32 = 1600;

pub struct PreviewJob {
    pub epoch: u64,
    pub key: (usize, bool, u64),
    pub src: PathBuf,
    pub out: Option<PathBuf>,
    /// 水印设置：没有压缩结果时，右侧用「原图 + 水印」预览
    pub wm: Option<crate::model::Settings>,
}

pub struct PreviewMsg {
    pub epoch: u64,
    pub key: (usize, bool, u64),
    pub src: Option<(u32, u32, Vec<u8>)>,
    pub out: Option<(u32, u32, Vec<u8>)>,
}

/// 预览单独一条线程：解码慢但只有一个用户在看，别占着缩略图的队列
pub struct PreviewWorker {
    tx: Sender<PreviewJob>,
}

impl PreviewWorker {
    pub fn new(ctx: &egui::Context) -> (Self, Receiver<PreviewMsg>) {
        let (tx, rx) = channel::<PreviewJob>();
        let (dtx, drx) = channel::<PreviewMsg>();
        let ctx = ctx.clone();
        thread::spawn(move || {
            while let Ok(job) = rx.recv() {
                let src = load_scaled(&job.src);
                let mut out = job.out.as_deref().and_then(load_scaled);
                // 还没压缩结果 + 开了水印：右侧先显示带水印的原图
                if out.is_none() {
                    if let (Some(wm), Some((w, h, rgba))) = (&job.wm, &src) {
                        if wm.wm_on || wm.wm_only {
                            let img = image::DynamicImage::ImageRgba8(
                                image::RgbaImage::from_raw(*w, *h, rgba.clone())
                                    .expect("preview rgba"),
                            );
                            let stem = job
                                .src
                                .file_stem()
                                .map(|x| x.to_string_lossy().to_string())
                                .unwrap_or_default();
                            let wm_img = crate::watermark::apply(img, wm, &stem);
                            let rgba = wm_img.to_rgba8();
                            out = Some((rgba.width(), rgba.height(), rgba.into_raw()));
                        }
                    }
                }
                let _ = dtx.send(PreviewMsg {
                    epoch: job.epoch,
                    key: job.key,
                    src,
                    out,
                });
                ctx.request_repaint();
            }
        });
        (Self { tx }, drx)
    }

    pub fn push(&self, job: PreviewJob) {
        let _ = self.tx.send(job);
    }
}

fn load_scaled(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::open(path).ok()?;
    // 超过长边上限才缩，用 thumbnail 而不是 Lanczos：这里只是给屏幕看，
    // 每一帧都可能换一张图，速度比绝对画质重要
    let (w, h) = img.dimensions();
    let img = if w.max(h) > PREVIEW_EDGE {
        img.thumbnail(PREVIEW_EDGE, PREVIEW_EDGE)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some((w, h, rgba.into_raw()))
}

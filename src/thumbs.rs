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

use cpui::Waker;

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
    pub kind: Kind,
    pub dims: Option<(u32, u32)>,
    /// (宽, 高, RGBA 字节)；缩略图任务解码失败时为 None
    pub pixels: Option<(u32, u32, Vec<u8>)>,
}

struct Queues {
    /// 高优先级：缩略图（用户正盯着看）；低优先级：只读文件头的元数据
    hi: VecDeque<Task>,
    lo: VecDeque<Task>,
}

impl Queues {
    /// 取下一个任务：缩略图优先，避免几百个 Meta 排在前面把首屏缩略图堵住
    fn pop(&mut self) -> Option<Task> {
        self.hi.pop_front().or_else(|| self.lo.pop_front())
    }
}

struct Shared {
    q: Mutex<Queues>,
    cv: Condvar,
}

pub struct Worker {
    shared: Arc<Shared>,
}

impl Worker {
    /// 起 N 个后台线程。N 取 min(3, 核数)：再多也是抢同一个磁盘，收益有限
    pub fn new(waker: Waker) -> (Self, Receiver<Msg>) {
        let (tx, rx) = channel::<Msg>();
        let shared = Arc::new(Shared {
            q: Mutex::new(Queues {
                hi: VecDeque::new(),
                lo: VecDeque::new(),
            }),
            cv: Condvar::new(),
        });

        // 奔腾 G4560 这类 2 核 4 线程的机器给到 4 个：缩略图是 I/O + 解码混合负载
        let n = thread::available_parallelism()
            .map(|x| x.get())
            .unwrap_or(2)
            .clamp(1, 4);

        for _ in 0..n {
            let shared = shared.clone();
            let tx: Sender<Msg> = tx.clone();
            let waker = waker.clone();
            thread::spawn(move || loop {
                let task = {
                    let mut q = shared.q.lock().unwrap();
                    loop {
                        if let Some(t) = q.pop() {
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
                waker.wake();
            });
        }

        (Self { shared }, rx)
    }

    pub fn push(&self, epoch: u64, idx: usize, path: &Path, kind: Kind) {
        let task = Task {
            epoch,
            idx,
            path: path.to_path_buf(),
            kind,
        };
        {
            let mut q = self.shared.q.lock().unwrap();
            match kind {
                Kind::Thumb => q.hi.push_back(task),
                Kind::Meta => q.lo.push_back(task),
            }
        }
        self.shared.cv.notify_one();
    }

    /// 清空待办（用户清空队列时，前面排的几十个任务没意义了）
    pub fn clear(&self) {
        let mut q = self.shared.q.lock().unwrap();
        q.hi.clear();
        q.lo.clear();
    }
}

fn run_task(t: Task) -> Msg {
    // 尺寸只需要 Meta 读一次；缩略图任务别再开一遍文件头
    let dims = if t.kind == Kind::Meta {
        read_dims(&t.path)
    } else {
        None
    };
    let pixels = if t.kind == Kind::Thumb {
        make_thumb(&t.path)
    } else {
        None
    };
    Msg {
        epoch: t.epoch,
        idx: t.idx,
        kind: t.kind,
        dims,
        pixels,
    }
}

/// 按**文件头魔数**识别格式再打开，别信扩展名：
/// 有些壁纸站下载的「.png」其实是 JPEG（或反过来），`image::open` 会按扩展名
/// 选解码器然后解码失败——预览路径用的是 `with_guessed_format`，所以预览正常、
/// 缩略图却一直转圈。
fn open_guessed(path: &Path) -> Option<image::ImageReader<std::io::BufReader<std::fs::File>>> {
    image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()
}

/// 只读文件头：像素尺寸 + EXIF 方向换算后的显示尺寸
fn read_dims(path: &Path) -> Option<(u32, u32)> {
    let (w, h) = open_guessed(path)?.into_dimensions().ok()?;
    Some(orient_dims(path, w, h))
}

fn make_thumb(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let img = open_guessed(path)?.decode().ok()?;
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 回归：扩展名是 .png、内容其实是 JPEG 的图片，读尺寸和缩略图都要成功
    /// （D://Pictures//壁纸//我的收藏 下几张「【哲风壁纸】*.png」就是这种）
    #[test]
    fn thumb_uses_magic_bytes_not_extension() {
        let dir = std::env::temp_dir().join("sprypic_thumb_selftest");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("【测试】名字是 png 实际是 jpeg.png");
        let img = image::RgbImage::from_fn(96, 64, |x, y| {
            image::Rgb([(x * 2) as u8, (y * 3) as u8, 128])
        });
        let mut jpeg = Vec::new();
        let enc = jpeg_encoder::Encoder::new(&mut jpeg, 80);
        enc.encode(img.as_raw(), 96, 64, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        std::fs::write(&path, &jpeg).unwrap();

        assert_eq!(read_dims(&path), Some((96, 64)), "扩展名骗人时也要读到尺寸");
        let (w, h, px) = make_thumb(&path).expect("缩略图应能从 JPEG 魔数解码");
        assert_eq!(w, h, "缩略图应裁成正方形");
        assert_eq!(px.len(), (w * h * 4) as usize);
        // 真正的坏文件仍应失败（由调用方标记 thumb_failed）
        let bad = dir.join("broken.png");
        std::fs::write(&bad, b"not an image at all").unwrap();
        assert!(make_thumb(&bad).is_none());
        assert!(read_dims(&bad).is_none());
    }
}

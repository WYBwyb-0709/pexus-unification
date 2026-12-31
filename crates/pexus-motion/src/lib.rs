//! # pexus-motion
//!
//! 动效运行时（§1.3 / §10）：Rust → WASM 只做计算；Canvas 只做绘制；JS 只做桥接。
//! 本 crate 无外部依赖，可编译到 wasm32-unknown-unknown。
#![allow(static_mut_refs)]

/// 模式索引：0=标准 1=PTC 2=创造 3=基准测试。
pub const MODE_STANDARD: u32 = 0;
pub const MODE_PTC: u32 = 1;
pub const MODE_CREATIVE: u32 = 2;
pub const MODE_BENCHMARK: u32 = 3;

/// 粒子上限（§1.3.4：Canvas 粒子 ≤ 200）。
pub const MAX_PARTICLES: usize = 200;

/// 粒子状态。每个粒子 4 个 f32：x, y, vx, vy（0..1 归一化坐标）。
#[derive(Debug, Clone)]
pub struct ParticleField {
    particles: Vec<[f32; 4]>,
    time: f32,
}

impl ParticleField {
    pub fn new(count: usize) -> Self {
        let count = count.min(MAX_PARTICLES);
        let mut particles = Vec::with_capacity(count);
        for i in 0..count {
            let seed = golden_ratio(i);
            particles.push([
                seed,
                (i as f32 * 0.6180339887) % 1.0,
                ((i as f32 * 0.1337).sin() * 0.5 + 0.5) * 0.0009 - 0.00045,
                ((i as f32 * 0.2718).cos() * 0.5 + 0.5) * 0.0009 - 0.00045,
            ]);
        }
        Self {
            particles,
            time: 0.0,
        }
    }

    /// 每帧物理更新（WASM 侧计算）。dt 为毫秒。
    pub fn tick(&mut self, dt_ms: f32, mode: u32) {
        let dt = dt_ms.clamp(0.0, 32.0);
        self.time += dt / 1000.0;
        let speed = mode_speed(mode);
        for p in &mut self.particles {
            p[0] += p[2] * dt * speed;
            p[1] += p[3] * dt * speed;
            if p[0] < 0.0 {
                p[0] += 1.0;
            }
            if p[0] > 1.0 {
                p[0] -= 1.0;
            }
            if p[1] < 0.0 {
                p[1] += 1.0;
            }
            if p[1] > 1.0 {
                p[1] -= 1.0;
            }
        }
    }

    /// 写入位置缓冲（x, y 交替），供 Canvas 绘制。
    pub fn write_positions(&self, out: &mut [f32]) -> usize {
        let mut n = 0;
        for p in &self.particles {
            if n + 1 >= out.len() {
                break;
            }
            out[n] = p[0];
            out[n + 1] = p[1];
            n += 2;
        }
        n
    }

    pub fn len(&self) -> usize {
        self.particles.len()
    }
    pub fn time(&self) -> f32 {
        self.time
    }
}

fn golden_ratio(i: usize) -> f32 {
    (i as f32 * 0.7548776662) % 1.0
}

fn mode_speed(mode: u32) -> f32 {
    match mode {
        MODE_STANDARD => 0.2,
        MODE_PTC => 0.5,
        MODE_CREATIVE => 1.0,
        MODE_BENCHMARK => 0.0,
        _ => 0.2,
    }
}

/// 缓动函数（WASM 计算，CSS 只做 transform/opacity）。
pub fn ease(mode: u32, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    match mode {
        MODE_STANDARD => t,
        MODE_PTC => t * t * (3.0 - 2.0 * t),
        MODE_CREATIVE => 1.0 - (1.0 - t).powi(3),
        MODE_BENCHMARK => t,
        _ => t,
    }
}

/// 地平线推移进度（0..1），驱动 Canvas 波形。
pub fn horizon_wave(time_s: f32, progress: f32) -> f32 {
    ((time_s * 2.0).sin() * 0.5 + 0.5) * progress
}

/// 虚拟列表窗口计算：返回 [start, end)。
///
/// [v0.17.0 Medium] 旧实现对 f32 做 `as isize` 饱和转换后直接相加，
/// 超大/NaN 输入会让 start 远超 total（返回 start > end，`end - start` 下溢），
/// debug 下 `start + visible` 还可能 panic、release 下回绕。
/// 现改为在 usize 域全程饱和并夹到 total。
pub fn virtual_window(
    total: usize,
    scroll_top: f32,
    item_height: f32,
    viewport: f32,
) -> (usize, usize) {
    if total == 0 || !item_height.is_finite() || item_height <= 0.0 {
        return (0, 0);
    }
    // 非有限滚动量：NaN 视为从头开始，+inf 视为滚到末尾。
    let scroll = if scroll_top.is_finite() {
        scroll_top.max(0.0)
    } else if scroll_top.is_sign_negative() {
        0.0
    } else {
        total as f32
    };
    // 非有限视口（例如 item_height 极小导致除法溢出为 inf）→ 取全量窗口。
    let viewport = if viewport.is_finite() {
        viewport.max(0.0)
    } else if viewport.is_sign_negative() {
        0.0
    } else {
        (total as f32) * item_height
    };
    let overscan = 4usize;
    let first = (scroll / item_height).max(0.0) as usize;
    let start = first.saturating_sub(overscan).min(total);
    let visible = (viewport / item_height).ceil().max(0.0) as usize;
    let end = start
        .saturating_add(visible)
        .saturating_add(overscan.saturating_mul(2))
        .min(total);
    (start, end.max(start))
}

/// 模式色彩（RGBA 打包为 u32，0xRRGGBBAA）。
pub fn mode_color(mode: u32) -> u32 {
    match mode {
        MODE_STANDARD => 0x5B0FCFFF,
        MODE_PTC => 0x4C1D95FF,
        MODE_CREATIVE => 0x8B5CF6FF,
        MODE_BENCHMARK => 0x4B5563FF,
        _ => 0x5B0FCFFF,
    }
}

/// 图表采样：把因果事件密度降采样为 Canvas 折线点。
pub fn chart_samples(values: &[f32], buckets: usize) -> Vec<f32> {
    if values.is_empty() || buckets == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(buckets);
    let step = (values.len() as f32 / buckets as f32).ceil() as usize;
    for chunk in values.chunks(step.max(1)) {
        let sum: f32 = chunk.iter().sum();
        out.push(sum / chunk.len() as f32);
    }
    out
}

// ---- WASM 导出（JS 只做桥接） ----

static mut FIELD: Option<ParticleField> = None;

#[no_mangle]
pub extern "C" fn px_motion_init(count: u32) -> u32 {
    let count = (count as usize).min(MAX_PARTICLES);
    unsafe {
        FIELD = Some(ParticleField::new(count));
    }
    count as u32
}

#[no_mangle]
pub extern "C" fn px_motion_tick(dt_ms: f32, mode: u32) {
    unsafe {
        if let Some(f) = FIELD.as_mut() {
            f.tick(dt_ms, mode);
        }
    }
}

#[no_mangle]
pub extern "C" fn px_motion_positions(out_ptr: *mut f32, out_len: u32) -> u32 {
    if out_ptr.is_null() {
        return 0;
    }
    unsafe {
        let out = std::slice::from_raw_parts_mut(out_ptr, out_len as usize);
        match FIELD.as_ref() {
            Some(f) => f.write_positions(out) as u32,
            None => 0,
        }
    }
}

#[no_mangle]
pub extern "C" fn px_ease(mode: u32, t: f32) -> f32 {
    ease(mode, t)
}

#[no_mangle]
pub extern "C" fn px_mode_color(mode: u32) -> u32 {
    mode_color(mode)
}

#[no_mangle]
pub extern "C" fn px_virtual_window(
    total: u32,
    scroll: f32,
    item_h: f32,
    viewport: f32,
    out: *mut u32,
) {
    if out.is_null() {
        return;
    }
    let (s, e) = virtual_window(total as usize, scroll, item_h, viewport);
    unsafe {
        *out = s as u32;
        *out.add(1) = e as u32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn particle_bounds() {
        let mut f = ParticleField::new(20);
        for _ in 0..100 {
            f.tick(16.0, MODE_CREATIVE);
        }
        assert_eq!(f.len(), 20);
        let mut buf = [0f32; 40];
        assert_eq!(f.write_positions(&mut buf), 40);
        assert!(buf.iter().all(|v| *v >= 0.0 && *v <= 1.0));
    }

    #[test]
    fn particle_cap() {
        assert_eq!(ParticleField::new(1000).len(), MAX_PARTICLES);
    }

    #[test]
    fn virtual_list_window() {
        let (s, e) = virtual_window(1000, 500.0, 20.0, 100.0);
        assert!(s <= 25);
        assert!(e >= 30 && e <= 1000);
    }

    /// [v0.17.0 Medium] 超大/NaN/无限输入不得产生 start > end（`end - start` 下溢），
    /// 也不得 panic 或回绕。WASM 导出的 px_virtual_window 接受任意 f32。
    #[test]
    fn virtual_window_is_total_and_ordered() {
        let cases = [
            (1000usize, 1e30f32, 20.0f32, 100.0f32),
            (1000, -1e30, 20.0, 100.0),
            (1000, f32::NAN, 20.0, 100.0),
            (1000, f32::INFINITY, 20.0, 100.0),
            (1000, f32::NEG_INFINITY, 20.0, 100.0),
            (1000, 1e9, 1.0, 1e9),
            (1000, 500.0, 20.0, f32::INFINITY),
            (usize::MAX, 1e30, 1.0, 1e30),
            (1000, 0.0, 0.0, 100.0),
            (1000, 0.0, -5.0, 100.0),
        ];
        for (total, scroll, ih, vp) in cases {
            let (s, e) = virtual_window(total, scroll, ih, vp);
            assert!(
                s <= e,
                "start > end: ({s},{e}) for total={total} scroll={scroll} ih={ih} vp={vp}"
            );
            assert!(e <= total, "end 越界: {e} > {total}");
            let _ = e - s; // 不得下溢
        }
    }

    #[test]
    fn mode_colors_and_easing() {
        assert_eq!(mode_color(MODE_STANDARD), 0x5B0FCFFF);
        assert_eq!(ease(MODE_STANDARD, 0.5), 0.5);
        assert!(ease(MODE_CREATIVE, 0.5) > 0.5);
    }

    #[test]
    fn chart_downsample() {
        let s = chart_samples(&[1.0, 2.0, 3.0, 4.0], 2);
        assert_eq!(s.len(), 2);
    }
}

/// 导出静态缓冲区指针：JS 不直接写线性内存的任意地址。
#[no_mangle]
pub extern "C" fn px_positions_ptr() -> *mut f32 {
    static mut BUF: [f32; MAX_PARTICLES * 2] = [0.0; MAX_PARTICLES * 2];
    unsafe { BUF.as_mut_ptr() }
}

#[no_mangle]
pub extern "C" fn px_window_ptr() -> *mut u32 {
    static mut BUF: [u32; 2] = [0, 0];
    unsafe { BUF.as_mut_ptr() }
}

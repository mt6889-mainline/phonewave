//! Exact CPU raw binning for the MediaTek Vulkan preview.

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Bin {
    sum: [u16; 4],
    peak: [u16; 4],
}

const _: () = assert!(size_of::<Bin>() == 16);

#[cfg(target_arch = "aarch64")]
// SAFETY: the caller validates S complete rows of 2*S samples in both Bayer planes.
unsafe fn bin_simd<const S: usize>(data: &[u8], stride: usize, off: usize) -> Bin {
    use std::arch::aarch64::*;
    // SAFETY: the caller checked every row extent. NEON permits unaligned loads.
    unsafe {
        let mut sum_top = vdupq_n_u16(0);
        let mut sum_bottom = sum_top;
        let mut peak_top = sum_top;
        let mut peak_bottom = sum_top;
        for j in 0..S {
            let top_ptr = data.as_ptr().add(off + j * stride * 2).cast::<u16>();
            let bottom_ptr = data.as_ptr().add(off + (j * 2 + 1) * stride).cast::<u16>();
            let load = |p: *const u16| {
                if S == 4 {
                    vld1q_u16(p)
                } else {
                    let tail = if S == 3 {
                        vcreate_u16(std::ptr::read_unaligned(p.add(4).cast::<u32>()) as u64)
                    } else {
                        vdup_n_u16(0)
                    };
                    let head = if S == 1 {
                        vcreate_u16(std::ptr::read_unaligned(p.cast::<u32>()) as u64)
                    } else {
                        vld1_u16(p)
                    };
                    vcombine_u16(head, tail)
                }
            };
            let top = vminq_u16(vshrq_n_u16(load(top_ptr), 4), vdupq_n_u16(1023));
            let bot = vminq_u16(vshrq_n_u16(load(bottom_ptr), 4), vdupq_n_u16(1023));
            sum_top = vaddq_u16(sum_top, top);
            sum_bottom = vaddq_u16(sum_bottom, bot);
            peak_top = vmaxq_u16(peak_top, top);
            peak_bottom = vmaxq_u16(peak_bottom, bot);
        }
        let even = |v| vuzp1_u16(vget_low_u16(v), vget_high_u16(v));
        let odd = |v| vuzp2_u16(vget_low_u16(v), vget_high_u16(v));
        Bin {
            sum: [
                vaddv_u16(even(sum_top)),
                vaddv_u16(odd(sum_top)),
                vaddv_u16(even(sum_bottom)),
                vaddv_u16(odd(sum_bottom)),
            ],
            peak: [
                vmaxv_u16(even(peak_top)),
                vmaxv_u16(odd(peak_top)),
                vmaxv_u16(even(peak_bottom)),
                vmaxv_u16(odd(peak_bottom)),
            ],
        }
    }
}
fn bin<const S: usize>(
    cpus: &[usize],
    data: &[u8],
    stride: usize,
    w: usize,
    h: usize,
    out: &mut [Bin],
) {
    let band = h.div_ceil(cpus.len().clamp(1, 2));
    std::thread::scope(|scope| {
        for (n, dst) in out.chunks_mut(band * w).enumerate() {
            scope.spawn(move || {
                pin_worker(cpus.get(n).copied());
                for (y, row) in dst.chunks_exact_mut(w).enumerate() {
                    for (x, o) in row.iter_mut().enumerate() {
                        let off = (y + n * band) * S * 2 * stride + x * S * 4;
                        #[cfg(target_arch = "aarch64")]
                        if (1..=4).contains(&S) {
                            // SAFETY: Binner::prepare validates each complete block before dispatch.
                            *o = unsafe { bin_simd::<S>(data, stride, off) };
                            continue;
                        }
                        let (mut sum, mut peak) = ([0u16; 4], [0u16; 4]);
                        for j in 0..S {
                            for i in 0..S {
                                for dy in 0..2 {
                                    for dx in 0..2 {
                                        let k = dy * 2 + dx;
                                        let p = off + j * stride * 2 + i * 4 + dy * stride + dx * 2;
                                        let v = (u16::from_le_bytes([data[p], data[p + 1]]) >> 4)
                                            .min(1023);
                                        sum[k] += v;
                                        peak[k] = peak[k].max(v);
                                    }
                                }
                            }
                        }
                        *o = Bin { sum, peak };
                    }
                }
            });
        }
    });
}

pub(crate) fn supports(width: u32) -> bool {
    let step = (width as usize / 2)
        .div_ceil(crate::isp::PREVIEW_CELLS)
        .max(1);
    enabled() && (2..=4).contains(&step)
}

pub(crate) fn enabled() -> bool {
    cfg!(target_endian = "little")
        && std::env::var("BRAUN_PREVIEW_CPU_BINNING").is_ok_and(|v| v == "1")
}

// Only the two image workers use performance-core affinity. All control and
// development threads keep their original affinity. Respect the caller's mask.
fn worker_cpus() -> Vec<usize> {
    // SAFETY: zero initializes an empty CPU mask.
    let mut mask = unsafe { std::mem::zeroed::<libc::cpu_set_t>() };
    // SAFETY: mask is writable and sized to cpu_set_t.
    if unsafe { libc::sched_getaffinity(0, size_of_val(&mask), &mut mask) } != 0 {
        return Vec::new();
    }
    let mut cpus = Vec::new();
    for cpu in 0..libc::CPU_SETSIZE as usize {
        // SAFETY: cpu is within the bit range of the mask.
        if !unsafe { libc::CPU_ISSET(cpu, &mask) } {
            continue;
        }
        let cap = std::fs::read_to_string(format!("/sys/devices/system/cpu/cpu{cpu}/cpu_capacity"))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok());
        if let Some(cap) = cap {
            cpus.push((cpu, cap));
        }
    }
    let max = cpus.iter().map(|&(_, cap)| cap).max();
    cpus.into_iter()
        .filter(|&(_, cap)| Some(cap) == max)
        .map(|(cpu, _)| cpu)
        .take(2)
        .collect()
}
fn pin_worker(cpu: Option<usize>) {
    let Some(cpu) = cpu else { return };
    // SAFETY: a zero CPU mask is valid, and cpu came from a checked mask.
    unsafe {
        let mut mask = std::mem::zeroed::<libc::cpu_set_t>();
        libc::CPU_SET(cpu, &mut mask);
        libc::sched_setaffinity(0, size_of_val(&mask), &mask);
    }
}

pub(crate) struct Binner {
    bins: Vec<Bin>,
    cpus: Vec<usize>,
}
impl Binner {
    pub(crate) fn new() -> Self {
        Self {
            bins: Vec::new(),
            cpus: worker_cpus(),
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare(
        &mut self,
        raw: &[u8],
        stride: usize,
        first_x: usize,
        first_y: usize,
        w: usize,
        h: usize,
        step: usize,
    ) -> Result<&[u8], String> {
        if w == 0 || h == 0 || !(1..=4).contains(&step) {
            return Err("unsupported CPU binning geometry".into());
        }
        let end = first_x
            .checked_add(w.checked_mul(step).ok_or("bin width overflow")?)
            .and_then(|v| v.checked_mul(4))
            .ok_or("bin width overflow")?;
        let rows = first_y
            .checked_add(h.checked_mul(step).ok_or("bin height overflow")?)
            .and_then(|v| v.checked_mul(2))
            .ok_or("bin height overflow")?;
        let base = first_y
            .checked_mul(2)
            .and_then(|v| v.checked_mul(stride))
            .and_then(|v| v.checked_add(first_x.checked_mul(4)?))
            .ok_or("bin crop overflow")?;
        let needed = rows
            .checked_sub(1)
            .and_then(|v| v.checked_mul(stride))
            .and_then(|v| v.checked_add(end))
            .ok_or("bin size overflow")?;
        if end > stride || needed > raw.len() {
            return Err("truncated CPU binning input".into());
        }
        let count = w.checked_mul(h).ok_or("bin size overflow")?;
        self.bins.resize(count, Bin::default());
        let input = &raw[base..];
        // Keep original stride. The validated extent covers every complete block.
        match step {
            1 => bin::<1>(&self.cpus, input, stride, w, h, &mut self.bins),
            2 => bin::<2>(&self.cpus, input, stride, w, h, &mut self.bins),
            3 => bin::<3>(&self.cpus, input, stride, w, h, &mut self.bins),
            4 => bin::<4>(&self.cpus, input, stride, w, h, &mut self.bins),
            _ => unreachable!(),
        }
        Ok(self.bytes())
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        // SAFETY: Bin contains exactly eight u16s, has no padding, and the borrow
        // keeps its Vec alive. This path is enabled only on little-endian hosts.
        unsafe {
            std::slice::from_raw_parts(
                self.bins.as_ptr().cast(),
                self.bins.len() * size_of::<Bin>(),
            )
        }
    }

    /// Meter the same sparse cells as the Vulkan path without contended GPU
    /// atomics. Binning already read the raw frame, so no second raw pass or
    /// image-sized intermediate allocation is needed. Preserve the shader's
    /// fixed-point rounding before accumulating exposure and colour statistics.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn statistics(
        &self,
        camera: &crate::camera::Camera,
        rendering: &crate::isp::Rendering,
        digital: f32,
        first_x: usize,
        first_y: usize,
        width: usize,
        height: usize,
        step: usize,
    ) -> crate::isp::Stats {
        use crate::isp::{Shader, ZONES_X, ZONES_Y, lift, stats_from_raw};
        let mut histogram = [0u32; 256];
        let mut middle = [0u32; 256];
        let mut zones = vec![[0.0; 3]; ZONES_X * ZONES_Y];
        let mut counts = vec![0; ZONES_X * ZONES_Y];
        let mut luminance = 0u32;
        let cells_x = camera.width as usize / 2;
        let cells_y = camera.height as usize / 2;
        let has_shading = !camera.colour.shading.is_empty();
        let mut shader = has_shading.then(|| Shader::new(cells_x));
        let cell = camera.bayer.cell().map(|(x, y)| y * 2 + x);
        let scale = 1.0 / (1023.0 - camera.black);
        for y in (0..height).step_by(4) {
            if let Some(shader) = &mut shader {
                shader.row(&rendering.shading, first_y + y * step, cells_y);
            }
            for x in (0..width).step_by(4) {
                let bin = &self.bins[y * width + x];
                let mut avg = cell.map(|i| bin.sum[i] as f32 / (step * step) as f32);
                if matches!(camera.bayer, crate::camera::Bayer::Mono) {
                    avg = [avg.iter().sum::<f32>() * 0.25; 4];
                }
                let brightest = avg.into_iter().fold(0.0f32, f32::max);
                let peak = bin.peak.into_iter().max().unwrap_or(0) as f32;
                let shade = shader
                    .as_ref()
                    .map_or([1.0; 3], |s| s.at(first_x + x * step));
                let rgb = [avg[0], (avg[1] + avg[2]) * 0.5, avg[3]]
                    .map(|v| (v - camera.black).max(0.0) * scale);
                let rgb = std::array::from_fn::<_, 3, _>(|i| rgb[i] * shade[i]);
                let ae =
                    std::array::from_fn::<_, 3, _>(|i| lift(rgb[i] * rendering.wb[i], digital));
                let luma = 0.2126 * ae[0] + 0.7152 * ae[1] + 0.0722 * ae[2];
                luminance += (luma.clamp(0.0, 4.0) * 512.0 + 0.5) as u32;
                if rendering.processing.centre_meter
                    && x >= width / 4
                    && x < width - width / 4
                    && y >= height / 4
                    && y < height - height / 4
                {
                    middle[(luma.clamp(0.0, 1.0) * 255.0 + 0.5) as usize] += 1;
                }
                let hbin =
                    (((brightest - camera.black).max(0.0) * scale * 255.0) as usize).min(255);
                histogram[hbin] += 1;
                if peak < camera.clip {
                    let zone = y * ZONES_Y / height * ZONES_X + x * ZONES_X / width;
                    for (dst, v) in zones[zone].iter_mut().zip(rgb) {
                        *dst += (v * 65536.0 + 0.5) as u32 as f64 / 65536.0;
                    }
                    counts[zone] += 1;
                }
            }
        }
        stats_from_raw(
            &histogram,
            zones,
            counts,
            luminance as f64 / 512.0,
            (width.div_ceil(4) * height.div_ceil(4)) as u32,
            &middle,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_sums_and_peaks_cover_stride_crop_and_saturation() {
        let (width, height, stride) = (52, 44, 112);
        let mut raw = vec![0xa5; stride * height];
        for y in 0..height {
            for x in 0..width {
                let v = ((x * 367 + y * 119) % 4096) as u16;
                raw[y * stride + x * 2..][..2].copy_from_slice(&(v << 4).to_le_bytes());
            }
        }
        let mut binner = Binner::new();
        for step in 1..=4 {
            for (fx, fy) in [(0, 0), (1, 3), (5, 2)] {
                let (w, h) = ((width / 2 - fx) / step, (height / 2 - fy) / step);
                let packed = binner.prepare(&raw, stride, fx, fy, w, h, step).unwrap();
                for (n, p) in packed.chunks_exact(16).enumerate() {
                    let (mut sum, mut peak) = ([0u16; 4], [0u16; 4]);
                    for y in 0..step * 2 {
                        for x in 0..step * 2 {
                            let off = (fy * 2 + n / w * step * 2 + y) * stride
                                + (fx * 2 + n % w * step * 2 + x) * 2;
                            let v = (u16::from_le_bytes([raw[off], raw[off + 1]]) >> 4).min(1023);
                            let k = y % 2 * 2 + x % 2;
                            sum[k] += v;
                            peak[k] = peak[k].max(v);
                        }
                    }
                    let values: Vec<u16> = p
                        .chunks_exact(2)
                        .map(|v| u16::from_le_bytes(v.try_into().unwrap()))
                        .collect();
                    assert_eq!(values[..4], sum);
                    assert_eq!(values[4..], peak);
                }
            }
        }
    }
    #[test]
    fn rejects_invalid_extents() {
        let mut b = Binner::new();
        for (raw, stride, fx, fy, w, h, step) in [
            (vec![0; 100], 32, 0, 0, 2, 2, 2),
            (vec![0; 128], 8, 0, 0, 2, 2, 2),
            (vec![0; 128], 32, 0, 0, 0, 2, 2),
            (vec![0; 128], 32, 0, 0, 2, 2, 0),
            (vec![0; 128], 32, usize::MAX, 0, 2, 2, 2),
            (vec![0; 128], 32, 0, usize::MAX, 2, 2, 2),
        ] {
            assert!(b.prepare(&raw, stride, fx, fy, w, h, step).is_err());
        }
    }
}

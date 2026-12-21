//! The parts of video coding that run side by side, written once in WGSL and run by gpucompute on Vulkan, Direct3D,
//! Metal, OpenGL, CUDA or HIP. Bitstream parsing and entropy coding stay on the processor: each symbol depends on the one before.
//! Compute shaders do not reach a card's video engine, so for whole streams the NVDEC, VA-API, Vulkan Video,
//! Media Foundation and VideoToolbox paths of `plumb-videodec` remain the fast ones.

use std::sync::OnceLock;

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    scale_across: wgpu::ComputePipeline,
    scale_down: wgpu::ComputePipeline,
    rgb: wgpu::ComputePipeline,
    transform: wgpu::ComputePipeline,
    motion: wgpu::ComputePipeline,
    spare: std::sync::Mutex<Vec<wgpu::Buffer>>,
}

/// Separable filter taps of one axis: output `i` reads `width` samples from `start[i]` with `weights[i * width..]`.
pub struct Taps<'a> {
    pub start: &'a [i32],
    pub weights: &'a [f32],
    pub width: usize,
}

/// The process-wide device, or `None` when the machine has none that works.
pub fn shared() -> Option<&'static Gpu> {
    static GPU: OnceLock<Option<Gpu>> = OnceLock::new();
    GPU.get_or_init(|| Gpu::new().map_err(|e| eprintln!("GPU: {e}; using the processor")).ok()).as_ref()
}

struct Pass<'a> {
    pipeline: &'a wgpu::ComputePipeline,
    bindings: &'a [u32],
    groups: [u32; 2],
}

/// Workgroups of 64 threads for `n` items, in rows of 1024 groups (a row is 65536 items).
fn grid(n: usize) -> [u32; 2] {
    [n.div_ceil(64).min(1024) as u32, n.div_ceil(65536) as u32]
}

fn words(values: impl IntoIterator<Item = u32>) -> Vec<u8> {
    values.into_iter().flat_map(u32::to_le_bytes).collect()
}

impl Gpu {
    /// The fastest adapter: a discrete Vulkan device opens in a twentieth of a second where loading every API takes
    /// half of one, so the others are only asked when there is none. `WGPU_BACKEND` overrides the choice.
    pub fn new() -> Result<Gpu, String> {
        let options = wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            ..Default::default()
        };
        let from_env = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
        if std::env::var_os("WGPU_BACKEND").is_none() {
            let mut vulkan = wgpu::InstanceDescriptor::new_without_display_handle();
            vulkan.backends = wgpu::Backends::VULKAN;
            let found = wgpu::Instance::new(vulkan).request_adapter(&options).into_inner();
            if let Some(adapter) = found.ok().filter(|a| a.get_info().device_type == wgpu::DeviceType::DiscreteGpu) {
                return Gpu::on(&adapter);
            }
        }
        let instance = wgpu::Instance::new(from_env);
        let adapter = instance.request_adapter(&options).into_inner().map_err(|e| e.to_string())?;
        Gpu::on(&adapter)
    }

    /// The kernels on one particular adapter.
    pub fn on(adapter: &wgpu::Adapter) -> Result<Gpu, String> {
        let descriptor = wgpu::DeviceDescriptor { required_limits: adapter.limits(), ..Default::default() };
        let (device, queue) = adapter.request_device(&descriptor).into_inner().map_err(|e| e.to_string())?;
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let pipeline = |source: &str| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: None,
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: None,
                layout: None,
                module: &module,
                entry_point: Some("main"),
                compilation_options: Default::default(),
                cache: None,
            })
        };
        let scale_across = pipeline(&[SCALE_HEAD, SCALE_ACROSS].concat());
        let scale_down = pipeline(&[SCALE_HEAD, SCALE_DOWN].concat());
        let rgb = pipeline(RGB);
        let (transform, motion) = (pipeline(TRANSFORM), pipeline(MOTION));
        if let Some(error) = scope.pop().into_inner() {
            return Err(error.to_string());
        }
        Ok(Gpu { device, queue, scale_across, scale_down, rgb, transform, motion, spare: Default::default() })
    }

    /// Binds `inputs` to bindings 0.., then the scratch buffer if `scratch` is not zero, then the output. Runs the
    /// passes in order and reads the output back. Each pass binds only the buffers its shader names.
    fn run(&self, passes: &[Pass], inputs: &[&[u8]], scratch: usize, output: usize) -> Result<Vec<u8>, String> {
        let limit = self.device.limits().max_storage_buffer_binding_size as usize;
        let size = output.div_ceil(4) * 4;
        if size == 0 || size > limit || scratch > limit || inputs.iter().any(|i| i.is_empty() || i.len() > limit) {
            return Err("a buffer is empty or larger than the GPU binds".to_string());
        }
        if passes.iter().any(|p| p.groups.iter().any(|&g| g == 0 || g > 65535)) {
            return Err("too many workgroups".to_string());
        }
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let storage = wgpu::BufferUsages::STORAGE;
        let fill = storage | wgpu::BufferUsages::COPY_DST;
        let mut buffers: Vec<wgpu::Buffer> = inputs
            .iter()
            .map(|contents| {
                let buffer = self.take(contents.len().div_ceil(4) * 4, fill);
                let whole = contents.len() / 4 * 4;
                self.queue.write_buffer(&buffer, 0, &contents[..whole]);
                if whole < contents.len() {
                    let mut tail = [0; 4];
                    tail[..contents.len() - whole].copy_from_slice(&contents[whole..]);
                    self.queue.write_buffer(&buffer, whole as u64, &tail);
                }
                buffer
            })
            .collect();
        if scratch > 0 {
            buffers.push(self.take(scratch.div_ceil(4) * 4, storage));
        }
        buffers.push(self.take(size, storage | wgpu::BufferUsages::COPY_SRC));
        let staging = self.take(size, wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut compute = encoder.begin_compute_pass(&Default::default());
            for pass in passes {
                let entries: Vec<wgpu::BindGroupEntry> = pass
                    .bindings
                    .iter()
                    .map(|&i| wgpu::BindGroupEntry { binding: i, resource: buffers[i as usize].as_entire_binding() })
                    .collect();
                let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout: &pass.pipeline.get_bind_group_layout(0),
                    entries: &entries,
                });
                compute.set_pipeline(pass.pipeline);
                compute.set_bind_group(0, &bind, &[]);
                compute.dispatch_workgroups(pass.groups[0], pass.groups[1], 1);
            }
        }
        if let Some(result) = buffers.last() {
            encoder.copy_buffer_to_buffer(result, 0, &staging, 0, size as u64);
        }
        self.queue.submit([encoder.finish()]);
        let (send, receive) = std::sync::mpsc::channel();
        staging.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = send.send(r);
        });
        self.device.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| e.to_string())?;
        receive.recv().map_err(|e| e.to_string())?.map_err(|e| e.to_string())?;
        if let Some(error) = scope.pop().into_inner() {
            return Err(error.to_string());
        }
        let result = staging.slice(..).get_mapped_range().map_err(|e| e.to_string())?[..output].to_vec();
        staging.unmap();
        buffers.push(staging);
        if let Ok(mut spare) = self.spare.lock() {
            spare.extend(buffers);
            // Pictures of many sizes must not pile up.
            let excess = spare.len().saturating_sub(16);
            spare.drain(..excess);
        }
        Ok(result)
    }

    /// A buffer of exactly this size and use, kept from an earlier call if there is one.
    fn take(&self, size: usize, usage: wgpu::BufferUsages) -> wgpu::Buffer {
        let kept = self.spare.lock().ok().and_then(|mut spare| {
            let i = spare.iter().position(|b| b.size() == size as u64 && b.usage() == usage)?;
            Some(spare.swap_remove(i))
        });
        kept.unwrap_or_else(|| {
            self.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: size as u64,
                usage,
                mapped_at_creation: false,
            })
        })
    }

    /// Resizes a plane of `channels` interleaved bytes: across the rows first, then down the columns.
    pub fn scale(
        &self,
        src: &[u8],
        [sw, sh, channels]: [usize; 3],
        [dw, dh]: [usize; 2],
        x: &Taps,
        y: &Taps,
    ) -> Result<Vec<u8>, String> {
        let output = dw * dh * channels;
        let words_out = output.div_ceil(4);
        let between = dw * channels * sh;
        let params = [sw, sh, channels, dw, x.width, y.width, words_out, x.start.len(), x.weights.len(), output];
        let starts = words(x.start.iter().chain(y.start).map(|&v| v as u32));
        let weights = words(x.weights.iter().chain(y.weights).map(|v| v.to_bits()));
        let mut source = src.to_vec();
        source.resize(src.len().div_ceil(4) * 4, 0);
        let passes = [
            Pass { pipeline: &self.scale_across, bindings: &[0, 1, 2, 3, 4], groups: grid(between) },
            Pass { pipeline: &self.scale_down, bindings: &[0, 2, 3, 4, 5], groups: grid(words_out) },
        ];
        let params = words(params.map(|v| v as u32));
        self.run(&passes, &[&params, &source, &starts, &weights], between * 4, output)
    }

    /// Y, Cb and Cr planes to packed RGB, with the subsampled chroma interpolated (centre sited) on the way.
    /// `levels` is the luma offset, the luma and chroma spans and the matrix's red and blue weights.
    pub fn planes_to_rgb(
        &self,
        [y, u, v]: [&[u8]; 3],
        [width, height]: [usize; 2],
        [shift_x, shift_y]: [u32; 2],
        levels: [f32; 5],
    ) -> Result<Vec<u8>, String> {
        let (cw, ch) = (width.div_ceil(1 << shift_x), height.div_ceil(1 << shift_y));
        let count = width * height;
        if count == 0 || y.len() != count || u.len() != cw * ch || v.len() != cw * ch {
            return Err("the planes do not match".to_string());
        }
        let mut planes = [y, u, v].concat();
        planes.resize(planes.len().div_ceil(4) * 4, 0);
        let total = (count * 3).div_ceil(4);
        let mut params = vec![width as u32, height as u32, cw as u32, ch as u32, shift_x, shift_y, total as u32, 0];
        params.extend(levels.map(f32::to_bits));
        let passes = [Pass { pipeline: &self.rgb, bindings: &[0, 1, 2], groups: grid(total) }];
        self.run(&passes, &[&words(params), &planes], 0, count * 3)
    }

    /// The H.264 4x4 inverse transform of many blocks of dequantized coefficients, in raster order.
    pub fn inverse_transform_4x4(&self, coefficients: &[[i32; 16]]) -> Result<Vec<[i32; 16]>, String> {
        let input = words(coefficients.iter().flatten().map(|&v| v as u32));
        let count = coefficients.len();
        let params = words([count as u32, 65536]);
        let passes = [Pass { pipeline: &self.transform, bindings: &[0, 1, 2], groups: grid(count) }];
        let out = self.run(&passes, &[&params, &input], 0, count * 64)?;
        Ok(out
            .chunks_exact(64)
            .map(|b| std::array::from_fn(|i| i32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]])))
            .collect())
    }

    /// For every whole 16x16 block of `current`, the offset within `radius` of the best match in `previous` and its
    /// sum of absolute differences, row by row. Ties go to the first offset in scan order.
    pub fn motion_search(
        &self,
        current: &[u8],
        previous: &[u8],
        width: usize,
        height: usize,
        radius: usize,
    ) -> Result<Vec<(i32, i32, u32)>, String> {
        let (columns, rows) = (width / 16, height / 16);
        if current.len() < width * height || previous.len() < width * height {
            return Err("a plane is smaller than the picture".to_string());
        }
        let pad = |plane: &[u8]| {
            let mut p = plane.to_vec();
            p.resize(p.len().div_ceil(4) * 4, 0);
            p
        };
        if radius > 31 {
            return Err("the search radius is at most 31".to_string());
        }
        let params = words([width, height, radius, columns].map(|v| v as u32));
        let groups = [columns as u32, rows as u32];
        let passes = [Pass { pipeline: &self.motion, bindings: &[0, 1, 2, 3], groups }];
        let out = self.run(&passes, &[&params, &pad(current), &pad(previous)], 0, columns * rows * 12)?;
        Ok(out
            .chunks_exact(12)
            .map(|c| {
                let word = |i: usize| u32::from_le_bytes([c[i], c[i + 1], c[i + 2], c[i + 3]]);
                (word(0) as i32, word(4) as i32, word(8))
            })
            .collect())
    }
}

const SCALE_HEAD: &str = r"
struct Params { sw: u32, sh: u32, channels: u32, dw: u32, wx: u32, wy: u32, total: u32, starts: u32, weights: u32, bytes: u32 }
@group(0) @binding(0) var<storage, read> p: Params;
@group(0) @binding(2) var<storage, read> starts: array<i32>;
@group(0) @binding(3) var<storage, read> weights: array<f32>;
@group(0) @binding(4) var<storage, read_write> between: array<f32>;
";

const SCALE_ACROSS: &str = r"
@group(0) @binding(1) var<storage, read> src: array<u32>;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let at = id.y * 65536u + id.x;
    let row = p.dw * p.channels;
    if (at >= row * p.sh) { return; }
    let y = at / row;
    let x = (at % row) / p.channels;
    let c = (at % row) % p.channels;
    var line = 0.0;
    for (var i = 0u; i < p.wx; i++) {
        let sx = u32(clamp(starts[x] + i32(i), 0, i32(p.sw) - 1));
        let index = (y * p.sw + sx) * p.channels + c;
        line += f32((src[index >> 2u] >> ((index & 3u) * 8u)) & 255u) * weights[x * p.wx + i];
    }
    between[at] = line;
}
";

const SCALE_DOWN: &str = r"
@group(0) @binding(5) var<storage, read_write> dst: array<u32>;

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let word = id.y * 65536u + id.x;
    if (word >= p.total) { return; }
    let row = p.dw * p.channels;
    var packed = 0u;
    for (var b = 0u; b < 4u; b++) {
        let index = word * 4u + b;
        if (index >= p.bytes) { continue; }
        let y = index / row;
        let across = index % row;
        var sum = 0.0;
        for (var j = 0u; j < p.wy; j++) {
            let sy = u32(clamp(starts[p.starts + y] + i32(j), 0, i32(p.sh) - 1));
            sum += between[sy * row + across] * weights[p.weights + y * p.wy + j];
        }
        packed |= u32(clamp(sum + 0.5, 0.0, 255.0)) << (b * 8u);
    }
    dst[word] = packed;
}
";

const RGB: &str = r"
struct Params { width: u32, height: u32, cw: u32, ch: u32, sx: u32, sy: u32, total: u32, pad: u32, off: f32, ys: f32, cs: f32, kr: f32, kb: f32 }
@group(0) @binding(0) var<storage, read> p: Params;
@group(0) @binding(1) var<storage, read> planes: array<u32>;
@group(0) @binding(2) var<storage, read_write> dst: array<u32>;

fn sample(index: u32) -> f32 {
    return f32((planes[index >> 2u] >> ((index & 3u) * 8u)) & 255u);
}

fn chroma(base: u32, x: u32, y: u32) -> f32 {
    if (p.sx == 0u && p.sy == 0u) { return sample(base + y * p.width + x); }
    let fx = max((f32(x) + 0.5) / f32(1u << p.sx) - 0.5, 0.0);
    let fy = max((f32(y) + 0.5) / f32(1u << p.sy) - 0.5, 0.0);
    let x0 = u32(fx);
    let y0 = u32(fy);
    let x1 = min(x0 + 1u, p.cw - 1u);
    let y1 = min(y0 + 1u, p.ch - 1u);
    let ax = fx - f32(x0);
    let top = mix(sample(base + y0 * p.cw + x0), sample(base + y0 * p.cw + x1), ax);
    let low = mix(sample(base + y1 * p.cw + x0), sample(base + y1 * p.cw + x1), ax);
    return mix(top, low, fy - f32(y0));
}

fn pixel(i: u32) -> vec3<u32> {
    let x = i % p.width;
    let row = i / p.width;
    let base = p.width * p.height;
    let y = (sample(i) - p.off) / p.ys;
    let pb = (chroma(base, x, row) - 128.0) / p.cs;
    let pr = (chroma(base + p.cw * p.ch, x, row) - 128.0) / p.cs;
    let r = y + 2.0 * (1.0 - p.kr) * pr;
    let b = y + 2.0 * (1.0 - p.kb) * pb;
    let g = (y - p.kr * r - p.kb * b) / (1.0 - p.kr - p.kb);
    return vec3<u32>(clamp(vec3<f32>(r, g, b) * 255.0 + 0.5, vec3<f32>(0.0), vec3<f32>(255.0)));
}

// Four pixels make three words.
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let group = id.y * 65536u + id.x;
    let count = p.width * p.height;
    if (group * 4u >= count) { return; }
    let a = pixel(group * 4u);
    let b = pixel(min(group * 4u + 1u, count - 1u));
    let c = pixel(min(group * 4u + 2u, count - 1u));
    let d = pixel(min(group * 4u + 3u, count - 1u));
    let at = group * 3u;
    dst[at] = a.x | (a.y << 8u) | (a.z << 16u) | (b.x << 24u);
    if (at + 1u < p.total) { dst[at + 1u] = b.y | (b.z << 8u) | (c.x << 16u) | (c.y << 24u); }
    if (at + 2u < p.total) { dst[at + 2u] = c.z | (d.x << 8u) | (d.y << 16u) | (d.z << 24u); }
}
";

const TRANSFORM: &str = r"
struct Params { count: u32, across: u32 }
@group(0) @binding(0) var<storage, read> p: Params;
@group(0) @binding(1) var<storage, read> src: array<i32>;
@group(0) @binding(2) var<storage, read_write> dst: array<i32>;

fn pass4(d: vec4<i32>) -> vec4<i32> {
    let e0 = d.x + d.z;
    let e1 = d.x - d.z;
    let e2 = (d.y >> 1u) - d.w;
    let e3 = d.y + (d.w >> 1u);
    return vec4<i32>(e0 + e3, e1 + e2, e1 - e2, e0 - e3);
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let block = id.y * p.across + id.x;
    if (block >= p.count) { return; }
    let base = block * 16u;
    var rows: array<vec4<i32>, 4>;
    for (var r = 0u; r < 4u; r++) {
        let at = base + r * 4u;
        rows[r] = pass4(vec4<i32>(src[at], src[at + 1u], src[at + 2u], src[at + 3u]));
    }
    for (var c = 0u; c < 4u; c++) {
        let column = pass4(vec4<i32>(rows[0][c], rows[1][c], rows[2][c], rows[3][c]));
        for (var r = 0u; r < 4u; r++) {
            dst[base + r * 4u + c] = (column[r] + 32) >> 6u;
        }
    }
}
";

const MOTION: &str = r"
struct Params { width: u32, height: u32, radius: u32, columns: u32 }
@group(0) @binding(0) var<storage, read> p: Params;
@group(0) @binding(1) var<storage, read> current: array<u32>;
@group(0) @binding(2) var<storage, read> previous: array<u32>;
@group(0) @binding(3) var<storage, read_write> dst: array<u32>;

var<workgroup> block: array<u32, 64>;
var<workgroup> best: atomic<u32>;

fn bytes(w: u32) -> vec4<i32> {
    return vec4<i32>(i32(w & 255u), i32((w >> 8u) & 255u), i32((w >> 16u) & 255u), i32(w >> 24u));
}

fn now(at: u32) -> u32 {
    let shift = (at & 3u) * 8u;
    if (shift == 0u) { return current[at >> 2u]; }
    return (current[at >> 2u] >> shift) | (current[(at >> 2u) + 1u] << (32u - shift));
}

fn before(at: u32) -> u32 {
    let shift = (at & 3u) * 8u;
    if (shift == 0u) { return previous[at >> 2u]; }
    return (previous[at >> 2u] >> shift) | (previous[(at >> 2u) + 1u] << (32u - shift));
}

// One block per workgroup; its 64 threads share out the candidate offsets. The smallest (sum, scan index) wins,
// so ties go to the first offset.
@compute @workgroup_size(64)
fn main(@builtin(workgroup_id) group: vec3<u32>, @builtin(local_invocation_index) thread: u32) {
    let ox = i32(group.x * 16u);
    let oy = i32(group.y * 16u);
    block[thread] = now(u32(oy + i32(thread / 4u)) * p.width + u32(ox) + (thread % 4u) * 4u);
    if (thread == 0u) { atomicStore(&best, 0xffffffffu); }
    workgroupBarrier();
    let radius = i32(p.radius);
    let side = 2u * p.radius + 1u;
    var mine = 0xffffffffu;
    for (var at = thread; at < side * side; at += 64u) {
        let dx = i32(at % side) - radius;
        let dy = i32(at / side) - radius;
        if (ox + dx < 0 || ox + dx + 16 > i32(p.width) || oy + dy < 0 || oy + dy + 16 > i32(p.height)) { continue; }
        var sad = vec4<i32>(0);
        var from = u32(oy + dy) * p.width + u32(ox + dx);
        for (var y = 0u; y < 16u; y++) {
            for (var x = 0u; x < 4u; x++) {
                sad += abs(bytes(block[y * 4u + x]) - bytes(before(from + x * 4u)));
            }
            from += p.width;
        }
        mine = min(mine, (u32(sad.x + sad.y + sad.z + sad.w) << 12u) | at);
    }
    atomicMin(&best, mine);
    workgroupBarrier();
    if (thread == 0u) {
        let found = atomicLoad(&best);
        let at = found & 4095u;
        let out = (group.y * p.columns + group.x) * 3u;
        dst[out] = u32(i32(at % side) - radius);
        dst[out + 1u] = u32(i32(at / side) - radius);
        dst[out + 2u] = found >> 12u;
    }
}
";

#[cfg(test)]
mod tests {
    use super::{Gpu, Taps};

    #[test]
    fn kernels_match_the_processor() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        for adapter in instance.enumerate_adapters(wgpu::Backends::all()).into_inner() {
            let info = adapter.get_info();
            let name = format!("{:?} {}", info.backend, info.name);
            println!("{name}");
            let gpu = Gpu::on(&adapter).unwrap_or_else(|e| panic!("{name}: {e}"));
            check(&gpu, &name);
        }
    }

    fn check(gpu: &Gpu, name: &str) {
        let noise: Vec<u8> = (0..64 * 64u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        // The picture moved 3 right and 2 down: inner blocks are found 3 left and 2 up.
        let moved: Vec<u8> = (0..64 * 64).map(|i| noise[((i / 64 + 62) % 64) * 64 + (i % 64 + 61) % 64]).collect();
        assert_eq!(gpu.motion_search(&moved, &noise, 64, 64, 4).expect(name)[5], (-3, -2, 0), "{name}");
        let blocks: Vec<[i32; 16]> =
            (0..200).map(|b| std::array::from_fn(|i| if i == 0 { b * 64 } else { 0 })).collect();
        for (b, out) in gpu.inverse_transform_4x4(&blocks).expect(name).iter().enumerate() {
            assert_eq!(*out, [b as i32; 16], "{name}");
        }
        let previous: Vec<u8> = (0..64 * 64).map(|i| (i * 7 % 251) as u8).collect();
        let found = gpu.motion_search(&previous, &previous, 64, 64, 4).expect(name);
        assert!(found.iter().all(|&(_, _, sad)| sad == 0), "{name}");
        let levels = [16.0, 219.0, 224.0, 0.299, 0.114];
        let grey = gpu.planes_to_rgb([&[126; 15], &[128; 6], &[128; 6]], [5, 3], [1, 1], levels).expect(name);
        assert_eq!(grey, [128; 45], "{name}");
        // One tap of weight 1 per output, every other sample: a plain decimation.
        let start: Vec<i32> = (0..8).map(|i| i * 2).collect();
        let weights = [1.0f32; 8];
        let taps = Taps { start: &start, weights: &weights, width: 1 };
        let source: Vec<u8> = (0..=255).collect();
        let small = gpu.scale(&source, [16, 16, 1], [8, 8], &taps, &taps).expect(name);
        let expected: Vec<u8> = (0..64).map(|i| source[(i / 8) * 32 + (i % 8) * 2]).collect();
        assert_eq!(small, expected, "{name}");
    }
}

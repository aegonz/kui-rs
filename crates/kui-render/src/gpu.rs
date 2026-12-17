//! The thin facade every wgpu call on the frame path goes through.
//!
//! Each function enters [`AllocRegion::Wgpu`] for exactly the length of its
//! wgpu call, so wgpu's allocations are counted apart from the renderer's
//! own by construction (`regions`), not by guessing which side made them.
//! One exception: the mapped route's `Buffer::as_hal` guard
//! (`upload/mapped.rs`) is taken outside it; it takes a lock and looks up
//! the buffer, and allocates nothing.

use std::ops::Range;
use std::time::Duration;

use crate::device::{DeviceShared, LockWaits};
use crate::regions::{AllocRegion, RegionGuard};

/// `device.poll`, under the device's maintain lock, its wait counted.
pub(crate) fn poll(
    shared: &DeviceShared,
    poll: wgpu::PollType,
    waits: &mut LockWaits,
) -> Result<wgpu::PollStatus, wgpu::PollError> {
    let _wgpu = AllocRegion::Wgpu.enter();
    shared.poll_counted(poll, waits)
}

/// Block until `index` is done, at most `bound` (see [`DeviceShared::wait`]).
pub(crate) fn wait(
    shared: &DeviceShared,
    index: &wgpu::SubmissionIndex,
    bound: Duration,
    waits: &mut LockWaits,
) -> Result<(), wgpu::PollError> {
    let _wgpu = AllocRegion::Wgpu.enter();
    shared.wait_counted(index, bound, waits)
}

/// A new command encoder.
pub(crate) fn encoder(device: &wgpu::Device) -> wgpu::CommandEncoder {
    let _wgpu = AllocRegion::Wgpu.enter();
    device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("kui frame"),
    })
}

/// A default view of `texture`: a drawable's, each frame. Its drop is
/// counted as wgpu's too ([`View`]).
pub(crate) fn view(texture: &wgpu::Texture) -> View {
    let _wgpu = AllocRegion::Wgpu.enter();
    View {
        view: texture.create_view(&wgpu::TextureViewDescriptor::default()),
        region: None,
    }
}

/// A [`view`]'s view, whose drop is counted as wgpu's (F-333): its handle
/// is wgpu's (in wgpu 31 it holds wgpu-core's own view, which is freed when
/// its last holder lets go: at this drop, or in a later poll while a
/// submission still holds it). It drops where it lies, never
/// moved: [`Drop::drop`] enters wgpu's region, then the fields drop in
/// their order, the view first and the region's guard last.
pub(crate) struct View {
    view: wgpu::TextureView,
    region: Option<RegionGuard>,
}

impl std::ops::Deref for View {
    type Target = wgpu::TextureView;

    fn deref(&self) -> &wgpu::TextureView {
        &self.view
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.region = Some(AllocRegion::Wgpu.enter());
    }
}

/// One buffer-to-buffer copy.
pub(crate) fn copy_buffer(
    encoder: &mut wgpu::CommandEncoder,
    source: &wgpu::Buffer,
    source_offset: u64,
    destination: &wgpu::Buffer,
    destination_offset: u64,
    size: u64,
) {
    let _wgpu = AllocRegion::Wgpu.enter();
    encoder.copy_buffer_to_buffer(source, source_offset, destination, destination_offset, size);
}

/// One copy of staged rows into a texture.
pub(crate) fn copy_to_texture(
    encoder: &mut wgpu::CommandEncoder,
    source: wgpu::TexelCopyBufferInfo<'_>,
    destination: wgpu::TexelCopyTextureInfo<'_>,
    size: wgpu::Extent3d,
) {
    let _wgpu = AllocRegion::Wgpu.enter();
    encoder.copy_buffer_to_texture(source, destination, size);
}

/// `queue.write_buffer`: the degraded route's write.
pub(crate) fn write_buffer(queue: &wgpu::Queue, buffer: &wgpu::Buffer, offset: u64, data: &[u8]) {
    let _wgpu = AllocRegion::Wgpu.enter();
    queue.write_buffer(buffer, offset, data);
}

/// `queue.write_texture`: the degraded route's texture write.
pub(crate) fn write_texture(
    queue: &wgpu::Queue,
    destination: wgpu::TexelCopyTextureInfo<'_>,
    data: &[u8],
    layout: wgpu::TexelCopyBufferLayout,
    size: wgpu::Extent3d,
) {
    let _wgpu = AllocRegion::Wgpu.enter();
    queue.write_texture(destination, data, layout, size);
}

/// Finish `encoder` and submit it, under the device's maintain lock, its
/// wait counted. `None`: nothing was submitted, the device is lost
/// ([`DeviceShared::submit`]).
pub(crate) fn submit(
    shared: &DeviceShared,
    encoder: wgpu::CommandEncoder,
    waits: &mut LockWaits,
) -> Option<wgpu::SubmissionIndex> {
    let _wgpu = AllocRegion::Wgpu.enter();
    shared.submit_counted(encoder.finish(), waits)
}

/// A render pass whose every call, its end included, is counted as wgpu's.
pub(crate) struct Pass<'e> {
    pass: Option<wgpu::RenderPass<'e>>,
}

impl<'e> Pass<'e> {
    /// Begin a pass on `encoder`.
    pub(crate) fn begin(
        encoder: &'e mut wgpu::CommandEncoder,
        descriptor: &wgpu::RenderPassDescriptor<'_>,
    ) -> Self {
        let _wgpu = AllocRegion::Wgpu.enter();
        Self {
            pass: Some(encoder.begin_render_pass(descriptor)),
        }
    }

    fn pass(&mut self) -> &mut wgpu::RenderPass<'e> {
        self.pass.as_mut().expect("a pass is live until dropped")
    }

    /// Bind `pipeline` and the window's main bind group.
    pub(crate) fn bind(&mut self, pipeline: &wgpu::RenderPipeline, group: &wgpu::BindGroup) {
        let _wgpu = AllocRegion::Wgpu.enter();
        let pass = self.pass();
        pass.set_pipeline(pipeline);
        pass.set_bind_group(kui_records::bindings::GROUP, group, &[]);
    }

    /// Bind `pipeline` and `group` at `index`: a pass of another layout,
    /// such as the composite's.
    pub(crate) fn bind_at(
        &mut self,
        pipeline: &wgpu::RenderPipeline,
        index: u32,
        group: &wgpu::BindGroup,
    ) {
        let _wgpu = AllocRegion::Wgpu.enter();
        let pass = self.pass();
        pass.set_pipeline(pipeline);
        pass.set_bind_group(index, group, &[]);
    }

    /// Set `group` at `index`, keeping the pipeline and the other groups:
    /// a group only some of the pass's pipelines have.
    pub(crate) fn set_group(&mut self, index: u32, group: &wgpu::BindGroup) {
        let _wgpu = AllocRegion::Wgpu.enter();
        self.pass().set_bind_group(index, group, &[]);
    }

    /// Switch to `pipeline`, keeping the bind groups: the next kind.
    pub(crate) fn switch(&mut self, pipeline: &wgpu::RenderPipeline) {
        let _wgpu = AllocRegion::Wgpu.enter();
        self.pass().set_pipeline(pipeline);
    }

    /// Draw `instances` of a strip of `vertices` vertices (4: a quad).
    pub(crate) fn draw_strips(&mut self, vertices: u32, instances: Range<u32>) {
        let _wgpu = AllocRegion::Wgpu.enter();
        self.pass().draw(0..vertices, instances);
    }

    /// Draw `instances` of the quads' inset strip: vertices 4 to 13, which
    /// the quad vertex shader reads as a 10-vertex strip (`quad.wgsl`). An
    /// inset shadow it can hollow draws the ring around its untouched
    /// interior; any other record draws its 4-vertex strip and six
    /// vertices of no area. The strip REQUIRES the vertex index to count
    /// from the draw's first vertex, which it does on every backend wgpu
    /// targets (on DX12 through wgpu's first-vertex emulation). Counted
    /// from 0, a record with no ring would draw its quad again over itself
    /// (corners 0 1 2 3 0 1 2 3 3 3), so a translucent one would blend
    /// twice: never use it where the index counts from 0.
    pub(crate) fn draw_hollow(&mut self, instances: Range<u32>) {
        let _wgpu = AllocRegion::Wgpu.enter();
        self.pass().draw(4..14, instances);
    }

    /// Restrict clip-space mapping to the target's drawn extent
    /// `(0, 0, width, height)` inside a larger backing texture.
    pub(crate) fn viewport(&mut self, (width, height): (u32, u32)) {
        let _wgpu = AllocRegion::Wgpu.enter();
        self.pass()
            .set_viewport(0.0, 0.0, width as f32, height as f32, 0.0, 1.0);
    }

    /// Set the pass's blend constant to `value` on the colour channels (and
    /// alpha, which no pipeline reads): the composite's `1 - dim`.
    pub(crate) fn blend_constant(&mut self, value: f64) {
        let _wgpu = AllocRegion::Wgpu.enter();
        self.pass().set_blend_constant(wgpu::Color {
            r: value,
            g: value,
            b: value,
            a: value,
        });
    }

    /// Keep the draws that follow to the device-pixel rect `x0, y0, x1, y1`
    /// (half open).
    pub(crate) fn scissor(&mut self, [x0, y0, x1, y1]: [u32; 4]) {
        let _wgpu = AllocRegion::Wgpu.enter();
        self.pass().set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
    }

    /// Draw one triangle over the whole attachment, kept to the scissor's
    /// rect: the fill pipeline's (bound with [`Self::bind`]: the rect takes
    /// the clear colour) or the composite's (bound with [`Self::bind_at`]).
    pub(crate) fn triangle(&mut self) {
        let _wgpu = AllocRegion::Wgpu.enter();
        self.pass().draw(0..3, 0..1);
    }
}

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        let _wgpu = AllocRegion::Wgpu.enter();
        drop(self.pass.take());
    }
}

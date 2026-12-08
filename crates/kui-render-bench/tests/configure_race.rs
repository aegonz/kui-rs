//! A surface configure racing another thread's submits on one device
//! (F-284). wgpu-core 30's configure waited for the device to go idle, and
//! failed (`GpuWaitTimeout`, a wgpu error, which panics by default) when a
//! submit landed while it waited; wgpu-core 31's waits with no timeout and
//! holds the queue's submit lock across the swapchain's remaking.
//! `DeviceShared::configure` holds the device's maintain lock across it,
//! which every submit takes too, so a window's configure waits out another
//! window's submit either way.
//!
//! Needs a Metal adapter, not a window: the surface is on a bare
//! `CAMetalLayer`. A source gate keeps the shared device's windows on the
//! lock.
#![cfg(target_os = "macos")]
// The layer's `+new` and the surface on its pointer, each with its safety
// argument.
#![allow(unsafe_code)]

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread;

use kui_render::{DeviceOptions, DeviceShared, LockWaits};
use objc2_06::rc::Retained;
use objc2_06::runtime::AnyObject;
use objc2_06::{class, msg_send};

/// The configures raced against the submits.
const CONFIGURES: u32 = 60;
/// The side of the texture each submit clears: enough GPU work that every
/// configure's wait for the device to go idle has submits landing in it.
const TARGET: u32 = 2048;

/// Sets its flag when dropped, on a panic's unwind too.
struct StopOnDrop<'a>(&'a AtomicBool);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[test]
fn a_configure_waits_out_another_threads_submits() {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::METAL,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    // SAFETY: `+new` on `CAMetalLayer` takes no arguments and returns a
    // retained, initialised layer.
    let layer: Retained<AnyObject> = unsafe { msg_send![class!(CAMetalLayer), new] };
    let ptr = Retained::as_ptr(&layer)
        .cast_mut()
        .cast::<std::ffi::c_void>();
    // SAFETY: `layer` is a live `CAMetalLayer`; wgpu-hal retains it, and the
    // surface drops before the layer.
    let surface = unsafe {
        instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(ptr))
    }
    .expect("a Metal surface on a CAMetalLayer");
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        compatible_surface: Some(&surface),
        ..Default::default()
    }))
    .expect("the GPU tests need a Metal adapter");
    let shared = DeviceShared::from_adapter(&adapter, &DeviceOptions::default()).expect("a device");
    let caps = surface.get_capabilities(&adapter);
    let mut config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: caps.formats[0],
        color_space: wgpu::SurfaceColorSpace::Auto,
        width: 256,
        height: 256,
        present_mode: wgpu::PresentMode::Fifo,
        alpha_mode: caps.alpha_modes[0],
        view_formats: vec![],
        desired_maximum_frame_latency: 1,
    };
    shared.configure(&surface, &config);
    let target = shared.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("configure race target"),
        size: wgpu::Extent3d {
            width: TARGET,
            height: TARGET,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = target.create_view(&wgpu::TextureViewDescriptor::default());
    let (stop, submits) = (AtomicBool::new(false), AtomicU64::new(0));
    let mut waits = LockWaits::default();
    let submit_waits = thread::scope(|scope| {
        let submitter = scope.spawn(|| {
            let mut waits = LockWaits::default();
            while !stop.load(Ordering::Relaxed) {
                let mut encoder = shared
                    .device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: None,
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                }));
                shared.submit_counted(encoder.finish(), &mut waits);
                submits.fetch_add(1, Ordering::Relaxed);
            }
            waits
        });
        {
            // The submitter stops when the configures end, a failed one's
            // panic included, so the scope can join it and report the panic.
            let _stop = StopOnDrop(&stop);
            // Each configure starts right after a submit returned, while
            // the submitter goes on: its next submit lands in the
            // configure's wait for the device to go idle unless the lock
            // holds it back. A submitter that stopped (a panic) ends the
            // configures, so the join below reports it.
            let mut last = 0;
            'configures: for at in 0..CONFIGURES {
                while submits.load(Ordering::Relaxed) == last {
                    if submitter.is_finished() {
                        break 'configures;
                    }
                    thread::yield_now();
                }
                config.width = 256 + 64 * (at % 2);
                shared.configure_counted(&surface, &config, &mut waits);
                last = submits.load(Ordering::Relaxed);
            }
        }
        submitter
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    });
    let submitted = submits.load(Ordering::Relaxed);
    drop(surface);
    drop(layer);
    assert_eq!(
        waits.taken,
        u64::from(CONFIGURES),
        "every configure took the lock"
    );
    assert!(
        submitted >= u64::from(CONFIGURES),
        "a submit came before each configure ({submitted} submits)"
    );
    // The race happened: a submit waited out a configure, or a configure
    // a submit.
    assert!(
        waits.waited + submit_waits.waited > 0,
        "the threads met at the lock (configures {waits:?}, submits {submit_waits:?})"
    );
}

/// Every configure on the shared device takes its lock: kui-host's surface
/// configures only through its [`DeviceAccess`], whose one raw configure is
/// `DeviceAccess::direct`'s, and the windows of kui-app and first light,
/// which share one device, configure through `DeviceShared`, never the
/// direct access.
///
/// [`DeviceAccess`]: kui_host::graphics::DeviceAccess
#[test]
fn shared_device_windows_configure_under_the_lock() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let read = |path: &str| std::fs::read_to_string(crates.join(path)).expect(path);
    let surface = read("kui-host/src/graphics/surface.rs");
    let code = surface
        .split("\n#[cfg(test)]")
        .next()
        .expect("the surface's code");
    let raw: Vec<&str> = code
        .lines()
        .filter(|line| {
            !line.trim_start().starts_with("//")
                && (line.contains("surface.configure(") || line.contains("surface().configure("))
        })
        .collect();
    assert_eq!(
        raw.len(),
        1,
        "kui-host's surface configures through its access only: {raw:?}"
    );
    assert!(
        raw[0].contains(
            "configure: Box::new(move |surface, config| surface.configure(&device, config))"
        ),
        "the one raw configure is DeviceAccess::direct's: {}",
        raw[0]
    );
    for (path, through) in [
        (
            "kui-app/src/runner.rs",
            "configure_on.configure(surface, config)",
        ),
        (
            "kui-render-bench/src/first_light/window.rs",
            "configure_on.configure_counted(surface, config",
        ),
    ] {
        let text = read(path);
        assert!(
            !text.contains("DeviceAccess::direct"),
            "{path}: a window on the shared device takes the direct access"
        );
        assert!(
            text.contains(through),
            "{path}: its windows configure through DeviceShared"
        );
    }
}

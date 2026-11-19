//! GPU graphics and rendering infrastructure.
//!
//! This module provides the low-level GPU abstraction layer built on wgpu,
//! handling device initialization, surface management, and rendering.
//!
//! # Architecture
//!
//! The graphics system is split into shared and per-window components:
//!
//! - **Shared** ([`GraphicsContext`]): GPU instance, adapter, device, and queue
//! - **Per-window** ([`WindowSurface`]): Swap chain and rendering surface
//!
//! This design allows efficient resource sharing while maintaining independent
//! rendering for each window.
//!
//! # Backend Support
//!
//! Only Vulkan and Metal backends are enabled:
//!
//! | Platform | Backend |
//! |----------|---------|
//! | Linux    | Vulkan  |
//! | macOS    | Metal   |
//! | Windows  | Vulkan  |
//!
//! # Color Scheme
//!
//! The framework uses the [Catppuccin Mocha](https://catppuccin.com/) color
//! palette: a window's default background is its "Base" color (`#1e1e2e`).
//!
//! # Example
//!
//! ```ignore
//! // Initialize shared graphics context
//! let context = GraphicsContext::new(fonts, None, Arc::new(shader_registry)).await;
//!
//! // Create a surface for a window
//! let surface = WindowSurface::new(
//!     &context,
//!     window,
//!     LatencyProfile::default(),
//!     background,
//! );
//!
//! // Render loop
//! surface.render();
//! ```
//!
//! ---
//!
//! # Understanding GPU Rendering, VSync, and Tearing
//!
//! This section explains how GPU rendering works for developers familiar with
//! backend systems but new to graphics programming.
//!
//! ## The Problem: GPU and Monitor Are Asynchronous
//!
//! Think of it like a producer-consumer problem:
//!
//! ```text
//! ┌─────────────────┐         ┌─────────────────┐
//! │   GPU (Producer)│         │ Monitor (Consumer)│
//! │   Renders frames│  ───►   │ Displays at 60Hz │
//! │   at variable   │         │ (fixed cadence)  │
//! │   speed         │         │                  │
//! └─────────────────┘         └─────────────────┘
//!      ~200 FPS                   60 FPS fixed
//! ```
//!
//! The GPU might render at 200 FPS, but your monitor only refreshes 60 times
//! per second. **They're not synchronized.**
//!
//! ## What Is Tearing?
//!
//! The monitor reads pixel data from a **framebuffer**. It scans the buffer
//! top-to-bottom, left-to-right, painting each pixel to the physical display:
//!
//! ```text
//! Monitor scanning:          What happens with tearing:
//! ┌────────────────┐         ┌────────────────┐
//! │░░░░░░░░░░░░░░░░│ ←scan   │ Frame 1 (old)  │ ← Monitor read this part
//! │░░░░░░░░░░░░░░░░│         │                │
//! │░░░░░░░░░░░░░░░░│         ├────────────────┤ ← GPU wrote new frame HERE
//! │                │         │ Frame 2 (new)  │    while monitor was scanning!
//! │                │         │                │
//! └────────────────┘         └────────────────┘
//!                            You see BOTH frames = visible tear line
//! ```
//!
//! **Tearing** = The GPU overwrites the buffer while the monitor is actively
//! reading it. You see the top half of one frame and bottom half of another,
//! with a visible horizontal line where they meet.
//!
//! It's like modifying a database row while someone is reading it (dirty read).
//!
//! ## Solution 1: Double Buffering + VSync
//!
//! Instead of one buffer, use two:
//!
//! ```text
//! ┌─────────────┐      ┌─────────────┐
//! │ Front Buffer│      │ Back Buffer │
//! │ (displayed) │      │ (rendering) │
//! └─────────────┘      └─────────────┘
//!        ▲                    │
//!        │     SWAP           │
//!        └────────────────────┘
//!          (only during VBlank)
//! ```
//!
//! - **Front Buffer**: Currently being displayed by the monitor
//! - **Back Buffer**: Where the GPU is rendering the next frame
//! - **VBlank**: The brief moment when the monitor finishes scanning one frame
//!   and moves the beam back to the top. Nothing is being read during this time.
//! - **VSync**: "Vertical Synchronization" - wait for VBlank before swapping buffers
//!
//! ```text
//! Timeline with VSync:
//!
//! Monitor:  [───Frame 1───] [───Frame 2───] [───Frame 3───]
//!                          ▲               ▲
//!                       VBlank          VBlank
//!                          │               │
//! GPU:      [Render A][WAIT][Render B][WAIT][Render C]
//!                       ▲               ▲
//!                 Swap here!      Swap here!
//!                 (safe)          (safe)
//! ```
//!
//! **The tradeoff**: Your application/GPU must **wait** for VBlank. If your
//! frame takes 17ms but VBlank arrives every 16.67ms (60Hz), you miss the
//! deadline and must wait an entire extra frame = visible stutter.
//!
//! ## What Happens In Our Code
//!
//! In [`WindowSurface`], we configure:
//!
//! ```ignore
//! present_mode: wgpu::PresentMode::AutoVsync,
//! ```
//!
//! This tells wgpu: "Wait for VBlank before presenting." The rendering flow:
//!
//! ```text
//! 1. surface.get_current_texture()  ← Get back buffer to draw on
//! 2. encoder.begin_render_pass()    ← Record GPU commands
//! 3. queue.submit(commands)         ← Send commands to GPU
//! 4. queue.present(frame)           ← Schedule present; no display callback
//! ```
//!
//! In FIFO-style modes, pacing is observed when acquiring a later swapchain
//! texture after the finite in-flight buffers fill. `Queue::present` itself is
//! only the portable scheduling boundary exposed by WGPU; it does not report
//! compositor acceptance, scan-out, or input-to-photon completion.
//!
//! ## What If You Don't Want To Wait?
//!
//! You can disable VSync:
//!
//! ```ignore
//! present_mode: wgpu::PresentMode::Immediate,  // No VSync
//! ```
//!
//! Now `present()` returns immediately. The GPU overwrites the buffer whenever
//! it's ready. **Result: tearing** (but lowest possible input latency).
//!
//! ## Present Modes Explained
//!
//! | Mode | Waits? | Tearing? | Latency | Use Case |
//! |------|--------|----------|---------|----------|
//! | `Immediate` | No | Yes | Lowest | Competitive gaming |
//! | `Fifo` | Yes | No | Higher | Standard VSync |
//! | `FifoRelaxed` | Usually | Sometimes* | Medium | Gaming |
//! | `Mailbox` | No | No | Low | Triple buffering |
//! | `AutoVsync` | Adaptive | No | Varies | General use (our choice) |
//! | `AutoNoVsync` | No | Yes | Lowest | When tearing is acceptable |
//!
//! *`FifoRelaxed`: If you miss the deadline, show immediately (one tear) rather
//! than waiting another full frame. A compromise between latency and tearing.
//!
//! ## Triple Buffering (Mailbox Mode)
//!
//! Instead of blocking when the back buffer is full, add a third buffer:
//!
//! ```text
//! ┌─────────────┐   ┌─────────────┐   ┌─────────────┐
//! │ Front Buffer│   │ Back Buffer │   │ Back Buffer │
//! │ (displayed) │   │     #1      │   │     #2      │
//! └─────────────┘   └─────────────┘   └─────────────┘
//!        ▲                                   │
//!        │         GPU renders to            │
//!        │         whichever is free         │
//!        └───────────────────────────────────┘
//!               Swap newest on VBlank
//! ```
//!
//! **Mailbox mode**: GPU renders as fast as possible into back buffers. On
//! VBlank, the *most recent* completed frame is displayed. Old frames discarded.
//!
//! - No tearing (swaps only on VBlank)
//! - No waiting (GPU always has a buffer to render to)
//! - Wastes GPU work (some frames never displayed)
//! - Uses more VRAM (3 buffers instead of 2)
//!
//! ## Modern Solution: Variable Refresh Rate (VRR)
//!
//! The fundamental problem is: **the monitor has a fixed refresh rate**.
//!
//! What if the monitor could sync to the GPU instead of vice versa?
//!
//! ```text
//! Traditional 60Hz fixed refresh:
//! Monitor:  [16.67ms][16.67ms][16.67ms][16.67ms]
//!            Fixed    Fixed    Fixed    Fixed
//!
//! Variable Refresh Rate (VRR):
//! Monitor:  [ 12ms ][ 18ms ][ 14ms ][ 16ms ][ 20ms ]
//!             GPU     GPU     GPU     GPU     GPU
//!            done    done    done    done    done
//! ```
//!
//! The monitor waits for the GPU to finish, then immediately refreshes.
//! No tearing, no waiting, no wasted frames.
//!
//! ### VRR Technologies
//!
//! - **NVIDIA G-Sync**: Proprietary, requires specific monitor hardware/chip
//! - **AMD FreeSync**: Open standard based on VESA Adaptive-Sync
//! - **VESA Adaptive-Sync**: Industry standard, built into DisplayPort 1.2a+
//! - **HDMI VRR**: Same concept for HDMI 2.1 connections
//!
//! ### How VRR Eliminates Stutter
//!
//! ```text
//! Without VRR (VSync ON):
//! GPU:     [Frame 18ms][WAIT 15ms][Frame 18ms][WAIT 15ms]
//! Monitor: [    16.67ms    ][    16.67ms    ][    16.67ms    ]
//! Result:  Stutter! Frame took 18ms, missed 16.67ms deadline, wait = 33ms total
//!
//! With VRR:
//! GPU:     [Frame 18ms][Frame 14ms][Frame 20ms]
//! Monitor: [  18ms   ][  14ms   ][  20ms   ]  ← Monitor adapts!
//! Result:  Smooth! Each frame displayed exactly when ready
//! ```
//!
//! ### VRR in wgpu/kui
//!
//! Currently wgpu doesn't have explicit VRR control via `PresentMode`. VRR
//! depends on:
//!
//! 1. **OS/Driver settings**: Enable FreeSync/G-Sync at the system level
//! 2. **Monitor support**: Must have VRR-capable display
//! 3. **Connection**: DisplayPort or HDMI 2.1 required
//!
//! When VRR is enabled system-wide, `Mailbox` and `Immediate` modes benefit
//! automatically. For a typical desktop app (not a game), `AutoVsync` is the
//! right choice - you're not pushing 200 FPS, you're redrawing on data
//! updates which is typically well under 60 Hz.
//!
//! ## Complete Rendering Pipeline
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────┐
//! │                     RENDERING PIPELINE                          │
//! │                                                                 │
//! │   CPU                     GPU                    Display        │
//! │  ┌──────┐              ┌──────────┐            ┌───────────┐   │
//! │  │ App  │──commands──► │ Render   │──present──►│Framebuffer│   │
//! │  │ Code │              │ to Back  │            │ (scanned) │   │
//! │  └──────┘              │ Buffer   │            └───────────┘   │
//! │                        └──────────┘                  │         │
//! │                                                      ▼         │
//! │                                                ┌───────────┐   │
//! │                                                │  Monitor  │   │
//! │                                                │   Panel   │   │
//! │                                                └───────────┘   │
//! │                                                                 │
//! │  Tearing  = GPU writes while monitor reads                     │
//! │  VSync    = Wait for VBlank to swap buffers (prevents tearing) │
//! │  Mailbox  = Triple buffer, discard old frames (no wait/tear)   │
//! │  VRR      = Monitor syncs to GPU, not vice versa (best)        │
//! └─────────────────────────────────────────────────────────────────┘
//! ```
//!
//! ## Summary: Choosing a Present Mode
//!
//! | Scenario | Recommended Mode | Why |
//! |----------|------------------|-----|
//! | Desktop app | `AutoVsync` | Low GPU usage, no tearing |
//! | General app | `Fifo` or `AutoVsync` | Consistent, no tearing |
//! | Game (quality) | `Mailbox` | Smooth, low latency |
//! | Game (competitive) | `Immediate` | Lowest latency, accept tearing |
//! | VRR display | `Mailbox` | Best of all worlds |

mod compositor;
mod context;
use kui_host::graphics::gpu_completion;
#[cfg(target_os = "macos")]
use kui_host::graphics::metal_layer;
mod surface;

pub use compositor::{CompositeCheck, Compositor};
#[cfg(target_os = "macos")]
pub(crate) use metal_layer::set_window_background;
// The A5 oracle computes a frame's damage the way the compositor does.
#[cfg(feature = "incremental-oracle")]
pub(crate) use compositor::update_damage_for_frame;
pub use context::{GpuErrorCount, GraphicsContext, install_gpu_error_handlers};
#[cfg(test)]
pub(crate) use gpu_completion::FrameGpuCost;
pub use gpu_completion::GpuCostSample;
#[cfg(feature = "metrics")]
pub(crate) use gpu_completion::{GpuCompletions, IN_FLIGHT as GPU_IN_FLIGHT};
pub(crate) use surface::CLEAR_STYLE_COLOR;
pub(crate) use surface::DrawablePresented;
pub use surface::{
    RenderStageStamps, RetainedRenderScratch, SurfaceFrameOutcome, SurfaceFrameStatus,
    WindowSurface,
};

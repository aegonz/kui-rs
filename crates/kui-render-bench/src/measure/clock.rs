//! The GPU clock state, reported, not controlled.
//!
//! macOS offers no public control of GPU clocks *(inferred: none exists in
//! Metal's or IOKit's public headers that wgpu uses)*, and the same frame
//! has measured 2.3 to 3.6 times slower paced than back to back on this
//! hardware. So every scene runs paced and back to back, and a fixed probe
//! (a 256 x 256 copy, drawn as one timed pass) is timed after each run's
//! warm-up and after its last frame.
//!
//! - **The probe ratio:** the probe right after a run against the session's
//!   fastest probe. Above [`LOW_RATIO`], the run left the GPU slow.
//! - **The run ratio:** a paced run's p50 against the same scene's
//!   back-to-back p50. Above [`LOW_RATIO`], the paced run was slow.
//!
//! A label holds only if the run's probe before and its probe after agree:
//! both read, on the same side of [`LOW_RATIO`] against the session's
//! fastest probe, and within [`LOW_RATIO`] of each other. Otherwise the
//! state changed during the run, or one reading is unusual, and the run is
//! `unknown`; every bar check refuses an `unknown` run, since one odd probe
//! reading must not be enough to label a run. Nor may it label the others:
//! the session's fastest probe and its contrast are read from runs whose
//! own probes agree ([`probes_agree`]) only, and a paced run is read
//! against its back-to-back run only when that run is valid with agreeing
//! probes. With agreeing probes, a back-to-back run is labelled by its probe
//! (a light scene back to back may not clock the GPU up), and a paced run is
//! `low` or `high` when both ratios agree and `mixed` when they disagree.
//! When the back-to-back run itself was slow, the run ratio cannot tell,
//! and the probe decides. A session whose probes never differ by more than
//! [`LOW_RATIO`] saw only one clock state, and cannot say which: all its
//! runs with agreeing probes are `inconclusive` ([`session_reference`]).

use super::stats::median;
use super::timing::{PassTimer, Placement, TimerError};

/// The probe's square size in pixels.
pub const PROBE_SIZE: u32 = 256;
/// Probe passes per reading, each waited for; the reading is their median.
pub const PROBE_ITERATIONS: usize = 16;
/// A ratio above this reads as the slow clock *(estimate: the paced to
/// back-to-back ratios measured on this hardware were 2.3 and 3.6)*.
pub const LOW_RATIO: f64 = 1.5;

const PROBE_WGSL: &str = "
@group(0) @binding(0) var src: texture_2d<f32>;
@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}
@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(src, vec2<i32>(pos.xy), 0);
}
";

/// A run's clock state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockLabel {
    /// The fast clock.
    High,
    /// The slow clock.
    Low,
    /// The probe and the run ratio disagree.
    Mixed,
    /// No back-to-back run for a paced one, or a session that saw one
    /// clock state.
    Inconclusive,
    /// The probes before and after the run disagree, or one is missing:
    /// the label cannot hold, and the bar checks refuse the run.
    Unknown,
}

impl ClockLabel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Low => "low",
            Self::Mixed => "mixed",
            Self::Inconclusive => "inconclusive",
            Self::Unknown => "unknown",
        }
    }
}

/// What a run's label is read from.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClockInputs {
    /// Whether this is the back-to-back run.
    pub back_to_back: bool,
    /// The run's GPU frame p50.
    pub p50: Option<f64>,
    /// The same scene's back-to-back GPU frame p50.
    pub back_to_back_p50: Option<f64>,
    /// The probe after the same scene's back-to-back run.
    pub back_to_back_probe_us: Option<f64>,
    pub probe_before_us: Option<f64>,
    pub probe_after_us: Option<f64>,
    /// The fastest probe reading of the session.
    pub probe_ref_us: Option<f64>,
}

/// The session's probe reference and whether the session has contrast.
///
/// The reference is the fastest positive reading. Contrast means some
/// reading is more than [`LOW_RATIO`] slower than it; without contrast every
/// run of the session is `inconclusive`.
pub fn session_reference(probes: impl IntoIterator<Item = f64>) -> (Option<f64>, bool) {
    let (mut fast, mut slow) = (None::<f64>, None::<f64>);
    for p in probes.into_iter().filter(|p| *p > 0.0) {
        fast = Some(fast.map_or(p, |f| f.min(p)));
        slow = Some(slow.map_or(p, |s| s.max(p)));
    }
    let contrast = fast.zip(slow).is_some_and(|(f, s)| s / f > LOW_RATIO);
    (fast, contrast)
}

/// Whether a run's probes before and after are both read and within
/// [`LOW_RATIO`] of each other.
///
/// It is the first half of the rule a label needs, and what a run needs
/// for its readings to set the session's reference.
pub fn probes_agree(before: Option<f64>, after: Option<f64>) -> bool {
    match (before.filter(|v| *v > 0.0), after.filter(|v| *v > 0.0)) {
        (Some(before), Some(after)) => before.max(after) / before.min(after) <= LOW_RATIO,
        _ => false,
    }
}

/// Whether a run's probes agree and sit on the same side of
/// [`LOW_RATIO`] against the session's `reference`.
///
/// It is the whole rule a label needs, and what a run needs to give the
/// session contrast or to calibrate a paced run.
pub fn probes_settled(before: Option<f64>, after: Option<f64>, reference: Option<f64>) -> bool {
    let Some(reference) = reference.filter(|v| *v > 0.0) else {
        return probes_agree(before, after);
    };
    let slow = |probe: Option<f64>| probe.is_some_and(|p| p / reference > LOW_RATIO);
    probes_agree(before, after) && slow(before) == slow(after)
}

/// Label a run (see the module docs).
pub fn label(i: ClockInputs) -> ClockLabel {
    let positive = |v: Option<f64>| v.filter(|v| *v > 0.0);
    let (Some(before), Some(after)) = (positive(i.probe_before_us), positive(i.probe_after_us))
    else {
        return ClockLabel::Unknown;
    };
    if !probes_agree(Some(before), Some(after)) {
        return ClockLabel::Unknown;
    }
    let Some(reference) = positive(i.probe_ref_us) else {
        return ClockLabel::Inconclusive;
    };
    let slow = |probe: f64| probe / reference > LOW_RATIO;
    if slow(before) != slow(after) {
        return ClockLabel::Unknown;
    }
    let probe_label = if slow(after) {
        ClockLabel::Low
    } else {
        ClockLabel::High
    };
    if i.back_to_back {
        return probe_label;
    }
    if positive(i.back_to_back_probe_us).is_some_and(slow) {
        return probe_label;
    }
    let (Some(p50), Some(b2b)) = (positive(i.p50), positive(i.back_to_back_p50)) else {
        return ClockLabel::Inconclusive;
    };
    let run_label = if p50 / b2b > LOW_RATIO {
        ClockLabel::Low
    } else {
        ClockLabel::High
    };
    if run_label == probe_label {
        run_label
    } else {
        ClockLabel::Mixed
    }
}

/// The fixed probe: one timed pass copying a 256 x 256 texture by a draw.
pub struct Probe {
    pipeline: wgpu::RenderPipeline,
    bind: wgpu::BindGroup,
    target: wgpu::TextureView,
    timer: PassTimer,
}

impl Probe {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Result<Self, TimerError> {
        let timer = PassTimer::new(device, queue, 1, 1, Placement::AfterCompletion)?;
        let texture = |label: &'static str, usage: wgpu::TextureUsages| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: PROBE_SIZE,
                    height: PROBE_SIZE,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
        };
        let source = texture(
            "kui-render-bench probe source",
            wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let target = texture(
            "kui-render-bench probe target",
            wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kui-render-bench probe"),
            source: wgpu::ShaderSource::Wgsl(PROBE_WGSL.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kui-render-bench probe"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
            }),
            multiview_mask: None,
            cache: None,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kui-render-bench probe"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(
                    &source.create_view(&wgpu::TextureViewDescriptor::default()),
                ),
            }],
        });
        Ok(Self {
            pipeline,
            bind,
            target: target.create_view(&wgpu::TextureViewDescriptor::default()),
            timer,
        })
    }

    /// The median GPU time in microseconds of [`PROBE_ITERATIONS`] probe
    /// passes, each waited for; `None` if none read.
    pub fn measure(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) -> Option<f64> {
        let mut readings = [0.0_f64; PROBE_ITERATIONS];
        let mut n = 0;
        for frame in 0..PROBE_ITERATIONS as u64 {
            if !self.timer.begin(frame) {
                self.timer.finish(device, queue, None, &mut |_, _| {});
                let _ = self.timer.begin(frame);
            }
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kui-render-bench probe"),
            });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("kui-render-bench probe"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.target,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: self.timer.writes(0),
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.bind, &[]);
                pass.draw(0..3, 0..1);
            }
            let index = queue
                .submit(std::iter::once(encoder.finish()))
                .expect("the clock probe is submitted (wgpu submits nothing on a lost device)");
            self.timer.submitted(index);
            self.timer.finish(device, queue, None, &mut |_, times| {
                if let Some(ns) = times.frame_ns {
                    readings[n] = ns / 1e3;
                    n += 1;
                }
            });
        }
        median(&mut readings[..n])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_needs_contrast_to_label() {
        // Slow readings only: no fast state seen.
        assert_eq!(session_reference([24.0, 24.2, 23.9]), (Some(23.9), false));
        assert_eq!(session_reference([8.1, 24.0, 0.0]), (Some(8.1), true));
        assert_eq!(session_reference([]), (None, false));
        assert_eq!(session_reference([0.0, -1.0]), (None, false));
    }

    #[test]
    fn labels_follow_the_probe_and_the_run_ratio() {
        let paced = ClockInputs {
            back_to_back: false,
            p50: Some(1.6),
            back_to_back_p50: Some(0.45),
            back_to_back_probe_us: Some(8.0),
            probe_before_us: Some(30.0),
            probe_after_us: Some(32.0),
            probe_ref_us: Some(8.0),
        };
        assert_eq!(label(paced), ClockLabel::Low);
        // Fast probe and a paced p50 near back to back: high.
        let fast = ClockInputs {
            p50: Some(0.46),
            probe_before_us: Some(8.5),
            probe_after_us: Some(9.0),
            ..paced
        };
        assert_eq!(label(fast), ClockLabel::High);
        // The ratios disagree.
        assert_eq!(
            label(ClockInputs {
                p50: Some(0.46),
                ..paced
            }),
            ClockLabel::Mixed
        );
        // The state changed during the run: the probes disagree.
        assert_eq!(
            label(ClockInputs {
                probe_before_us: Some(8.0),
                ..paced
            }),
            ClockLabel::Unknown
        );
        // A slow back-to-back run cannot calibrate: the probe decides.
        assert_eq!(
            label(ClockInputs {
                p50: Some(0.46),
                back_to_back_probe_us: Some(30.0),
                ..paced
            }),
            ClockLabel::Low
        );
        // Back to back: the probe, once before and after agree.
        let b2b = ClockInputs {
            back_to_back: true,
            probe_before_us: Some(8.4),
            probe_after_us: Some(8.2),
            ..paced
        };
        assert_eq!(label(b2b), ClockLabel::High);
        assert_eq!(
            label(ClockInputs {
                back_to_back_p50: None,
                back_to_back_probe_us: None,
                ..paced
            }),
            ClockLabel::Inconclusive
        );
        assert_eq!(
            label(ClockInputs {
                probe_ref_us: None,
                ..b2b
            }),
            ClockLabel::Inconclusive
        );
    }

    /// One planted reading that disagrees with the other probe of its
    /// run makes the run `unknown`, back to back and paced, slow or fast;
    /// so does a missing one. Without the rule the back-to-back run read
    /// its one probe after and was labelled by it.
    #[test]
    fn a_disagreeing_or_missing_probe_makes_the_run_unknown() {
        let b2b = ClockInputs {
            back_to_back: true,
            p50: Some(0.45),
            back_to_back_p50: Some(0.45),
            back_to_back_probe_us: Some(8.1),
            probe_before_us: Some(8.0),
            probe_after_us: Some(8.1),
            probe_ref_us: Some(8.0),
        };
        assert_eq!(label(b2b), ClockLabel::High);
        for (before, after) in [(30.0, 8.1), (8.0, 30.0), (8.0, 12.5), (13.0, 30.0)] {
            for back_to_back in [true, false] {
                let planted = ClockInputs {
                    back_to_back,
                    probe_before_us: Some(before),
                    probe_after_us: Some(after),
                    ..b2b
                };
                assert_eq!(label(planted), ClockLabel::Unknown, "{planted:?}");
            }
        }
        for (before, after) in [(None, Some(8.1)), (Some(8.0), None), (Some(0.0), Some(8.1))] {
            let missing = ClockInputs {
                probe_before_us: before,
                probe_after_us: after,
                ..b2b
            };
            assert_eq!(label(missing), ClockLabel::Unknown, "{missing:?}");
        }
        // Agreeing slow probes hold: `low`.
        let slow = ClockInputs {
            probe_before_us: Some(24.0),
            probe_after_us: Some(25.0),
            ..b2b
        };
        assert_eq!(label(slow), ClockLabel::Low);
    }
}

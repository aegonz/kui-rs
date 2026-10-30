//! The per-device pipeline set.
//!
//! A [`PipelineSet`] owns every render pipeline on one device: one per
//! [`PipelineDesc`] (kind, variant, target format), each built once, from
//! shader modules built once per device, against layouts built once per
//! device. Renderers clone what they draw with out of the set (a wgpu handle
//! clone is an `Arc` clone), so their draw path is unchanged. ADR-047 rule 5
//! asks for no compile on a frame path; the set is where builds happen
//! instead, off it.
//!
//! [`PipelineKind`] is open (`#[non_exhaustive]`): a new kind, such as a
//! per-kind instance pipeline (`docs/v2/core-v2/design.md` §4), joins the
//! set without a change to its API.

use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use rustc_hash::FxHashMap;
use wgpu::{Device, RenderPipeline, ShaderModule, TextureFormat};

use super::init::{self, layouts::SharedLayouts};
use super::pipeline_variant::PipelineVariant;
use crate::render::{ShaderFlavor, ShaderId, ShaderRegistry};

/// What a render pipeline draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PipelineKind {
    /// Tessellated geometry, glyphs and images (the unified pipeline).
    Unified,
    /// Analytic rounded rectangles.
    RoundedRect,
    /// Anti-aliased lines.
    LineAA,
    /// Anti-aliased paths.
    PathAA,
    /// Static graphics and promoted-boundary snapshots, as textured quads.
    StaticGraphic,
    /// The Gaussian blur pass into a scratch texture.
    Blur,
    /// The blurred scratch composited back over the frame.
    BlurComposite,
    /// A registered user shader.
    User(ShaderId),
}

/// One render pipeline: what it draws, its blend and depth variant, and the
/// format it renders to. Equal descriptors are one pipeline in a set.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PipelineDesc {
    kind: PipelineKind,
    variant: PipelineVariant,
    format: TextureFormat,
}

/// The engine's pipelines per format, variant-major so the translucent ones,
/// which every frame draws, are queued first: five geometry kinds in three
/// variants, the blur pass in one and its composite in two (18, computed).
const ENGINE: [(PipelineKind, PipelineVariant); 18] = [
    (PipelineKind::Unified, PipelineVariant::Translucent),
    (PipelineKind::RoundedRect, PipelineVariant::Translucent),
    (PipelineKind::LineAA, PipelineVariant::Translucent),
    (PipelineKind::PathAA, PipelineVariant::Translucent),
    (PipelineKind::StaticGraphic, PipelineVariant::Translucent),
    (PipelineKind::Blur, PipelineVariant::Translucent),
    (PipelineKind::BlurComposite, PipelineVariant::Translucent),
    (PipelineKind::Unified, PipelineVariant::Opaque),
    (PipelineKind::RoundedRect, PipelineVariant::Opaque),
    (PipelineKind::LineAA, PipelineVariant::Opaque),
    (PipelineKind::PathAA, PipelineVariant::Opaque),
    (PipelineKind::StaticGraphic, PipelineVariant::Opaque),
    (PipelineKind::Unified, PipelineVariant::DepthNoop),
    (PipelineKind::RoundedRect, PipelineVariant::DepthNoop),
    (PipelineKind::LineAA, PipelineVariant::DepthNoop),
    (PipelineKind::PathAA, PipelineVariant::DepthNoop),
    (PipelineKind::StaticGraphic, PipelineVariant::DepthNoop),
    (PipelineKind::BlurComposite, PipelineVariant::DepthNoop),
];

impl PipelineDesc {
    /// The pipeline of `kind` in `variant` for `format`, or `None` when the
    /// engine has no such pipeline: the blur pass has only `Translucent`
    /// (it declares no depth state), and the blur composite and user shaders
    /// have no `Opaque` variant.
    #[must_use]
    pub fn new(
        kind: PipelineKind,
        variant: PipelineVariant,
        format: TextureFormat,
    ) -> Option<Self> {
        let exists = match kind {
            PipelineKind::Blur => variant == PipelineVariant::Translucent,
            PipelineKind::BlurComposite | PipelineKind::User(_) => {
                variant != PipelineVariant::Opaque
            }
            PipelineKind::Unified
            | PipelineKind::RoundedRect
            | PipelineKind::LineAA
            | PipelineKind::PathAA
            | PipelineKind::StaticGraphic => true,
        };
        exists.then_some(Self {
            kind,
            variant,
            format,
        })
    }

    /// A user shader's pipeline for `format`. A paint shader depth-tests
    /// like translucent geometry; an effect composite carries a placeholder
    /// depth and does not (audit E3).
    #[must_use]
    pub const fn user(shader: ShaderId, flavor: ShaderFlavor, format: TextureFormat) -> Self {
        Self {
            kind: PipelineKind::User(shader),
            variant: init::depth_variant_for_flavor(flavor),
            format,
        }
    }

    /// The engine's 18 pipelines for `format` (computed), translucent first.
    pub fn engine(format: TextureFormat) -> impl Iterator<Item = Self> {
        ENGINE.into_iter().map(move |(kind, variant)| Self {
            kind,
            variant,
            format,
        })
    }

    /// What the pipeline draws.
    #[must_use]
    pub const fn kind(self) -> PipelineKind {
        self.kind
    }

    /// Its blend and depth variant.
    #[must_use]
    pub const fn variant(self) -> PipelineVariant {
        self.variant
    }

    /// The texture format it renders to.
    #[must_use]
    pub const fn format(self) -> TextureFormat {
        self.format
    }
}

/// The six engine shader modules. The blur pass and its composite share one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EngineModule {
    Unified,
    RoundedRect,
    LineAA,
    PathAA,
    StaticGraphic,
    Blur,
}

impl EngineModule {
    pub(super) const COUNT: usize = 6;

    /// The engine module `kind` is built from; `None` for a user shader.
    pub(super) const fn of(kind: PipelineKind) -> Option<Self> {
        match kind {
            PipelineKind::Unified => Some(Self::Unified),
            PipelineKind::RoundedRect => Some(Self::RoundedRect),
            PipelineKind::LineAA => Some(Self::LineAA),
            PipelineKind::PathAA => Some(Self::PathAA),
            PipelineKind::StaticGraphic => Some(Self::StaticGraphic),
            PipelineKind::Blur | PipelineKind::BlurComposite => Some(Self::Blur),
            PipelineKind::User(_) => None,
        }
    }
}

/// Every render pipeline on one device, each built once per
/// [`PipelineDesc`].
///
/// [`Self::wait`] returns a descriptor's pipeline: it builds it on the
/// calling thread if no thread has started it, and otherwise blocks until
/// the thread that did has finished, so a second caller never builds it
/// again. Never call it on a frame path.
pub struct PipelineSet {
    shared: Arc<Shared>,
}

/// What the set's callers share.
struct Shared {
    device: Arc<Device>,
    registry: Arc<ShaderRegistry>,
    layouts: SharedLayouts,
    engine_modules: [OnceLock<ShaderModule>; EngineModule::COUNT],
    /// One per registered shader, indexed by `ShaderId::raw()`.
    user_modules: Box<[OnceLock<ShaderModule>]>,
    /// One slot per descriptor asked for. The lock is held only to find or
    /// insert a slot, never across a build.
    slots: Mutex<FxHashMap<PipelineDesc, Arc<Slot>>>,
}

/// One descriptor's pipeline, built at most once.
#[derive(Default)]
struct Slot {
    pipeline: OnceLock<RenderPipeline>,
}

impl PipelineSet {
    /// A set for `device` whose user shaders are `registry`'s. Builds the
    /// device's layouts now; they compile nothing.
    #[must_use]
    pub fn new(device: Arc<Device>, registry: Arc<ShaderRegistry>) -> Arc<Self> {
        let layouts = SharedLayouts::new(&device);
        let user_modules = registry.ids().map(|_| OnceLock::new()).collect();
        Arc::new(Self {
            shared: Arc::new(Shared {
                device,
                registry,
                layouts,
                engine_modules: std::array::from_fn(|_| OnceLock::new()),
                user_modules,
                slots: Mutex::default(),
            }),
        })
    }

    /// The device the set builds on.
    #[must_use]
    pub fn device(&self) -> &Arc<Device> {
        &self.shared.device
    }

    /// The user shaders the set builds.
    #[must_use]
    pub fn registry(&self) -> &Arc<ShaderRegistry> {
        &self.shared.registry
    }

    /// The device's shared layouts.
    pub(crate) fn layouts(&self) -> &SharedLayouts {
        &self.shared.layouts
    }

    /// The pipeline `desc` names: built on this thread if no thread has
    /// started it, otherwise this thread blocks until it is built. Never
    /// call it on a frame path.
    ///
    /// # Panics
    ///
    /// If `desc` names a user shader this set's registry did not issue.
    pub fn wait(&self, desc: PipelineDesc) -> RenderPipeline {
        self.shared.check(desc);
        self.shared.build(desc)
    }
}

impl fmt::Debug for PipelineSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PipelineSet")
            .field("user_shaders", &self.shared.registry.len())
            .finish_non_exhaustive()
    }
}

impl Shared {
    fn check(&self, desc: PipelineDesc) {
        if let PipelineKind::User(shader) = desc.kind {
            assert!(
                (shader.raw() as usize) < self.registry.len(),
                "{shader:?} was not issued by this pipeline set's shader registry"
            );
        }
    }

    fn slot(&self, desc: PipelineDesc) -> Arc<Slot> {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(slots.entry(desc).or_default())
    }

    fn module(&self, kind: PipelineKind) -> &ShaderModule {
        match (EngineModule::of(kind), kind) {
            (Some(engine), _) => self.engine_modules[engine as usize]
                .get_or_init(|| init::build_engine_module(&self.device, engine)),
            (None, PipelineKind::User(shader)) => self.user_modules[shader.raw() as usize]
                .get_or_init(|| {
                    init::build_user_module(&self.device, self.registry.lookup(shader))
                }),
            (None, _) => unreachable!("every kind but a user shader has an engine module"),
        }
    }

    /// Build `desc` unless it is built or being built; return it.
    fn build(&self, desc: PipelineDesc) -> RenderPipeline {
        let slot = self.slot(desc);
        slot.pipeline
            .get_or_init(|| {
                init::build_pipeline(
                    &self.device,
                    &self.layouts,
                    &self.registry,
                    self.module(desc.kind),
                    desc,
                )
            })
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Arc;

    use wgpu::TextureFormat;

    use super::*;
    use crate::metrics::counters::PipelineCompiles;
    use crate::render::gpu::unified::test_gpu_fixture::TestGpuFixture;
    use crate::render::{ShaderSchema, ShaderSource, UniformField, UniformKind};

    const PAINT_SHADER: &str = "\
@group(1) @binding(0) var<uniform> user: UserUniforms;

@fragment
fn fs_paint(in: VertexOutput) -> @location(0) vec4<f32> {
    return user.color;
}
";

    /// A registry with one paint shader that reads a `color` uniform.
    fn registry_with_one_paint_shader() -> (ShaderRegistry, ShaderId) {
        let mut registry = ShaderRegistry::new();
        let id = registry.register(
            "pw2_solid_color",
            ShaderSource::Wgsl(PAINT_SHADER),
            ShaderSchema::paint().with(UniformField::new("color", UniformKind::Vec4)),
        );
        (registry, id)
    }

    #[test]
    fn the_engine_has_eighteen_distinct_descriptors_per_format() {
        let descriptors: Vec<PipelineDesc> =
            PipelineDesc::engine(TextureFormat::Bgra8UnormSrgb).collect();
        // Computed: five geometry kinds in three variants, the blur pass in
        // one, the blur composite in two.
        assert_eq!(descriptors.len(), 18);
        assert_eq!(descriptors.iter().collect::<HashSet<_>>().len(), 18);
        for desc in &descriptors {
            assert_eq!(desc.format(), TextureFormat::Bgra8UnormSrgb);
            assert_eq!(
                PipelineDesc::new(desc.kind(), desc.variant(), desc.format()),
                Some(*desc),
                "{desc:?} is a descriptor the engine builds"
            );
        }
        // Variant-major: the seven translucent pipelines come first.
        assert!(
            descriptors[..7]
                .iter()
                .all(|desc| desc.variant() == PipelineVariant::Translucent)
        );
    }

    #[test]
    fn descriptors_the_engine_does_not_build_are_rejected() {
        let format = TextureFormat::Rgba8UnormSrgb;
        let (_, shader) = registry_with_one_paint_shader();
        for (kind, variant) in [
            (PipelineKind::Blur, PipelineVariant::Opaque),
            (PipelineKind::Blur, PipelineVariant::DepthNoop),
            (PipelineKind::BlurComposite, PipelineVariant::Opaque),
            (PipelineKind::User(shader), PipelineVariant::Opaque),
        ] {
            assert_eq!(
                PipelineDesc::new(kind, variant, format),
                None,
                "{kind:?} {variant:?}"
            );
        }
    }

    /// Audit E3: paint shaders depth-test like translucent geometry; effect
    /// composites carry a placeholder depth and must not.
    #[test]
    fn a_user_descriptor_takes_its_flavors_variant() {
        let (_, shader) = registry_with_one_paint_shader();
        let format = TextureFormat::Rgba8UnormSrgb;
        assert_eq!(
            PipelineDesc::user(shader, ShaderFlavor::Paint, format).variant(),
            PipelineVariant::Translucent
        );
        assert_eq!(
            PipelineDesc::user(shader, ShaderFlavor::Effect, format).variant(),
            PipelineVariant::DepthNoop
        );
    }

    #[test]
    fn the_engine_kinds_share_six_modules() {
        let modules: HashSet<_> = PipelineDesc::engine(TextureFormat::Rgba8UnormSrgb)
            .map(|desc| EngineModule::of(desc.kind()).map(|module| module as usize))
            .collect();
        assert_eq!(modules.len(), EngineModule::COUNT);
        assert!(modules.iter().all(Option::is_some));
    }

    /// A descriptor is built once per set: a module and a pipeline the first
    /// time, nothing after.
    #[test]
    fn waiting_twice_builds_a_pipeline_once() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let set = PipelineSet::new(Arc::clone(&fixture.device), Arc::new(ShaderRegistry::new()));
        let desc = PipelineDesc::new(
            PipelineKind::RoundedRect,
            PipelineVariant::Translucent,
            TextureFormat::Rgba8UnormSrgb,
        )
        .expect("an engine descriptor");
        let before = PipelineCompiles::this_thread();
        let first = set.wait(desc);
        let after_first = PipelineCompiles::this_thread();
        let second = set.wait(desc);
        let after_second = PipelineCompiles::this_thread();
        assert_eq!(after_first.since(before).total(), 2);
        assert_eq!(after_second.since(after_first).total(), 0);
        assert_eq!(first, second, "the set hands out the one pipeline it built");
    }

    /// Modules are per device; a second format compiles only its 18
    /// pipelines (computed).
    #[test]
    fn a_second_format_reuses_the_engine_modules() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let set = PipelineSet::new(Arc::clone(&fixture.device), Arc::new(ShaderRegistry::new()));
        let before = PipelineCompiles::this_thread();
        for desc in PipelineDesc::engine(TextureFormat::Rgba8UnormSrgb) {
            set.wait(desc);
        }
        let first_format = PipelineCompiles::this_thread();
        for desc in PipelineDesc::engine(TextureFormat::Bgra8UnormSrgb) {
            set.wait(desc);
        }
        let second_format = PipelineCompiles::this_thread();
        assert_eq!(first_format.since(before).worker, 24);
        assert_eq!(second_format.since(first_format).worker, 18);
    }

    #[test]
    fn a_user_shader_builds_against_the_registry_it_came_from() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let (registry, shader) = registry_with_one_paint_shader();
        let set = PipelineSet::new(Arc::clone(&fixture.device), Arc::new(registry));
        let before = PipelineCompiles::this_thread();
        set.wait(PipelineDesc::user(
            shader,
            ShaderFlavor::Paint,
            TextureFormat::Rgba8UnormSrgb,
        ));
        assert_eq!(PipelineCompiles::this_thread().since(before).total(), 2);
    }
}

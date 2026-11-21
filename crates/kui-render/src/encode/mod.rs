//! The encode: draw-order layers, the order lists and the passes that
//! draw them.
//!
//! A frame's encode is three steps.
//! - **Prepare** ([`Encoder::prepare`]): the store's painter list is
//!   brought up to date, the layers (`layers`) are updated for what changed,
//!   and the draw lists (`lists`) are built again only when the painter
//!   list's structure, a run's records or a layer changed. Theme, scroll
//!   and tick frames build nothing.
//! - **The order ring** ([`Encoder::ring_write`]): rebuilt lists go to one
//!   of three regions of the ring slab, each tagged with the last
//!   submission that reads it. The region is one no running submission
//!   reads, written in place; when the GPU is behind on all of them, the
//!   oldest, staged. Unchanged lists keep their region.
//! - **Record** ([`Encoder::record`]): the first pass clears the retained
//!   target; each effect barrier ends the pass and starts one that loads
//!   it. Each draw is one instanced 4-vertex strip, `vs_ordered` over its
//!   span of the ring or `vs_direct` over a direct unit's records.
//!
//! Lists that pass a ring region grow the ring (a transition frame,
//! counted `ring_grows`: the GPU is waited for and the slab replaced) to
//! the next power of two that holds them, or to the most the device binds
//! when that is less. Past the most the device binds,
//! they fall back to direct draws run by run (counted `order_overflows`).

mod layers;
mod lists;
mod timer;

pub(crate) use timer::GpuTimer;

use layers::{LayerInput, LayerReport, Layering};
use lists::{Item, Lists};

use crate::gpu::Pass;
use crate::kinds::Kinds;
use crate::store::{BARRIER, PRun, Rows, Store};
use crate::upload::Fence;

/// The fewest records a direct unit holds by default: a segment's run of
/// one kind and layer at least this long draws with `vs_direct` at its
/// block instead of through the order list.
pub const DIRECT_MIN: u32 = 4096;

/// Regions of the order ring.
pub(crate) const RING_REGIONS: usize = 3;

/// Instances a ring region holds when the window is made (3 MB for the
/// three), enough for a scene of about 250,000 ordered instances without a
/// grow; it grows when a frame's lists need more.
pub(crate) const RING_START: u32 = 1 << 18;

/// Cumulative encode counters.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct EncodeStats {
    /// Draw-list builds: the painter list's structure, a run's records or a
    /// layer changed.
    pub list_builds: u64,
    /// Footprints computed, of runs and of container groups.
    pub footprint_writes: u64,
    /// Layer offsets computed, of runs and of container groups.
    pub layer_writes: u64,
    /// Bytes written to the order ring.
    pub order_bytes: u64,
    /// Order-list writes staged because the GPU was still reading every
    /// other ring region.
    pub order_staged: u64,
    /// Order-ring growths: a build's lists passed a ring region, so the
    /// ring was replaced by a larger one (a transition frame).
    pub ring_grows: u64,
    /// List builds whose order lists passed the largest ring region the
    /// device binds: those frames draw run by run, merging runs whose
    /// records follow each other.
    pub order_overflows: u64,
    /// Effect barriers encoded: each ends a pass and loads the target in
    /// the next.
    pub effect_barriers: u64,
}

/// How a window encodes its draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EncodeMode {
    /// Layered order lists: the product.
    #[default]
    Layered,
    /// One `vs_direct` draw per run in painter's order: the reference
    /// renderer, for tests and the bench only.
    PerRun,
}

/// The ring's regions and which one the current lists are in.
#[derive(Debug)]
struct OrderRing {
    region_instances: u32,
    /// The most instances a region may grow to.
    most: u32,
    /// The region size a build asked for: the window grows the ring to it.
    wanted: Option<u32>,
    /// Per region: the last submission that reads it (0: none).
    tags: [u64; RING_REGIONS],
    current: usize,
}

/// Where the frame's order list goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RingWrite {
    /// The byte offset in the ring slab.
    pub(crate) offset: u64,
    /// No running submission reads the region: write it in place.
    pub(crate) fresh: bool,
}

/// What [`Encoder::prepare`] did this frame.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Prepared {
    pub(crate) layers: LayerReport,
    /// The lists were built again.
    pub(crate) rebuilt: bool,
}

/// What [`Encoder::record`] encoded.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Recorded {
    pub(crate) draws: u32,
    pub(crate) instances: u32,
    pub(crate) barriers: u32,
}

/// A window's encode state: its layers, lists and order ring.
#[derive(Debug)]
pub(crate) struct Encoder {
    layering: Layering,
    lists: Lists,
    ring: OrderRing,
    direct_min: u32,
    max_rows: usize,
    /// The lists must be built again: the first frame, or a mode switch.
    stale: bool,
    mode: EncodeMode,
    /// The frame's order list, padded to 16 bytes when shorter.
    pad: [u32; 4],
    pub(crate) stats: EncodeStats,
}

impl Encoder {
    /// An encoder for a ring of `region_instances` per region (it grows up
    /// to `most`), direct units of at least [`DIRECT_MIN`] records and
    /// `max_rows` rows.
    pub(crate) fn new(region_instances: u32, most: u32, max_rows: u32) -> Self {
        let mut lists = Lists::default();
        lists.reserve(region_instances);
        Self {
            layering: Layering::default(),
            lists,
            ring: OrderRing {
                region_instances,
                most: most.max(region_instances),
                wanted: None,
                tags: [0; RING_REGIONS],
                current: 0,
            },
            direct_min: DIRECT_MIN,
            max_rows: max_rows as usize,
            stale: true,
            mode: EncodeMode::Layered,
            pad: [0; 4],
            stats: EncodeStats::default(),
        }
    }

    /// The ring slab's size in bytes.
    pub(crate) fn ring_bytes(region_instances: u32) -> u64 {
        RING_REGIONS as u64 * u64::from(region_instances.max(4)) * 4
    }

    /// The fewest records a direct unit holds; the next frame builds its
    /// lists again.
    #[cfg(feature = "testing")]
    pub(crate) fn set_direct_min(&mut self, direct_min: u32) {
        self.direct_min = direct_min.max(1);
        self.stale = true;
    }

    /// The most instances a ring region may grow to (at least its size
    /// now), in place of the device's binding limit; the next frame builds
    /// its lists again.
    #[cfg(feature = "testing")]
    pub(crate) fn set_ring_most(&mut self, most: u32) {
        self.ring.most = most.max(self.ring.region_instances);
        self.stale = true;
    }

    /// The region size the last build asked the ring to grow to.
    pub(crate) fn take_ring_growth(&mut self) -> Option<u32> {
        self.ring.wanted.take()
    }

    /// The ring slab now holds regions of `region_instances`, none read by
    /// a running submission: build the lists again into it.
    pub(crate) fn ring_grown(&mut self, region_instances: u32, painter: &[PRun]) {
        self.ring.region_instances = region_instances;
        self.ring.tags = [0; RING_REGIONS];
        self.ring.current = 0;
        self.lists.reserve(region_instances);
        self.stats.ring_grows += 1;
        self.build(painter, false);
    }

    /// Build the lists into the current ring regions. One that passes a
    /// region asks the ring to grow (`may_grow`) when it can, and draws run
    /// by run for now.
    fn build(&mut self, painter: &[PRun], may_grow: bool) {
        let built = self.lists.build(
            painter,
            &self.layering.layer,
            &self.layering.max_layer,
            self.direct_min,
            self.ring.region_instances,
        );
        if let Err(needed) = built {
            let most = u64::from(self.ring.most);
            if may_grow && needed <= most {
                // The next power of two, or the most a region may hold
                // when that is less and still holds the lists.
                let region = needed.next_power_of_two().min(most);
                self.ring.wanted = Some(u32::try_from(region).unwrap_or(self.ring.most));
            } else {
                self.stats.order_overflows += 1;
            }
            self.lists.per_run(painter, true);
        }
    }

    /// Switch how the window encodes; the next frame builds its lists
    /// again. Whether the mode changed: the layering then starts over, and
    /// the caller marks the store's runs stale (their cached footprints
    /// missed the frames drawn in the other mode).
    #[cfg(any(feature = "testing", feature = "metrics"))]
    pub(crate) fn set_mode(&mut self, mode: EncodeMode) -> bool {
        if mode == self.mode {
            return false;
        }
        self.mode = mode;
        self.stale = true;
        self.layering = Layering::default();
        true
    }

    /// The store's lists and layers brought up to date.
    pub(crate) fn prepare(&mut self, store: &mut Store, rows: &Rows) -> Prepared {
        let changes = store.refresh();
        let mut prepared = Prepared::default();
        if self.mode == EncodeMode::PerRun {
            store.layered();
            if changes.structure || changes.addresses || self.stale {
                self.lists.per_run(store.painter(), false);
                self.stale = false;
                prepared.rebuilt = true;
            }
            return prepared;
        }
        let input = store.layering_input();
        prepared.layers = self.layering.update(
            LayerInput {
                changes,
                geometry: input.geometry,
                painter: input.painter,
                runs: input.runs,
                vacated: input.vacated,
                reshaped: input.reshaped,
            },
            rows,
            self.max_rows,
        );
        store.layered();
        self.stats.footprint_writes += u64::from(prepared.layers.footprints);
        self.stats.layer_writes += u64::from(prepared.layers.layers);
        if !(changes.structure || changes.addresses || prepared.layers.changed || self.stale) {
            return prepared;
        }
        self.stale = false;
        prepared.rebuilt = true;
        self.stats.list_builds += 1;
        self.build(store.painter(), true);
        prepared
    }

    /// Each painter entry's absolute layer.
    #[cfg(feature = "testing")]
    pub(crate) fn layers(&self) -> &[u32] {
        &self.layering.layer
    }

    /// Instances in the current order list.
    pub(crate) fn ordered_instances(&self) -> u32 {
        self.lists.ordered_instances()
    }

    /// Choose the region a rebuilt order list goes to, with `fence`: one no
    /// running submission reads (other than the current one), else the
    /// oldest. `None` when the list is empty.
    pub(crate) fn ring_write(&mut self, fence: Fence) -> Option<RingWrite> {
        if self.lists.order.is_empty() {
            return None;
        }
        let others = (0..RING_REGIONS).filter(|&r| r != self.ring.current);
        let region = others
            .clone()
            .find(|&r| self.ring.tags[r] <= fence.done)
            .or_else(|| others.min_by_key(|&r| self.ring.tags[r]))
            .expect("three regions");
        let fresh = self.ring.tags[region] <= fence.done;
        if !fresh {
            self.stats.order_staged += 1;
        }
        self.ring.current = region;
        Some(RingWrite {
            offset: region as u64 * u64::from(self.ring.region_instances) * 4,
            fresh,
        })
    }

    /// The order list's bytes for [`Self::ring_write`]'s region: padded to
    /// 16 bytes when shorter (every staged write is at least 16), so the
    /// ring takes exactly 4 bytes per ordered instance from 4 instances up.
    pub(crate) fn order_bytes(&mut self) -> &[u8] {
        let order = &self.lists.order;
        let bytes: &[u8] = if order.len() < self.pad.len() {
            self.pad = [0; 4];
            self.pad[..order.len()].copy_from_slice(order);
            bytemuck::cast_slice(&self.pad)
        } else {
            bytemuck::cast_slice(order)
        };
        self.stats.order_bytes += bytes.len() as u64;
        bytes
    }

    /// Encode the frame's passes into `view` for the submission `open`:
    /// the current region is tagged with it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        clear: wgpu::Color,
        kinds: &Kinds,
        group: &wgpu::BindGroup,
        timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
        open: u64,
    ) -> Recorded {
        if !self.lists.order.is_empty() {
            self.ring.tags[self.ring.current] = open;
        }
        let base = self.ring.current as u32 * self.ring.region_instances;
        let items = &self.lists.items;
        let passes = items.iter().filter(|item| item.slot == BARRIER).count() + 1;
        let mut recorded = Recorded {
            barriers: passes as u32 - 1,
            ..Recorded::default()
        };
        for (index, chunk) in items.split(|item| item.slot == BARRIER).enumerate() {
            let writes = timestamps
                .as_ref()
                .map(|writes| wgpu::RenderPassTimestampWrites {
                    query_set: writes.query_set,
                    beginning_of_pass_write_index: if index == 0 {
                        writes.beginning_of_pass_write_index
                    } else {
                        None
                    },
                    end_of_pass_write_index: if index + 1 == passes {
                        writes.end_of_pass_write_index
                    } else {
                        None
                    },
                });
            let load = if index == 0 {
                wgpu::LoadOp::Clear(clear)
            } else {
                wgpu::LoadOp::Load
            };
            let mut pass = Pass::begin(
                encoder,
                &wgpu::RenderPassDescriptor {
                    label: Some("kui frame"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: writes,
                    occlusion_query_set: None,
                    multiview_mask: None,
                },
            );
            draw_chunk(&mut pass, chunk, kinds, group, base, &mut recorded);
        }
        self.stats.effect_barriers += u64::from(recorded.barriers);
        recorded
    }
}

/// Encode one pass's draws.
fn draw_chunk(
    pass: &mut Pass<'_>,
    items: &[Item],
    kinds: &Kinds,
    group: &wgpu::BindGroup,
    base: u32,
    recorded: &mut Recorded,
) {
    let mut bound = None;
    for item in items {
        let key = (item.slot, item.ordered);
        let pipeline = kinds.pipeline(item.slot as usize, item.ordered);
        match bound {
            None => pass.bind(pipeline, group),
            Some(last) if last != key => pass.switch(pipeline),
            Some(_) => {}
        }
        bound = Some(key);
        let first = if item.ordered {
            base + item.first
        } else {
            item.first
        };
        pass.draw_strips(first..first + item.count);
        recorded.draws += 1;
        recorded.instances += item.count;
    }
}

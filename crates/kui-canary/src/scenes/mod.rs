//! The scene registry: RS-01 to RS-08 and B1-B5 (RS-05 is the fresh-process tier in `t1_cold`).
//!
//! The slim canary builds only some of the scenes `SceneId` declares; the
//! registry returns `None` for the rest, and `OFFSCREEN_SCENES` lists exactly
//! the frame-loop scenes it builds.

pub mod b1_dense_live;
pub mod b2_chart_manipulation;
pub mod b3_replay_group;
pub mod b4_scrub_seek;
pub mod rs01_charts_live;
pub mod rs02_replay;
pub mod rs03_idle_spinner;
pub mod rs07_table_100k;

use std::sync::Arc;

use crate::scene::{CanaryScene, SceneConfig, SceneId};

/// Scenes with a frame loop that this build registers (RS-05 is a process tier).
pub const OFFSCREEN_SCENES: [SceneId; 8] = [
    SceneId::Rs01,
    SceneId::Rs02,
    SceneId::Rs03,
    SceneId::Rs07,
    SceneId::B1DenseLive,
    SceneId::B2ChartManipulation,
    SceneId::B3ReplayGroup,
    SceneId::B4ScrubSeek,
];

/// Build scene `id` for `config`; `None` for RS-05, which is not a frame loop.
///
/// `None` also marks a scene the slim canary does not build.
pub fn build_scene(id: SceneId, config: SceneConfig) -> Option<Arc<dyn CanaryScene>> {
    match id {
        SceneId::Rs01 => Some(Arc::new(rs01_charts_live::ChartsLiveScene::new(config))),
        SceneId::Rs02 => Some(Arc::new(rs02_replay::ReplayScene::new(config))),
        SceneId::Rs03 => Some(Arc::new(rs03_idle_spinner::IdleSpinnerScene::new(config))),
        SceneId::Rs04 => None,
        // The cold-first-use replica is a tier of fresh processes: `crate::t1_cold`.
        SceneId::Rs05 => None,
        SceneId::Rs06 => None,
        SceneId::Rs07 => Some(Arc::new(rs07_table_100k::Table100kScene::new(config))),
        SceneId::Rs08 => None,
        SceneId::B1DenseLive => Some(Arc::new(b1_dense_live::DenseLiveScene::new(config))),
        SceneId::B2ChartManipulation => Some(Arc::new(
            b2_chart_manipulation::ChartManipulationScene::new(config),
        )),
        SceneId::B3ReplayGroup => Some(Arc::new(b3_replay_group::ReplayGroupScene::new(config))),
        SceneId::B4ScrubSeek => Some(Arc::new(b4_scrub_seek::ScrubSeekScene::new(config))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::weights::ReplicaWeights;

    #[test]
    fn offscreen_scenes_are_exactly_the_built_scenes() {
        let built: Vec<SceneId> = SceneId::ALL
            .into_iter()
            .filter(|id| build_scene(*id, SceneConfig::t1(ReplicaWeights::default())).is_some())
            .collect();
        assert_eq!(built, OFFSCREEN_SCENES.to_vec());
        for id in OFFSCREEN_SCENES {
            let scene = build_scene(id, SceneConfig::t1(ReplicaWeights::default()))
                .expect("a registered scene builds");
            assert_eq!(scene.id(), id);
        }
    }
}

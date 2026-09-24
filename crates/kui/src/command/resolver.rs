//! Keyboard command resolution.
//!
//! KUI models keyboard shortcuts as commands instead of raw key hooks. The
//! resolver follows native UI framework ordering: focused responder path first,
//! then active scene commands, then window commands, then application fallbacks.

use smallvec::SmallVec;

use crate::component::{AnyElement, InputEvent};
use crate::input::{
    CommandBinding, CommandDiagnostic, CommandModalPolicy, CommandScope, CommandSnapshot,
    KeyboardEvent,
};
use crate::scene::SceneId;

/// Inline capacity for the tree-descent path accumulator. The collector walks
/// the whole tree on every keystroke to gather command bindings; a tree
/// shallower than this resolves shortcuts without heap-allocating the descent
/// path, keeping the keyboard hot path alloc-free when no command matches.
const PATH_INLINE: usize = 16;

type DescentPath = SmallVec<[usize; PATH_INLINE]>;

/// Result of resolving a keyboard input event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyboardInputResolution {
    /// Dispatch the resolved command to the element at `path`.
    Command(CommandResolution),
    /// No command matched; route the raw keyboard event to the focused element.
    FocusedInput,
    /// No command or focused element can receive the input.
    Ignored,
}

/// A command selected by [`CommandResolver`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommandResolution {
    /// Path to the element that declared the command.
    pub path: Vec<usize>,
    /// Winning command binding.
    pub binding: CommandBinding,
}

/// Resolves keyboard input into high-level commands or focused raw input.
pub(crate) struct KeyboardInputResolver;

impl KeyboardInputResolver {
    /// Resolve a keyboard event against the mounted element tree.
    pub(crate) fn resolve(
        root: &dyn AnyElement,
        event: &InputEvent,
        focused_path: Option<&[usize]>,
        active_scene_id: Option<&SceneId>,
    ) -> KeyboardInputResolution {
        let Some(event) = event.keyboard_event() else {
            return KeyboardInputResolution::Ignored;
        };

        if let Some(command) = CommandResolver::resolve(root, event, focused_path, active_scene_id)
        {
            return KeyboardInputResolution::Command(command);
        }

        if focused_path.is_some() {
            KeyboardInputResolution::FocusedInput
        } else {
            KeyboardInputResolution::Ignored
        }
    }
}

/// Resolves keyboard events into the most specific enabled command.
pub(crate) struct CommandResolver;

impl CommandResolver {
    pub(crate) fn resolve(
        root: &dyn AnyElement,
        event: &KeyboardEvent,
        focused_path: Option<&[usize]>,
        active_scene_id: Option<&SceneId>,
    ) -> Option<CommandResolution> {
        let mut collector = CommandCollector::default();
        collector.collect(root, &mut DescentPath::new(), 0, None);
        collector.resolve(event, focused_path, active_scene_id)
    }

    pub(crate) fn snapshot(
        root: &dyn AnyElement,
        focused_path: Option<&[usize]>,
        active_scene_id: Option<&SceneId>,
    ) -> CommandSnapshot {
        let mut collector = CommandCollector::default();
        collector.collect(root, &mut DescentPath::new(), 0, None);
        collector.snapshot(focused_path, active_scene_id)
    }

    /// Every candidate in the tree with the reasons it would or would not
    /// resolve. Unlike [`Self::snapshot`], nothing is filtered out — the point
    /// is to explain absence, not to report availability.
    pub(crate) fn diagnostics(
        root: &dyn AnyElement,
        focused_path: Option<&[usize]>,
        active_scene_id: Option<&SceneId>,
    ) -> Vec<CommandDiagnostic> {
        let mut collector = CommandCollector::default();
        collector.collect(root, &mut DescentPath::new(), 0, None);
        collector.diagnostics(focused_path, active_scene_id)
    }
}

#[derive(Default)]
struct CommandCollector {
    candidates: Vec<CommandCandidate>,
    next_order: usize,
    modal_scope_order: Option<usize>,
}

impl CommandCollector {
    fn collect(
        &mut self,
        element: &dyn AnyElement,
        path: &mut DescentPath,
        scene_depth: usize,
        scene_id: Option<SceneId>,
    ) {
        let order = self.next_order;
        self.next_order += 1;
        let mut scene_depth = scene_depth;
        let mut scene_id = scene_id;
        if let Some(id) = element.scene_scope_id() {
            scene_depth = path.len();
            scene_id = Some(id);
        }

        if element.focus_behavior().is_scope_root() {
            self.modal_scope_order = Some(order);
        }

        let mut bindings = Vec::new();
        element.collect_keyboard_commands(&mut bindings);
        for binding in bindings {
            self.candidates.push(CommandCandidate {
                path: path.to_vec(),
                binding,
                order,
                scene_depth,
                scene_id: scene_id.clone(),
            });
        }

        if element.is_semantic_boundary() {
            return;
        }

        for (index, child) in element.children().iter().enumerate() {
            path.push(index);
            self.collect(child.as_ref(), path, scene_depth, scene_id.clone());
            path.pop();
        }
    }

    fn resolve(
        self,
        event: &KeyboardEvent,
        focused_path: Option<&[usize]>,
        active_scene_id: Option<&SceneId>,
    ) -> Option<CommandResolution> {
        let mut best: Option<(CommandScore, CommandCandidate)> = None;
        for candidate in self.candidates {
            let Some(score) =
                candidate.score(event, focused_path, active_scene_id, self.modal_scope_order)
            else {
                continue;
            };

            let replace = match &best {
                None => true,
                Some((best_score, _)) => {
                    if score.specificity > best_score.specificity {
                        true
                    } else {
                        score.specificity == best_score.specificity
                            && score.order > best_score.order
                    }
                }
            };

            if replace {
                best = Some((score, candidate));
            }
        }

        best.map(|(_, candidate)| CommandResolution {
            path: candidate.path,
            binding: candidate.binding,
        })
    }

    fn snapshot(
        self,
        focused_path: Option<&[usize]>,
        active_scene_id: Option<&SceneId>,
    ) -> CommandSnapshot {
        let modal_scope_order = self.modal_scope_order;
        CommandSnapshot {
            commands: self
                .candidates
                .into_iter()
                .filter(|candidate| candidate.binding.state.is_visible())
                .filter(|candidate| candidate.visible_in_context(focused_path, active_scene_id))
                // `resolve` refuses to run these; listing them would make the
                // snapshot disagree with what the keyboard actually does.
                .filter(|candidate| !candidate.blocked_by_modal(modal_scope_order))
                .map(|candidate| candidate.binding.descriptor())
                .collect(),
        }
    }

    fn diagnostics(
        self,
        focused_path: Option<&[usize]>,
        active_scene_id: Option<&SceneId>,
    ) -> Vec<CommandDiagnostic> {
        let modal_scope_order = self.modal_scope_order;
        self.candidates
            .into_iter()
            .map(|candidate| CommandDiagnostic {
                scope_admitted: candidate.visible_in_context(focused_path, active_scene_id),
                modal_blocked: candidate.blocked_by_modal(modal_scope_order),
                enabled: candidate.binding.state.can_run(),
                path: candidate.path.clone(),
                descriptor: candidate.binding.descriptor(),
            })
            .collect()
    }
}

#[derive(Debug, Clone)]
struct CommandCandidate {
    path: Vec<usize>,
    binding: CommandBinding,
    order: usize,
    scene_depth: usize,
    scene_id: Option<SceneId>,
}

impl CommandCandidate {
    fn score(
        &self,
        event: &KeyboardEvent,
        focused_path: Option<&[usize]>,
        active_scene_id: Option<&SceneId>,
        modal_scope_order: Option<usize>,
    ) -> Option<CommandScore> {
        if !self.binding.matches_event(event) || self.blocked_by_modal(modal_scope_order) {
            return None;
        }

        let tier = match self.binding.scope {
            CommandScope::Focused => {
                let focused_path = focused_path?;
                if !focused_path.starts_with(&self.path) {
                    return None;
                }
                CommandTier::Focused
            }
            CommandScope::Scene => {
                if self.scene_id.as_ref() != active_scene_id {
                    return None;
                }
                CommandTier::Scene
            }
            CommandScope::Window => CommandTier::Window,
            CommandScope::Application => CommandTier::Application,
        };

        let depth = if self.binding.scope == CommandScope::Scene {
            self.path.len().saturating_sub(self.scene_depth)
        } else {
            self.path.len()
        };

        Some(CommandScore {
            specificity: CommandSpecificity { tier, depth },
            order: self.order,
        })
    }

    fn blocked_by_modal(&self, modal_scope_order: Option<usize>) -> bool {
        let Some(scope_order) = modal_scope_order else {
            return false;
        };

        self.order <= scope_order && self.binding.modal_policy == CommandModalPolicy::BlockedByModal
    }

    fn visible_in_context(
        &self,
        focused_path: Option<&[usize]>,
        active_scene_id: Option<&SceneId>,
    ) -> bool {
        match self.binding.scope {
            CommandScope::Focused => focused_path.is_some_and(|path| path.starts_with(&self.path)),
            CommandScope::Scene => self.scene_id.as_ref() == active_scene_id,
            CommandScope::Window | CommandScope::Application => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CommandTier {
    Application = 1,
    Window = 2,
    Scene = 3,
    Focused = 4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct CommandSpecificity {
    tier: CommandTier,
    depth: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CommandScore {
    specificity: CommandSpecificity,
    order: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::Empty;
    use crate::component::{EventTimestamp, InputEvent, View};
    use crate::environment::Environment;

    #[test]
    fn keyboard_input_resolver_ignores_non_keyboard_events() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let root = Empty.build(&mut ctx);
        let event = InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        };

        assert_eq!(
            KeyboardInputResolver::resolve(&root, &event, None, None),
            KeyboardInputResolution::Ignored
        );
    }
}

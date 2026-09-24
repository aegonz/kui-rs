/// Framework-wide animation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnimationPolicy {
    /// Run animations normally.
    #[default]
    Normal,
    /// Reduce motion-heavy animations while preserving brief non-motion fades.
    ReducedMotion,
    /// Disable all non-essential animations.
    Disabled,
}

impl AnimationPolicy {
    /// Whether motion should be reduced for this policy.
    #[inline]
    pub const fn reduces_motion(self) -> bool {
        matches!(self, Self::ReducedMotion | Self::Disabled)
    }

    /// Whether all non-essential animations are disabled.
    #[inline]
    pub const fn disables_animation(self) -> bool {
        matches!(self, Self::Disabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_defaults_to_normal() {
        assert_eq!(AnimationPolicy::default(), AnimationPolicy::Normal);
        assert!(!AnimationPolicy::Normal.reduces_motion());
        assert!(AnimationPolicy::Disabled.disables_animation());
    }
}

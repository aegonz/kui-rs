use super::super::*;

#[test]
fn test_render_context_into_primitives() {
    let mut ctx = RenderContext::new();
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 50.0, 50.0), Color::RED);
    let primitives = ctx.into_primitives();
    assert_eq!(primitives.len(), 1);
}

#[test]
fn test_render_context_primitives_ref() {
    let mut ctx = RenderContext::new();
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 50.0, 50.0), Color::RED);
    assert_eq!(ctx.primitives().len(), 1);
}

#[test]
fn test_render_context_clear() {
    let mut ctx = RenderContext::new();
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 100.0, 50.0), Color::RED);
    ctx.push_clip(Rect::from_xywh(0.0, 0.0, 50.0, 50.0));
    assert!(!ctx.is_empty());

    ctx.clear();
    assert!(ctx.is_empty());
    assert!(ctx.current_clip().is_none());
}

#[test]
fn test_render_context_merge() {
    let mut ctx1 = RenderContext::new();
    ctx1.fill_rect(Rect::from_xywh(0.0, 0.0, 50.0, 50.0), Color::RED);

    let mut ctx2 = RenderContext::new();
    ctx2.fill_rect(Rect::from_xywh(50.0, 50.0, 50.0, 50.0), Color::BLUE);

    ctx1.merge(ctx2);
    assert_eq!(ctx1.len(), 2);
}

/// Audit J10c: merged sub-context primitives must not carry property
/// refs into the sub-context's (discarded) property trees.
#[test]
fn merge_resets_sub_context_property_ref_overrides_to_root() {
    use crate::render::property_tree::PropertyNodeRefs;

    let mut ctx1 = RenderContext::new();
    ctx1.fill_rect(Rect::from_xywh(0.0, 0.0, 50.0, 50.0), Color::RED);

    let mut ctx2 = ctx1.sub_context();
    // Append a clip node to the SUB-context's property-tree clone; the
    // next primitive records an override referencing that node.
    ctx2.push_clip(Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
    ctx2.fill_rect(Rect::from_xywh(0.0, 0.0, 50.0, 50.0), Color::BLUE);
    assert_ne!(
        ctx2.current_property_refs(),
        PropertyNodeRefs::ROOT,
        "precondition: the sub-context recorded a non-root override"
    );

    ctx1.merge(ctx2);

    // ctx1's trees never received the sub-context's clip node - the
    // override must be reset to ROOT, not dangle into the dropped tree.
    assert_eq!(ctx1.primitive_property_refs_at(1), PropertyNodeRefs::ROOT);
}

#[test]
fn test_render_context_sub_context() {
    let mut ctx = RenderContext::new();
    ctx.push_clip(Rect::from_xywh(0.0, 0.0, 100.0, 100.0));

    let sub = ctx.sub_context();
    assert_eq!(sub.current_clip(), ctx.current_clip());
    assert!(sub.is_empty());
}

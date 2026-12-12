//! Bridge between the runtime accessibility tree and AccessKit.
//!
//! The runtime describes what is on screen as a plain [`AccessibleNode`]
//! tree. AccessKit describes the same information as a flat list of nodes
//! addressed by [`NodeId`], which is what screen readers consume through the
//! platform adapter. This module translates one into the other; the adapter
//! itself lives in the window loop.

use accesskit::{Node, NodeId, Role, TextPosition, TextSelection, Tree, TreeUpdate};
use sequoia_core::Rect;
use sequoia_view::ElementId;
use sequoia_view::a11y::{AccessibleNode, AccessibleRole};

/// Root of the accessibility tree, the window itself.
pub(crate) const ROOT_ID: NodeId = NodeId(0);

/// Accessibility ids are element keys with the high bit set, so they can
/// never collide with [`ROOT_ID`].
const ELEMENT_BIT: u64 = 1 << 63;

pub(crate) fn node_id(element: ElementId) -> NodeId {
    NodeId(element.key() | ELEMENT_BIT)
}

pub(crate) fn element_of(id: NodeId) -> ElementId {
    ElementId::from_key(id.0 & !ELEMENT_BIT)
}

fn role_of(role: AccessibleRole) -> Role {
    match role {
        AccessibleRole::Button => Role::Button,
        AccessibleRole::Text => Role::Label,
        AccessibleRole::TextField => Role::TextInput,
        AccessibleRole::TextArea => Role::MultilineTextInput,
        AccessibleRole::Checkbox => Role::CheckBox,
        AccessibleRole::Switch => Role::Switch,
        AccessibleRole::Slider => Role::Slider,
        AccessibleRole::List => Role::List,
        AccessibleRole::ListItem => Role::ListItem,
        AccessibleRole::Table => Role::Table,
        AccessibleRole::Tree => Role::Tree,
        AccessibleRole::TreeItem => Role::TreeItem,
        AccessibleRole::Dialog => Role::Dialog,
        AccessibleRole::Menu => Role::Menu,
        AccessibleRole::MenuItem => Role::MenuItem,
        AccessibleRole::Progress => Role::ProgressIndicator,
        AccessibleRole::Image => Role::Image,
        AccessibleRole::Group => Role::Group,
        AccessibleRole::Radio => Role::RadioButton,
        AccessibleRole::RadioGroup => Role::RadioGroup,
        _ => Role::Unknown,
    }
}

fn physical(rect: Rect, scale: f32) -> accesskit::Rect {
    accesskit::Rect {
        x0: f64::from(rect.left()) * f64::from(scale),
        y0: f64::from(rect.top()) * f64::from(scale),
        x1: f64::from(rect.right()) * f64::from(scale),
        y1: f64::from(rect.bottom()) * f64::from(scale),
    }
}

fn push_node(
    node: &AccessibleNode,
    out: &mut Vec<(NodeId, Node)>,
    scale: f32,
    bounds_of: &dyn Fn(ElementId) -> Option<Rect>,
) -> NodeId {
    let id = node_id(node.element);
    let children: Vec<NodeId> = node
        .children
        .iter()
        .map(|child| push_node(child, out, scale, bounds_of))
        .collect();

    let mut ak = Node::new(role_of(node.role));
    if !node.label.is_empty() {
        ak.set_label(node.label.clone());
    }
    if let Some(value) = &node.value {
        ak.set_value(value.clone());
    }
    if node.disabled {
        ak.set_disabled();
    }
    if let Some(bounds) = bounds_of(node.element) {
        ak.set_bounds(physical(bounds, scale));
    }
    if !children.is_empty() {
        ak.set_children(children);
    }
    if let (Some(value), Some(caret)) = (&node.value, node.caret) {
        let len = value.chars().count();
        let (start, end) = node.selection.unwrap_or((caret, caret));
        let anchor = TextPosition {
            node: id,
            character_index: start.min(len),
        };
        let focus = TextPosition {
            node: id,
            character_index: if end == start {
                caret.min(len)
            } else {
                end.min(len)
            },
        };
        ak.set_text_selection(TextSelection { anchor, focus });
    }

    out.push((id, ak));
    id
}

/// Builds a full tree update from the runtime snapshot.
///
/// `window` and the rectangles returned by `bounds_of` are in logical UI
/// pixels; AccessKit works in physical pixels, so everything is multiplied by
/// `scale`.
pub(crate) fn tree_update(
    nodes: &[AccessibleNode],
    focused: Option<ElementId>,
    window: Rect,
    scale: f32,
    bounds_of: &dyn Fn(ElementId) -> Option<Rect>,
) -> TreeUpdate {
    let mut out = Vec::new();
    let mut roots = Vec::with_capacity(nodes.len());
    for node in nodes {
        roots.push(push_node(node, &mut out, scale, bounds_of));
    }

    let mut root = Node::new(Role::Window);
    root.set_bounds(physical(window, scale));
    root.set_children(roots);
    out.push((ROOT_ID, root));

    let focus = focused
        .map(node_id)
        .filter(|id| out.iter().any(|(candidate, _)| candidate == id))
        .unwrap_or(ROOT_ID);

    TreeUpdate {
        nodes: out,
        tree: Some(Tree::new(ROOT_ID)),
        focus,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(index: u32) -> ElementId {
        ElementId::from_key(u64::from(index))
    }

    fn leaf(role: AccessibleRole, label: &str) -> AccessibleNode {
        AccessibleNode {
            element: element(1),
            role,
            label: label.to_string(),
            value: None,
            caret: None,
            selection: None,
            disabled: false,
            children: Vec::new(),
        }
    }

    fn find<'a>(update: &'a TreeUpdate, id: NodeId) -> &'a Node {
        &update
            .nodes
            .iter()
            .find(|(candidate, _)| *candidate == id)
            .expect("node in update")
            .1
    }

    #[test]
    fn root_is_the_window_and_ids_never_collide() {
        let update = tree_update(
            &[leaf(AccessibleRole::Button, "Save")],
            None,
            Rect::ZERO,
            1.0,
            &|_| None,
        );
        assert_eq!(update.tree.as_ref().unwrap().root, ROOT_ID);
        assert_eq!(update.focus, ROOT_ID);
        let root = find(&update, ROOT_ID);
        assert_eq!(root.role(), Role::Window);
        assert_eq!(root.children(), &[node_id(element(1))]);
        assert_ne!(node_id(element(0)), ROOT_ID);
    }

    #[test]
    fn roles_labels_values_and_disabled_are_mapped() {
        let mut node = leaf(AccessibleRole::TextField, "Email");
        node.value = Some("a@b".into());
        node.caret = Some(3);
        node.selection = Some((1, 3));
        node.disabled = true;
        let update = tree_update(&[node], None, Rect::ZERO, 1.0, &|_| None);
        let ak = find(&update, node_id(element(1)));
        assert_eq!(ak.role(), Role::TextInput);
        assert_eq!(ak.label(), Some("Email"));
        assert_eq!(ak.value(), Some("a@b"));
        assert!(ak.is_disabled());
        let selection = ak.text_selection().expect("selection");
        assert_eq!(selection.anchor.character_index, 1);
        assert_eq!(selection.focus.character_index, 3);
    }

    #[test]
    fn caret_without_selection_is_a_degenerate_selection() {
        let mut node = leaf(AccessibleRole::TextArea, "Notes");
        node.value = Some("hello".into());
        node.caret = Some(2);
        let update = tree_update(&[node], None, Rect::ZERO, 1.0, &|_| None);
        let selection = find(&update, node_id(element(1)))
            .text_selection()
            .expect("selection");
        assert_eq!(selection.anchor.character_index, 2);
        assert_eq!(selection.focus.character_index, 2);
    }

    #[test]
    fn bounds_are_scaled_to_physical_pixels() {
        let update = tree_update(
            &[leaf(AccessibleRole::Button, "Ok")],
            None,
            Rect::from_xywh(0.0, 0.0, 100.0, 50.0),
            2.0,
            &|_| Some(Rect::from_xywh(10.0, 20.0, 30.0, 40.0)),
        );
        let root = find(&update, ROOT_ID).bounds().expect("window bounds");
        assert_eq!((root.x1, root.y1), (200.0, 100.0));
        let button = find(&update, node_id(element(1))).bounds().expect("bounds");
        assert_eq!(
            (button.x0, button.y0, button.x1, button.y1),
            (20.0, 40.0, 80.0, 120.0)
        );
    }

    #[test]
    fn focus_falls_back_to_the_root_when_the_element_is_not_in_the_tree() {
        let update = tree_update(
            &[leaf(AccessibleRole::Button, "Ok")],
            Some(element(99)),
            Rect::ZERO,
            1.0,
            &|_| None,
        );
        assert_eq!(update.focus, ROOT_ID);
        let update = tree_update(
            &[leaf(AccessibleRole::Button, "Ok")],
            Some(element(1)),
            Rect::ZERO,
            1.0,
            &|_| None,
        );
        assert_eq!(update.focus, node_id(element(1)));
    }

    #[test]
    fn node_ids_round_trip_through_element_keys() {
        for key in [0u64, 1, u64::from(u32::MAX), (7 << 32) | 3] {
            let el = ElementId::from_key(key);
            assert_eq!(element_of(node_id(el)), el);
        }
    }
}

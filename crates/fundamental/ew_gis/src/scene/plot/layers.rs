//! Flat layers and groups.
//!
//! Layers are flat: one element belongs to exactly one layer, and layers are
//! drawn in ascending `order` (ties broken by creation order). Groups are a
//! many-to-many tag: an element can belong to any number of groups, and **any
//! hidden or disabled group hides the element** (AND semantics).
//!
//! Visibility resolution is a single rule:
//!
//! ```text
//! element.enabled && element.visible
//!     && layer.enabled && layer.visible
//!     && groups.iter().all(|g| g.enabled && g.visible)
//! ```

use super::element::ElementCommon;

/// Stable layer identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LayerId(pub u32);

/// Stable group identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GroupId(pub u32);

/// A flat draw layer.
#[derive(Clone, Debug, PartialEq)]
pub struct Layer {
    pub id: LayerId,
    pub name: String,
    /// Draw order: lower values are drawn first (bottom).
    pub order: i32,
    pub enabled: bool,
    pub visible: bool,
    pub opacity: f32,
    pub locked: bool,
}

/// A visibility tag an element can belong to many of.
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub id: GroupId,
    pub name: String,
    pub enabled: bool,
    pub visible: bool,
}

/// The layer and group registry of one document.
#[derive(Clone, Debug)]
pub struct Layers {
    layers: Vec<Layer>,
    groups: Vec<Group>,
    next_layer: u32,
    next_group: u32,
}

impl Default for Layers {
    fn default() -> Self {
        let mut layers = Self {
            layers: Vec::new(),
            groups: Vec::new(),
            next_layer: 0,
            next_group: 0,
        };
        layers.add_layer("default", 0);
        layers
    }
}

impl Layers {
    /// A registry holding only the default layer.
    pub fn new() -> Self {
        Self::default()
    }

    /// The implicit first layer every new document starts with.
    pub fn default_layer(&self) -> LayerId {
        LayerId(0)
    }

    pub fn add_layer(&mut self, name: impl Into<String>, order: i32) -> LayerId {
        let id = LayerId(self.next_layer);
        self.next_layer += 1;
        self.layers.push(Layer {
            id,
            name: name.into(),
            order,
            enabled: true,
            visible: true,
            opacity: 1.0,
            locked: false,
        });
        id
    }

    pub fn add_group(&mut self, name: impl Into<String>) -> GroupId {
        let id = GroupId(self.next_group);
        self.next_group += 1;
        self.groups.push(Group {
            id,
            name: name.into(),
            enabled: true,
            visible: true,
        });
        id
    }

    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    pub fn layer(&self, id: LayerId) -> Option<&Layer> {
        self.layers.iter().find(|layer| layer.id == id)
    }

    pub fn layer_mut(&mut self, id: LayerId) -> Option<&mut Layer> {
        self.layers.iter_mut().find(|layer| layer.id == id)
    }

    pub fn group(&self, id: GroupId) -> Option<&Group> {
        self.groups.iter().find(|group| group.id == id)
    }

    pub fn group_mut(&mut self, id: GroupId) -> Option<&mut Group> {
        self.groups.iter_mut().find(|group| group.id == id)
    }

    pub fn set_layer_order(&mut self, id: LayerId, order: i32) -> bool {
        match self.layer_mut(id) {
            Some(layer) => {
                layer.order = order;
                true
            }
            None => false,
        }
    }

    pub fn set_layer_enabled(&mut self, id: LayerId, enabled: bool) -> bool {
        match self.layer_mut(id) {
            Some(layer) => {
                layer.enabled = enabled;
                true
            }
            None => false,
        }
    }

    pub fn set_layer_visible(&mut self, id: LayerId, visible: bool) -> bool {
        match self.layer_mut(id) {
            Some(layer) => {
                layer.visible = visible;
                true
            }
            None => false,
        }
    }

    pub fn set_group_enabled(&mut self, id: GroupId, enabled: bool) -> bool {
        match self.group_mut(id) {
            Some(group) => {
                group.enabled = enabled;
                true
            }
            None => false,
        }
    }

    pub fn set_group_visible(&mut self, id: GroupId, visible: bool) -> bool {
        match self.group_mut(id) {
            Some(group) => {
                group.visible = visible;
                true
            }
            None => false,
        }
    }

    /// Draw order of a layer; unknown layers sort last so a dangling reference
    /// never hides data behind the first layer.
    pub fn order_of(&self, id: LayerId) -> i32 {
        match self.layer(id) {
            Some(layer) => layer.order,
            None => i32::MAX,
        }
    }

    /// Whether the layer itself allows drawing (exists, enabled and visible).
    pub fn layer_allows_draw(&self, id: LayerId) -> bool {
        match self.layer(id) {
            Some(layer) => layer.enabled && layer.visible,
            None => false,
        }
    }

    /// Whether an element in `layer` carrying `groups` may be drawn, assuming
    /// its own `enabled && visible` already hold.
    pub fn memberships_allow_draw(&self, layer: LayerId, groups: &[GroupId]) -> bool {
        self.layer_allows_draw(layer)
            && groups.iter().all(|id| match self.group(*id) {
                Some(group) => group.enabled && group.visible,
                None => false,
            })
    }

    /// Full rule: element flags, layer flags and every group's flags.
    pub fn is_drawable(&self, common: &ElementCommon) -> bool {
        common.enabled
            && common.visible
            && self.memberships_allow_draw(common.layer, &common.groups)
    }

    /// Layers sorted by `(order, id)` — the order elements are drawn in.
    pub fn ordered_layers(&self) -> Vec<LayerId> {
        let mut ids: Vec<LayerId> = self.layers.iter().map(|layer| layer.id).collect();
        ids.sort_by_key(|id| (self.order_of(*id), id.0));
        ids
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::plot::element::{ElementCommon, ElementId};

    fn common(layer: LayerId, groups: Vec<GroupId>) -> ElementCommon {
        let mut common = ElementCommon::new(ElementId(1), layer);
        common.groups = groups;
        common
    }

    #[test]
    fn any_hidden_group_hides_the_element() {
        let mut layers = Layers::new();
        let a = layers.add_group("a");
        let b = layers.add_group("b");
        let element = common(layers.default_layer(), vec![a, b]);
        assert!(layers.is_drawable(&element));

        layers.set_group_visible(b, false);
        assert!(!layers.is_drawable(&element), "one hidden group hides it");

        layers.set_group_visible(b, true);
        layers.set_group_enabled(a, false);
        assert!(!layers.is_drawable(&element), "a disabled group hides it");
    }

    #[test]
    fn element_layer_and_enabled_flags_all_gate_drawing() {
        let mut layers = Layers::new();
        let top = layers.add_layer("top", 5);
        let mut element = common(top, Vec::new());
        assert!(layers.is_drawable(&element));

        element.enabled = false;
        assert!(!layers.is_drawable(&element));

        element.enabled = true;
        element.visible = false;
        assert!(!layers.is_drawable(&element));

        element.visible = true;
        layers.set_layer_enabled(top, false);
        assert!(!layers.is_drawable(&element));

        layers.set_layer_enabled(top, true);
        layers.set_layer_visible(top, false);
        assert!(!layers.is_drawable(&element));
    }

    #[test]
    fn layers_are_drawn_in_order() {
        let mut layers = Layers::new();
        let mid = layers.add_layer("mid", 10);
        let base = layers.add_layer("base", -4);
        assert_eq!(
            layers.ordered_layers(),
            vec![base, layers.default_layer(), mid]
        );
    }
}

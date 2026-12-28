//! Same-frame hidden resolution for draws that follow another entity's visibility.
//!
//! Batched text, image, fill, and shape records draw from batch entities that
//! sit outside the panel hierarchy, so Bevy's visibility propagation never
//! reaches them; a cable likewise draws apart from the jacks it joins. Such
//! systems can run before `VisibilitySystems::VisibilityPropagate`, where
//! `InheritedVisibility` still holds the previous frame. [`AncestorVisibility`]
//! reads `Visibility` up the `ChildOf` chain instead, which is current the frame
//! it changes.

use bevy::ecs::change_detection::Tick;
use bevy::ecs::entity::EntityHashMap;
use bevy::ecs::entity::EntityHashSet;
use bevy::ecs::entity_disabling::Disabled;
use bevy::ecs::query::Allow;
use bevy::ecs::system::SystemChangeTick;
use bevy::ecs::system::SystemParam;
use bevy::prelude::Added;
use bevy::prelude::Changed;
use bevy::prelude::ChildOf;
use bevy::prelude::Children;
use bevy::prelude::Entity;
use bevy::prelude::Has;
use bevy::prelude::Local;
use bevy::prelude::Or;
use bevy::prelude::Query;
use bevy::prelude::RemovedComponents;
use bevy::prelude::Visibility;

/// Transitions that can invalidate draws cached outside their owner hierarchy.
/// Disabled owners must remain observable here even though ordinary producer
/// queries intentionally stop seeing them.
#[derive(SystemParam)]
pub(super) struct BatchVisibilityChanges<'w, 's> {
    changed: Query<
        'w,
        's,
        Entity,
        (
            Allow<Disabled>,
            Or<(Changed<Visibility>, Changed<ChildOf>, Added<Disabled>)>,
        ),
    >,
    removed_disabled:   RemovedComponents<'w, 's, Disabled>,
    removed_visibility: RemovedComponents<'w, 's, Visibility>,
    removed_parents:    RemovedComponents<'w, 's, ChildOf>,
    live:               Query<'w, 's, (), Allow<Disabled>>,
    children:           Query<'w, 's, &'static Children, Allow<Disabled>>,
}

impl BatchVisibilityChanges<'_, '_> {
    pub(super) fn has_changes(&mut self) -> bool { self.read().next().is_some() }

    /// Each changed entity and every entity below it, which can inherit the change.
    pub(super) fn read_subtrees(&mut self) -> EntityHashSet {
        let mut pending: Vec<_> = self.read().collect();
        let mut subtrees = EntityHashSet::default();
        while let Some(entity) = pending.pop() {
            if !subtrees.insert(entity) {
                continue;
            }
            if let Ok(children) = self.children.get(entity) {
                pending.extend(children.iter());
            }
        }
        subtrees
    }

    fn read(&mut self) -> impl Iterator<Item = Entity> + '_ {
        self.changed
            .iter()
            .chain(self.removed_disabled.read())
            .chain(self.removed_visibility.read())
            .chain(self.removed_parents.read())
            // Despawn is handled by each family's owner-removal path. It
            // cannot change visibility for a surviving descendant.
            .filter(|&entity| self.live.contains(entity))
    }
}

/// Resolves whether an entity is hidden by its own `Visibility` or by any
/// ancestor it inherits from, including disabled owners.
///
/// `Visibility::Hidden` hides the entity. `Visibility::Visible` shows the entity.
/// `Visibility::Inherited` uses the parent's visibility.
/// An entity without `Visibility` ends the chain.
/// An inherited entity is visible if its parent is absent or lacks `Visibility`.
///
/// Answers are kept for the rest of the system run, so the many records one
/// panel owns walk its ancestors once.
#[derive(SystemParam)]
pub struct AncestorVisibility<'w, 's> {
    nodes: Query<
        'w,
        's,
        (
            Option<&'static Visibility>,
            Option<&'static ChildOf>,
            Has<Disabled>,
        ),
    >,
    resolved: Local<'s, ResolvedThisRun>,
    ticks:    SystemChangeTick,
}

/// Hidden answers from one system run, dropped when the next run starts.
#[derive(Default)]
struct ResolvedThisRun {
    run:    Option<Tick>,
    hidden: EntityHashMap<bool>,
}

impl AncestorVisibility<'_, '_> {
    /// Whether `entity` resolves hidden this frame.
    pub fn is_hidden(&mut self, entity: Entity) -> bool {
        let run = self.ticks.this_run();
        if self.resolved.run != Some(run) {
            self.resolved.run = Some(run);
            self.resolved.hidden.clear();
        }
        if let Some(&hidden) = self.resolved.hidden.get(&entity) {
            return hidden;
        }
        let hidden = self.walk(entity);
        self.resolved.hidden.insert(entity, hidden);
        hidden
    }

    fn walk(&self, entity: Entity) -> bool {
        let mut current = entity;
        loop {
            let Ok((visibility, child_of, disabled)) = self.nodes.get(current) else {
                return false;
            };
            if disabled {
                return true;
            }
            match visibility {
                Some(Visibility::Hidden) => return true,
                Some(Visibility::Visible) | None => return false,
                Some(Visibility::Inherited) => {
                    let Some(child_of) = child_of else {
                        return false;
                    };
                    current = child_of.parent();
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::ecs::system::SystemParamValidationError;
    use bevy::ecs::system::SystemState;
    use bevy::prelude::Transform;
    use bevy::prelude::World;

    use super::*;

    fn resolves_hidden(
        world: &mut World,
        entity: Entity,
    ) -> Result<bool, SystemParamValidationError> {
        let mut state = SystemState::<AncestorVisibility>::new(world);
        state
            .get_mut(world)
            .map(|mut visibility| visibility.is_hidden(entity))
    }

    #[test]
    fn an_entity_without_visibility_ends_the_hidden_chain() {
        let mut world = World::new();
        let root = world.spawn(Visibility::Hidden).id();
        let middle = world.spawn((Visibility::Inherited, ChildOf(root))).id();
        let bare = world.spawn(ChildOf(middle)).id();
        let leaf = world.spawn((Visibility::Inherited, ChildOf(bare))).id();

        for entity in [root, middle] {
            assert!(
                matches!(resolves_hidden(&mut world, entity), Ok(true)),
                "{entity} inherits the root's Hidden"
            );
        }
        for entity in [bare, leaf] {
            assert!(
                matches!(resolves_hidden(&mut world, entity), Ok(false)),
                "{entity} is visible where the inheritance chain ends"
            );
        }
    }

    #[test]
    fn a_transform_only_parent_ends_the_visibility_chain() {
        let mut world = World::new();
        let root = world.spawn(Visibility::Hidden).id();
        let group = world.spawn((Transform::default(), ChildOf(root))).id();
        let leaf = world.spawn((Visibility::Inherited, ChildOf(group))).id();

        assert!(matches!(resolves_hidden(&mut world, leaf), Ok(false)));
    }

    #[test]
    fn visible_overrides_a_hidden_ancestor_and_a_visible_chain_draws() {
        let mut world = World::new();
        let hidden_root = world.spawn(Visibility::Hidden).id();
        let shown = world
            .spawn((Visibility::Visible, ChildOf(hidden_root)))
            .id();
        let under_shown = world.spawn((Visibility::Inherited, ChildOf(shown))).id();
        let visible_root = world.spawn(Visibility::Inherited).id();
        let visible_leaf = world
            .spawn((Visibility::Inherited, ChildOf(visible_root)))
            .id();

        for entity in [shown, under_shown, visible_root, visible_leaf] {
            assert!(
                matches!(resolves_hidden(&mut world, entity), Ok(false)),
                "{entity} resolves visible"
            );
        }
    }
}

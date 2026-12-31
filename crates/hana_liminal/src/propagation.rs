#[cfg(test)]
use std::cell::Cell;

use bevy::ecs::component::ComponentIdFor;
use bevy::ecs::system::ParamSet;
use bevy::prelude::Add;
use bevy::prelude::Changed;
use bevy::prelude::ChildOf;
use bevy::prelude::Children;
use bevy::prelude::Commands;
use bevy::prelude::Entity;
use bevy::prelude::Has;
use bevy::prelude::Insert;
use bevy::prelude::Mesh3d;
use bevy::prelude::On;
use bevy::prelude::Query;
use bevy::prelude::RelationshipTarget;
use bevy::prelude::Remove;
use bevy::prelude::With;
use bevy::prelude::Without;
use bevy::prelude::World;
use bevy::world_serialization::WorldInstanceReady;

use super::NoOutline;
use super::Outline;
use super::OutlineBarrier;
use super::outline::PropagatedOutlineOwnership;

/// The descendant `Mesh3d` entities an outline on `source` propagates to.
/// Prunes every [`OutlineBarrier`] subtree below `source` and skips
/// [`NoOutline`] meshes. `source` itself is never a target, so a barrier
/// entity can still source an outline for its own subtree.
fn propagation_targets(
    source: Entity,
    children_query: &Query<&Children>,
    barrier_query: &Query<(), With<OutlineBarrier>>,
    mesh_query: &Query<(), (With<Mesh3d>, Without<NoOutline>)>,
) -> Vec<Entity> {
    let mut targets = Vec::new();
    let mut stack: Vec<Entity> = children_query
        .get(source)
        .map(|children| children.iter().collect())
        .unwrap_or_default();
    while let Some(entity) = stack.pop() {
        if barrier_query.contains(entity) {
            continue;
        }
        if mesh_query.contains(entity) {
            targets.push(entity);
        }
        if let Ok(children) = children_query.get(entity) {
            stack.extend(children.iter());
        }
    }
    targets
}

// Propagated copies use `try_insert`: a target found by the walk can be
// despawned by a command queued earlier in the same flush (a visual root
// retired as its children move to a new parent), and a plain insert panics.
/// When `Outline` is added to an entity, propagate it to all descendant `Mesh3d` entities.
/// Skips entities with `NoOutline` and subtrees behind an [`OutlineBarrier`].
/// Sets `group_source` for `Grouped` overlap mode.
pub(crate) fn propagate_outline_to_descendants(
    added: On<Add<Outline>>,
    outline_query: Query<&Outline>,
    mesh_query: Query<(), (With<Mesh3d>, Without<NoOutline>)>,
    barrier_query: Query<(), With<OutlineBarrier>>,
    children_query: Query<&Children>,
    mut commands: Commands,
) {
    let source = added.entity;
    let Ok(outline) = outline_query.get(source) else {
        return;
    };

    // Don't re-propagate from entities that received their outline via propagation
    if outline.group_source.is_some() {
        return;
    }

    let mut propagated = outline.clone();
    propagated.group_source = Some(source);

    for target in propagation_targets(source, &children_query, &barrier_query, &mesh_query) {
        commands.entity(target).try_insert((
            propagated.clone(),
            PropagatedOutlineOwnership::InheritedFrom(source),
        ));
    }
}

#[cfg(test)]
thread_local! {
    static ANCESTOR_WALKS: Cell<usize> = const { Cell::new(0) };
}

/// Inherit from the current parent on insertion or reparenting, including meshes
/// under a moved branch. Empty non-mesh children need no ancestor walk.
pub(crate) fn propagate_outline_on_child_added(
    added: On<Insert<ChildOf>>,
    candidates: Query<(&ChildOf, Has<Mesh3d>), (Without<NoOutline>, Without<OutlineBarrier>)>,
    mesh_query: Query<(), (With<Mesh3d>, Without<NoOutline>)>,
    outline_query: Query<(&Outline, Option<&PropagatedOutlineOwnership>)>,
    barrier_query: Query<(), With<OutlineBarrier>>,
    children_query: Query<&Children>,
    parent_query: Query<&ChildOf>,
    mut commands: Commands,
) {
    let child = added.entity;
    if outline_query.is_empty() {
        return;
    }
    let Ok((child_of, is_mesh)) = candidates.get(child) else {
        return;
    };
    if !is_mesh && !children_query.contains(child) {
        return;
    }
    // An independently authored outline remains the source for its subtree.
    if outline_query.get(child).is_ok_and(|(_, ownership)| {
        !matches!(
            ownership,
            Some(PropagatedOutlineOwnership::InheritedFrom(_))
        )
    }) {
        return;
    }

    // Follow `parent_query` through `ChildOf::parent` until a source `Outline` is
    // found. An `OutlineBarrier` on the child or any ancestor below the outline
    // shields the child from inheriting it.
    #[cfg(test)]
    ANCESTOR_WALKS.set(ANCESTOR_WALKS.get() + 1);
    let mut current = child_of.parent();
    loop {
        if let Ok((outline, ownership)) = outline_query.get(current) {
            // Preserve `Outline::group_source` when the parent outline is already propagated.
            let source = match ownership {
                Some(PropagatedOutlineOwnership::InheritedFrom(source)) => *source,
                _ => current,
            };
            let mut propagated = outline.clone();
            propagated.group_source = Some(outline.group_source.unwrap_or(current));
            if is_mesh {
                commands.entity(child).try_insert((
                    propagated.clone(),
                    PropagatedOutlineOwnership::InheritedFrom(source),
                ));
            }
            let mut stack: Vec<Entity> = children_query
                .get(child)
                .map(|children| children.iter().collect())
                .unwrap_or_default();
            while let Some(target) = stack.pop() {
                // An authored source owns its whole subtree, including inherited
                // mesh copies below it. Do not visit those copies from outside.
                if barrier_query.contains(target)
                    || outline_query.get(target).is_ok_and(|(_, ownership)| {
                        !matches!(
                            ownership,
                            Some(PropagatedOutlineOwnership::InheritedFrom(_))
                        )
                    })
                {
                    continue;
                }
                if mesh_query.contains(target) {
                    commands.entity(target).try_insert((
                        propagated.clone(),
                        PropagatedOutlineOwnership::InheritedFrom(source),
                    ));
                }
                if let Ok(children) = children_query.get(target) {
                    stack.extend(children.iter());
                }
            }
            return;
        }
        if barrier_query.contains(current) {
            return;
        }
        let Ok(parent) = parent_query.get(current) else {
            return;
        };
        current = parent.parent();
    }
}

/// When `Mesh3d` is added to an entity, check if any ancestor has `Outline` and propagate it.
/// Handles glTF scene loading where `Mesh3d` may be added after `ChildOf`.
pub(crate) fn propagate_outline_on_mesh_added(
    added: On<Add<Mesh3d>>,
    parent_id: ComponentIdFor<ChildOf>,
    candidates: Query<
        &ChildOf,
        (
            Without<NoOutline>,
            Without<Outline>,
            Without<OutlineBarrier>,
        ),
    >,
    outline_query: Query<(&Outline, Option<&PropagatedOutlineOwnership>)>,
    barrier_query: Query<(), With<OutlineBarrier>>,
    parent_query: Query<&ChildOf>,
    mut commands: Commands,
) {
    let child = added.entity;
    if outline_query.is_empty() {
        return;
    }
    // The parent observer also visits the meshes below a moved branch.
    if added.trigger().components.contains(&parent_id.get()) {
        return;
    }
    let Ok(child_of) = candidates.get(child) else {
        return;
    };

    // Follow `parent_query` through `ChildOf::parent` until an `Outline` is
    // found. An `OutlineBarrier` on the child or any ancestor below the outline
    // shields the child from inheriting it.
    #[cfg(test)]
    ANCESTOR_WALKS.set(ANCESTOR_WALKS.get() + 1);
    let mut current = child_of.parent();
    loop {
        if let Ok((outline, ownership)) = outline_query.get(current) {
            let source = match ownership {
                Some(PropagatedOutlineOwnership::InheritedFrom(source)) => *source,
                _ => current,
            };
            let mut propagated = outline.clone();
            propagated.group_source = Some(outline.group_source.unwrap_or(current));
            commands.entity(child).try_insert((
                propagated,
                PropagatedOutlineOwnership::InheritedFrom(source),
            ));
            return;
        }
        if barrier_query.contains(current) {
            return;
        }
        let Ok(parent) = parent_query.get(current) else {
            return;
        };
        current = parent.parent();
    }
}

/// When a `WorldInstanceReady` fires on an entity with `Outline`, propagate to
/// all descendant meshes. This handles the `WorldAssetRoot` case where the world instance
/// entity may not have a `ChildOf` back to the entity with `Outline`.
pub(crate) fn propagate_outline_on_scene_ready(
    ready: On<WorldInstanceReady>,
    outline_query: Query<&Outline>,
    mesh_query: Query<(), (With<Mesh3d>, Without<NoOutline>)>,
    barrier_query: Query<(), With<OutlineBarrier>>,
    children_query: Query<&Children>,
    mut commands: Commands,
) {
    let source = ready.entity;
    let Ok(outline) = outline_query.get(source) else {
        return;
    };
    if outline.group_source.is_some() {
        return;
    }

    let mut propagated = outline.clone();
    propagated.group_source = Some(source);

    for target in propagation_targets(source, &children_query, &barrier_query, &mesh_query) {
        commands.entity(target).try_insert((
            propagated.clone(),
            PropagatedOutlineOwnership::InheritedFrom(source),
        ));
    }
}

/// Retires only copies propagation inserted for this source, even after mesh
/// loss, reparenting or a newly added barrier. Rendering groups are independent
/// of ownership. The source itself never belongs to this retirement query.
pub(crate) fn remove_outline_from_descendants(
    removed: On<Remove<Outline>>,
    copies: Query<(Entity, &PropagatedOutlineOwnership)>,
    mut commands: Commands,
) {
    let source = removed.entity;
    if copies.contains(source) {
        return;
    }
    for (entity, ownership) in &copies {
        if entity != source && *ownership == PropagatedOutlineOwnership::InheritedFrom(source) {
            commands.queue(move |world: &mut World| {
                // A queued authored replacement releases its ownership before
                // this command runs, even if it uses the same rendering group.
                if world.get::<PropagatedOutlineOwnership>(entity)
                    == Some(&PropagatedOutlineOwnership::InheritedFrom(source))
                {
                    world
                        .entity_mut(entity)
                        .remove::<(Outline, PropagatedOutlineOwnership)>();
                }
            });
        }
    }
}

/// When a source `Outline` changes, restore missing descendant copies and update
/// existing copies it owns, independently of their rendering group. The `ParamSet` separates
/// the change-detection read from the descendant writes so mid-tree meshes
/// (which have `Children` themselves) sync too.
pub(crate) fn sync_propagated_outlines(
    mut outlines: ParamSet<(
        Query<(Entity, &Outline), (Changed<Outline>, With<Children>)>,
        Query<&mut Outline>,
    )>,
    ownership_query: Query<&PropagatedOutlineOwnership>,
    mesh_query: Query<(), (With<Mesh3d>, Without<NoOutline>)>,
    barrier_query: Query<(), With<OutlineBarrier>>,
    children_query: Query<&Children>,
    mut commands: Commands,
) {
    // Only sync outlines that are sources (no group_source means this is the original)
    let sources: Vec<(Entity, Outline)> = outlines
        .p0()
        .iter()
        .filter(|(_, outline)| outline.group_source.is_none())
        .map(|(source, outline)| {
            let mut propagated = outline.clone();
            propagated.group_source = Some(source);
            (source, propagated)
        })
        .collect();

    for (source, propagated) in sources {
        for target in propagation_targets(source, &children_query, &barrier_query, &mesh_query) {
            match outlines.p1().get_mut(target) {
                Ok(mut target_outline)
                    if ownership_query.get(target).is_ok_and(|ownership| {
                        *ownership == PropagatedOutlineOwnership::InheritedFrom(source)
                    }) =>
                {
                    *target_outline = propagated.clone();
                },
                Ok(_) => {},
                Err(_) => {
                    commands.entity(target).try_insert((
                        propagated.clone(),
                        PropagatedOutlineOwnership::InheritedFrom(source),
                    ));
                },
            }
        }
    }
}

#[cfg(test)]
#[allow(
    clippy::expect_used,
    reason = "tests should panic on unexpected values"
)]
mod tests {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/propagation/outline_retirement.rs"
    ));

    use bevy::ecs::system::RunSystemOnce;
    use bevy::prelude::Handle;
    use bevy::prelude::World;

    use super::*;

    const OUTLINE_WIDTH: f32 = 4.0;

    fn outline() -> Outline { Outline::jump_flood(OUTLINE_WIDTH).build() }

    fn world_with_observers() -> World {
        let mut world = World::new();
        world.add_observer(propagate_outline_to_descendants);
        world.add_observer(propagate_outline_on_child_added);
        world.add_observer(propagate_outline_on_mesh_added);
        world.add_observer(remove_outline_from_descendants);
        world
    }

    #[test]
    fn a_mesh_with_its_parent_walks_once() {
        let mut world = world_with_observers();
        let root = world.spawn(outline()).id();
        ANCESTOR_WALKS.set(0);
        let mesh = world.spawn((Mesh3d(Handle::default()), ChildOf(root))).id();
        world.flush();
        assert_eq!(ANCESTOR_WALKS.get(), 1);
        assert_eq!(
            world
                .get::<Outline>(mesh)
                .and_then(|outline| outline.group_source),
            Some(root)
        );
    }

    #[test]
    fn barrier_blocks_descendant_propagation() {
        let mut world = world_with_observers();
        let root = world.spawn_empty().id();
        let mesh = world.spawn((Mesh3d(Handle::default()), ChildOf(root))).id();
        let barrier = world.spawn((OutlineBarrier, ChildOf(root))).id();
        let barrier_mesh = world
            .spawn((Mesh3d(Handle::default()), ChildOf(barrier)))
            .id();

        world.entity_mut(root).insert(outline());

        assert!(world.entity(mesh).contains::<Outline>());
        assert!(!world.entity(barrier).contains::<Outline>());
        assert!(!world.entity(barrier_mesh).contains::<Outline>());
    }

    #[test]
    fn barrier_entity_sources_its_own_subtree() {
        let mut world = world_with_observers();
        let barrier = world.spawn(OutlineBarrier).id();
        let mesh = world
            .spawn((Mesh3d(Handle::default()), ChildOf(barrier)))
            .id();

        world.entity_mut(barrier).insert(outline());

        let propagated = world
            .entity(mesh)
            .get::<Outline>()
            .expect("barrier source propagates to its own subtree");
        assert_eq!(propagated.group_source, Some(barrier));
    }

    #[test]
    fn barrier_blocks_child_added_inheritance() {
        let mut world = world_with_observers();
        let root = world.spawn(outline()).id();
        let barrier = world.spawn((OutlineBarrier, ChildOf(root))).id();
        let late_mesh = world
            .spawn((Mesh3d(Handle::default()), ChildOf(barrier)))
            .id();

        assert!(!world.entity(late_mesh).contains::<Outline>());
    }

    #[test]
    fn barrier_blocks_mesh_added_inheritance() {
        let mut world = world_with_observers();
        let root = world.spawn(outline()).id();
        let barrier = world.spawn((OutlineBarrier, ChildOf(root))).id();
        let child = world.spawn(ChildOf(barrier)).id();

        world.entity_mut(child).insert(Mesh3d(Handle::default()));

        assert!(!world.entity(child).contains::<Outline>());
    }

    #[test]
    fn late_mesh_under_outlined_root_inherits() {
        let mut world = world_with_observers();
        let root = world.spawn(outline()).id();
        let late_mesh = world.spawn((Mesh3d(Handle::default()), ChildOf(root))).id();

        let propagated = world
            .entity(late_mesh)
            .get::<Outline>()
            .expect("late child mesh inherits the root outline");
        assert_eq!(propagated.group_source, Some(root));
    }

    #[test]
    fn sync_updates_mid_tree_mesh_and_preserves_other_groups() {
        let mut world = world_with_observers();
        let root = world.spawn_empty().id();
        // Mid-tree mesh: has children of its own, so the old `Without<Children>`
        // write query could never reach it.
        let mid_mesh = world.spawn((Mesh3d(Handle::default()), ChildOf(root))).id();
        let leaf_mesh = world
            .spawn((Mesh3d(Handle::default()), ChildOf(mid_mesh)))
            .id();
        let barrier = world.spawn((OutlineBarrier, ChildOf(root))).id();
        let barrier_mesh = world
            .spawn((Mesh3d(Handle::default()), ChildOf(barrier)))
            .id();

        world.entity_mut(root).insert(outline());
        world.entity_mut(barrier).insert(outline());

        let updated_width = OUTLINE_WIDTH * 2.0;
        world
            .entity_mut(root)
            .get_mut::<Outline>()
            .expect("root outline was just inserted")
            .width = updated_width;
        world
            .run_system_once(sync_propagated_outlines)
            .expect("sync system runs");

        let synced_width = |entity: Entity| {
            world
                .entity(entity)
                .get::<Outline>()
                .expect("entity has an outline")
                .width
        };
        assert!((synced_width(mid_mesh) - updated_width).abs() < f32::EPSILON);
        assert!((synced_width(leaf_mesh) - updated_width).abs() < f32::EPSILON);
        // The barrier's own propagated outline keeps its original width.
        assert!((synced_width(barrier_mesh) - OUTLINE_WIDTH).abs() < f32::EPSILON);
    }

    #[test]
    fn removal_cleans_up_propagated_copies_only() {
        let mut world = world_with_observers();
        let root = world.spawn_empty().id();
        let mesh = world.spawn((Mesh3d(Handle::default()), ChildOf(root))).id();
        let barrier = world.spawn((OutlineBarrier, ChildOf(root))).id();
        let barrier_mesh = world
            .spawn((Mesh3d(Handle::default()), ChildOf(barrier)))
            .id();

        world.entity_mut(root).insert(outline());
        world.entity_mut(barrier).insert(outline());
        world.entity_mut(root).remove::<Outline>();

        assert!(!world.entity(mesh).contains::<Outline>());
        // The barrier group's outlines are keyed to the barrier, not the root.
        assert!(world.entity(barrier).contains::<Outline>());
        assert!(world.entity(barrier_mesh).contains::<Outline>());
    }
}

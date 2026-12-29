/*
 * Copyright (C) 2022 Open Source Robotics Foundation
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 *
 */

use bevy::{
    ecs::{
        event::Events,
        hierarchy::ChildOf,
        system::{BoxedSystem, SystemParam, SystemState},
    },
    prelude::*,
};
use rmf_site_picking::Preview;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    error::Error,
    path::PathBuf,
    sync::Arc,
};
use thiserror::Error as ThisError;

use crate::{
    exit_confirmation::SiteChanged, occupancy::Grid, recency::RecencyRanking, site::*, ExportFormat,
};
use rmf_site_format::*;
use sdformat::yaserde;

#[derive(Event)]
pub struct SaveSite {
    pub site: Entity,
    pub to_location: PathBuf,
    pub format: ExportFormat,
}

#[derive(Debug, Clone)]
pub struct SavingArgs {
    /// ID of the site which is being saved.
    pub site: Entity,
}

/// The result of trying to save data for an extension.
pub type SavingResult<E> = Result<serde_json::Value, E>;

/// A system used to extend saving behavior which can generate a [`serde_json::Value`]
/// to serialize the data related to this extension that needs to be saved.
pub(crate) type SavingSystem =
    BoxedSystem<In<SavingArgs>, Result<serde_json::Value, Arc<dyn Error>>>;

// TODO(MXG): Change all these errors to use u32 SiteIDs instead of entities
#[derive(ThisError, Debug, Clone)]
pub enum SiteGenerationError {
    #[error("the specified entity [{0:?}] does not refer to a site")]
    InvalidSiteEntity(Entity),
    #[error("an object [{object:?}] has a reference to an anchor [{anchor:?}] that is not valid")]
    BrokenAnchorReference { object: Entity, anchor: Entity },
    #[error("an object [{object:?}] has a reference to a group [{group:?}] that is not valid")]
    BrokenAffiliation { object: Entity, group: Entity },
    #[error("an object has a reference to an empty group")]
    EmptyAffiliation(Entity),
    #[error("an object has a reference to a level that does not exist")]
    BrokenLevelReference(Entity),
    #[error("an object has a reference to a nav graph that does not exist")]
    BrokenNavGraphReference(Entity),
    #[error("an issue has a reference to an object that does not exist")]
    BrokenIssueReference(Entity),
    #[error("lift {0} is missing its anchor group")]
    BrokenLift(u32),
    #[error(
        "anchor {anchor:?} is being referenced for site {site:?} but does not belong to that site"
    )]
    InvalidAnchorReference { site: u32, anchor: u32 },
    #[error(
        "lift door {door:?} is referencing an anchor that does not belong to its lift {anchor:?}"
    )]
    InvalidLiftDoorReference { door: Entity, anchor: Entity },
    #[error("an object has a reference to a modifier that does not exist")]
    BrokenModifier(Entity),
    #[error("Extension [{extension}] encountered an error: {error}")]
    ExtensionError {
        extension: Arc<str>,
        error: Arc<dyn Error>,
    },
    #[error("A site element [{0:?}] is missing a site ID")]
    MissingSiteID(Entity),
}

/// This is used when a drawing is being edited to fix its parenting before we
/// attempt to save the site.
// TODO(@mxgrey): Remove this when we no longer need to de-parent drawings while
// editing them.
fn assemble_edited_drawing(world: &mut World) {
    let Some(c) = world.get_resource::<CurrentEditDrawing>().copied() else {
        return;
    };
    let Some(c) = c.target() else { return };
    let Ok(mut level) = world.get_entity_mut(c.level) else {
        return;
    };
    level.add_children(&[c.drawing]);
}

/// Revert the drawing back to the root so it can continue to be edited.
fn disassemble_edited_drawing(world: &mut World) {
    let Some(c) = world.get_resource::<CurrentEditDrawing>().copied() else {
        return;
    };
    let Some(c) = c.target() else { return };
    let Ok(mut level) = world.get_entity_mut(c.level) else {
        return;
    };
    level.remove_children(&[c.drawing]);
}

/// Look through all the elements that we will be saving and assign a SiteID
/// component to any elements that do not have one already.
fn assign_site_ids(world: &mut World, site: Entity) -> Result<(), SiteGenerationError> {
    let mut state: SystemState<(
        Query<
            Entity,
            (
                Or<(
                    With<Anchor>,
                    With<DoorType>,
                    With<DrawingMarker>,
                    With<FloorMarker>,
                    With<ZoneMarker>,
                    With<LightKind>,
                    With<ModelMarker>,
                    With<PhysicalCameraProperties>,
                    With<WallMarker>,
                )>,
                Without<Pending>,
            ),
        >,
        Query<Entity, (With<ModelMarker>, With<Group>)>,
        Query<Entity, (With<ModelMarker>, Without<Group>, Without<Preview>)>,
        Query<(Entity, &Affiliation<Entity>), With<ScenarioModifiers<Entity>>>,
        Query<Entity, (With<Task<Entity>>, Without<Pending>)>,
        Query<
            Entity,
            (
                Or<(
                    With<LaneMarker>,
                    With<LocationTags>,
                    With<NavGraphMarker>,
                    With<ZoneSetMarker>,
                )>,
                Without<Pending>,
            ),
        >,
        Query<Entity, (With<LevelElevation>, Without<Pending>)>,
        Query<Entity, (With<LiftCabin<Entity>>, Without<Pending>)>,
        Query<
            Entity,
            (
                Or<(
                    With<Anchor>,
                    With<FiducialMarker>,
                    With<MeasurementMarker>,
                    With<Group>,
                )>,
                Without<Pending>,
            ),
        >,
        Query<(), With<DrawingMarker>>,
        Query<&ChildCabinAnchorGroup>,
        Query<Entity, (With<Anchor>, Without<Pending>)>,
        Query<&SiteID>,
        Query<&Children>,
        AssignSiteID,
    )> = SystemState::new(world);

    let (
        level_children,
        model_descriptions,
        model_instances,
        scenarios,
        tasks,
        nav_graph_elements,
        levels,
        lifts,
        drawing_children,
        drawings,
        cabin_anchor_groups,
        cabin_anchor_group_children,
        site_ids,
        children,
        mut assign_site_ids,
    ) = state.get_mut(world);

    let mut new_entities = Vec::new();

    let site_children = match children.get(site) {
        Ok(children) => children,
        Err(_) => {
            // The site seems to have no children at all. That's suspicious but
            // not impossible if the site is completely empty. In that case
            // there is no need to assign any SiteIDs
            return Ok(());
        }
    };

    for site_child in site_children {
        if let Ok(level) = levels.get(*site_child) {
            if !site_ids.contains(level) {
                new_entities.push(level);
            }

            if let Ok(current_level_children) = children.get(level) {
                for child in current_level_children {
                    if level_children.contains(*child) {
                        if !site_ids.contains(*child) {
                            new_entities.push(*child);
                        }

                        if drawings.contains(*child) {
                            if let Ok(drawing_children) = children.get(*child) {
                                for drawing_child in drawing_children {
                                    if !site_ids.contains(*drawing_child) {
                                        new_entities.push(*drawing_child);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Ok(model_description) = model_descriptions.get(*site_child) {
            if !site_ids.contains(model_description) {
                new_entities.push(model_description);
            }
        }

        if let Ok(model_instance) = model_instances.get(*site_child) {
            if !site_ids.contains(model_instance) {
                new_entities.push(model_instance);
            }
        }

        if let Ok((scenario, _)) = scenarios.get(*site_child) {
            // Ensure root scenarios have the smallest Site_ID, since when deserializing, child scenarios would
            // require parent scenarios to already be spawned and have its parent entity
            let mut queue = vec![scenario];
            let mut target_scenario = scenario;
            while let Ok((e, target_parent)) = scenarios.get(target_scenario) {
                let Some(p) = target_parent.0 else {
                    break;
                };
                queue.push(e);
                target_scenario = p;
            }
            queue.reverse();

            while let Some(scenario) = queue.pop() {
                if !site_ids.contains(scenario) {
                    new_entities.push(scenario);
                }
            }
        }

        if let Ok(task) = tasks.get(*site_child) {
            if !site_ids.contains(task) {
                new_entities.push(task);
            }
        }

        if let Ok(e) = drawing_children.get(*site_child) {
            // Sites can contain anchors and fiducials but should not contain
            // measurements, so this query doesn't make perfect sense to use
            // here, but it shouldn't be harmful and it saves us from writing
            // yet another query.
            if !site_ids.contains(e) {
                new_entities.push(e);
            }
        }

        if let Ok(e) = nav_graph_elements.get(*site_child) {
            if !site_ids.contains(e) {
                new_entities.push(e);
            }
        }

        if let Ok(lift) = lifts.get(*site_child) {
            if let Ok(anchor_group) = cabin_anchor_groups.get(*site_child) {
                if let Ok(anchor_children) = children.get(**anchor_group) {
                    for anchor_child in anchor_children {
                        if let Ok(e) = cabin_anchor_group_children.get(*anchor_child) {
                            if !site_ids.contains(e) {
                                new_entities.push(e);
                            }
                        }
                    }
                }
            }
            if !site_ids.contains(lift) {
                new_entities.push(lift);
            }

            if let Ok(children) = children.get(lift) {
                for child in children {
                    if level_children.contains(*child) {
                        if !site_ids.contains(*child) {
                            new_entities.push(*child);
                        }
                    }
                }
            }
        }
    }

    let mut next_site_id = assign_site_ids
        .assign_for(site)
        .ok_or(SiteGenerationError::InvalidSiteEntity(site))?;
    for e in &new_entities {
        next_site_id.assign_to(*e);
    }

    state.apply(world);
    Ok(())
}

#[derive(SystemParam)]
pub struct AssignSiteID<'w, 's> {
    next: Query<'w, 's, &'static mut NextSiteID>,
    existing: Query<'w, 's, &'static SiteID>,
    commands: Commands<'w, 's>,
}

impl<'w, 's> AssignSiteID<'w, 's> {
    pub fn assign_for(&mut self, site: Entity) -> Option<SiteIDAssigner<'w, 's, '_>> {
        self.next.get_mut(site).ok().map(|next| SiteIDAssigner {
            next,
            existing: &self.existing,
            commands: &mut self.commands,
        })
    }
}

pub struct SiteIDAssigner<'w, 's, 'a> {
    next: Mut<'a, NextSiteID>,
    existing: &'a Query<'w, 's, &'static SiteID>,
    commands: &'a mut Commands<'w, 's>,
}

impl<'w, 's, 'a> SiteIDAssigner<'w, 's, 'a> {
    pub fn assign_to(&mut self, entity: Entity) -> u32 {
        if let Ok(id) = self.existing.get(entity) {
            // Skip the assignment if the entity already has a SiteID
            return id.0;
        }

        let n = **self.next;
        self.commands.entity(entity).insert(SiteID(n));
        **self.next += 1;
        return n;
    }
}

fn collect_site_anchors(world: &mut World, site: Entity) -> BTreeMap<u32, Anchor> {
    let mut state: SystemState<(
        Query<&Children>,
        Query<(&SiteID, &Anchor), Without<Pending>>,
    )> = SystemState::new(world);

    let mut site_anchors = BTreeMap::new();
    let (q_children, q_anchors) = state.get(world);
    if let Ok(children) = q_children.get(site) {
        for child in children {
            if let Ok((site_id, anchor)) = q_anchors.get(*child) {
                site_anchors.insert(site_id.0, anchor.clone());
            }
        }
    }

    site_anchors
}

fn generate_levels(
    world: &mut World,
    site: Entity,
) -> Result<BTreeMap<u32, Level>, SiteGenerationError> {
    let mut state: SystemState<(
        Query<&Children, With<NameOfSite>>,
        Query<(&Anchor, &SiteID)>,
        Query<&SiteID, With<Group>>,
        Query<
            (
                &Edge<Entity>,
                Option<&Original<Edge<Entity>>>,
                &NameInSite,
                &DoorType,
                &Bottom,
                &Top,
                &SiteID,
            ),
            Without<Pending>,
        >,
        Query<
            (
                &NameInSite,
                &AssetSource,
                &Pose,
                &PixelsPerMeter,
                &PreferredSemiTransparency,
                &SiteID,
                &Children,
            ),
            (With<DrawingMarker>, Without<Pending>),
        >,
        Query<
            (
                &Point<Entity>,
                Option<&Original<Point<Entity>>>,
                &Affiliation<Entity>,
                &SiteID,
            ),
            (With<FiducialMarker>, Without<Pending>),
        >,
        Query<
            (
                &Path<Entity>,
                Option<&Original<Path<Entity>>>,
                &Affiliation<Entity>,
                &PreferredSemiTransparency,
                &SiteID,
            ),
            (With<FloorMarker>, Without<Pending>),
        >,
        Query<
            (
                &Path<Entity>,
                Option<&Original<Path<Entity>>>,
                &NameInSite,
                &ZoneSets<Entity>,
                &SiteID,
            ),
            (With<ZoneMarker>, Without<Pending>),
        >,
        Query<&SiteID, With<ZoneSetMarker>>,
        Query<(&LightKind, &Pose, &SiteID)>,
        Query<
            (
                &Edge<Entity>,
                Option<&Original<Edge<Entity>>>,
                &Distance,
                &SiteID,
            ),
            (With<MeasurementMarker>, Without<Pending>),
        >,
        Query<(&NameInSite, &Pose, &PhysicalCameraProperties, &SiteID), Without<Pending>>,
        Query<
            (
                &Edge<Entity>,
                Option<&Original<Edge<Entity>>>,
                &Affiliation<Entity>,
                &SiteID,
                &Top,
                &Bottom,
            ),
            (With<WallMarker>, Without<Pending>),
        >,
        Query<
            (
                &NameInSite,
                &LevelElevation,
                &GlobalFloorVisibility,
                &GlobalDrawingVisibility,
                &SiteID,
                &Children,
                Option<&RecencyRanking<FloorMarker>>,
                Option<&RecencyRanking<DrawingMarker>>,
                Option<&RecencyRanking<ZoneMarker>>,
            ),
            Without<Pending>,
        >,
        Query<&SiteID>,
        Query<(&Pose, &NameInSite, &SiteID), With<UserCameraPoseMarker>>,
    )> = SystemState::new(world);

    let (
        q_site_children,
        q_anchors,
        q_groups,
        q_doors,
        q_drawings,
        q_fiducials,
        q_floors,
        q_zones,
        q_zone_sets,
        q_lights,
        q_measurements,
        q_physical_cameras,
        q_walls,
        q_levels,
        q_site_ids,
        q_user_camera_poses,
    ) = state.get(world);

    let get_anchor_id = |object, anchor| {
        let (_, site_id) = q_anchors
            .get(anchor)
            .map_err(|_| SiteGenerationError::BrokenAnchorReference { object, anchor })?;
        Ok(site_id.0)
    };

    let get_group_id = |object, group| {
        q_groups
            .get(group)
            .map(|id| id.0)
            .map_err(|_| SiteGenerationError::BrokenAffiliation { object, group })
    };

    let get_anchor_id_edge = |object, edge: &Edge<Entity>| {
        let left = get_anchor_id(object, edge.left())?;
        let right = get_anchor_id(object, edge.right())?;
        Ok(Edge::new(left, right))
    };

    let get_anchor_id_path = |object, entities: &Vec<Entity>| {
        let mut anchor_ids = Vec::new();
        anchor_ids.reserve(entities.len());
        for entity in entities {
            let id = get_anchor_id(object, *entity)?;
            anchor_ids.push(id);
        }
        Ok(Path(anchor_ids))
    };

    let mut levels = BTreeMap::new();
    if let Ok(site_children) = q_site_children.get(site) {
        for c in site_children.iter() {
            if let Ok((
                name,
                elevation,
                floor_vis,
                drawing_vis,
                level_id,
                level_children,
                floor_ranking,
                drawing_ranking,
                zone_ranking,
            )) = q_levels.get(c)
            {
                let mut level = Level::new(
                    LevelProperties {
                        name: name.clone(),
                        elevation: elevation.clone(),
                        global_floor_visibility: floor_vis.clone(),
                        global_drawing_visibility: drawing_vis.clone(),
                    },
                    RankingsInLevel {
                        floors: floor_ranking
                            .map(|r| r.to_u32(&q_site_ids))
                            .unwrap_or(Vec::new()),
                        drawings: drawing_ranking
                            .map(|r| r.to_u32(&q_site_ids))
                            .unwrap_or(Vec::new()),
                        zones: zone_ranking
                            .map(|r| r.to_u32(&q_site_ids))
                            .unwrap_or(Vec::new()),
                    },
                );
                for c in level_children.iter() {
                    if let Ok((anchor, id)) = q_anchors.get(c) {
                        level.anchors.insert(id.0, anchor.clone());
                    }
                    if let Ok((edge, o_edge, name, kind, bottom, top, id)) = q_doors.get(c) {
                        let edge = o_edge.map(|x| &x.0).unwrap_or(edge);
                        let anchors = get_anchor_id_edge(c, edge)?;
                        level.doors.insert(
                            id.0,
                            Door {
                                anchors,
                                name: name.clone(),
                                kind: kind.clone(),
                                bottom: *bottom,
                                top: *top,
                                marker: DoorMarker,
                            },
                        );
                    }
                    if let Ok((
                        name,
                        source,
                        pose,
                        pixels_per_meter,
                        preferred_alpha,
                        id,
                        children,
                    )) = q_drawings.get(c)
                    {
                        let mut measurements = BTreeMap::new();
                        let mut fiducials = BTreeMap::new();
                        let mut anchors = BTreeMap::new();
                        for e in children.iter() {
                            if let Ok((anchor, anchor_id)) = q_anchors.get(e) {
                                anchors.insert(anchor_id.0, anchor.clone());
                            }
                            if let Ok((edge, o_edge, distance, id)) = q_measurements.get(e) {
                                let edge = o_edge.map(|x| &x.0).unwrap_or(edge);
                                let anchors = get_anchor_id_edge(e, edge)?;
                                measurements.insert(
                                    id.0,
                                    Measurement {
                                        anchors,
                                        distance: distance.clone(),
                                        marker: MeasurementMarker,
                                    },
                                );
                            }
                            if let Ok((point, o_point, affiliation, id)) = q_fiducials.get(e) {
                                let point = o_point.map(|x| &x.0).unwrap_or(point);
                                let anchor = Point(get_anchor_id(e, point.0)?);
                                let affiliation = if let Affiliation(Some(a)) = affiliation {
                                    Affiliation(Some(get_group_id(e, *a)?))
                                } else {
                                    Affiliation(None)
                                };
                                fiducials.insert(
                                    id.0,
                                    Fiducial {
                                        anchor,
                                        affiliation,
                                        marker: FiducialMarker,
                                    },
                                );
                            }
                        }
                        level.drawings.insert(
                            id.0,
                            Drawing {
                                properties: DrawingProperties {
                                    name: name.clone(),
                                    source: source.clone(),
                                    pose: pose.clone(),
                                    pixels_per_meter: pixels_per_meter.clone(),
                                    preferred_semi_transparency: preferred_alpha.clone(),
                                },
                                anchors,
                                fiducials,
                                measurements,
                            },
                        );
                    }
                    if let Ok((path, o_path, texture, preferred_alpha, id)) = q_floors.get(c) {
                        let path = o_path.map(|x| &x.0).unwrap_or(path);
                        let anchors = get_anchor_id_path(c, &path)?;
                        let texture = if let Affiliation(Some(e)) = texture {
                            Affiliation(Some(get_group_id(c, *e)?))
                        } else {
                            Affiliation(None)
                        };

                        level.floors.insert(
                            id.0,
                            Floor {
                                anchors,
                                texture,
                                preferred_semi_transparency: preferred_alpha.clone(),
                                marker: FloorMarker,
                            },
                        );
                    }
                    if let Ok((path, original, name, sets, id)) = q_zones.get(c) {
                        let path = original.map(|p| &p.0).unwrap_or(path);
                        level.zones.insert(
                            id.0,
                            Zone {
                                marker: ZoneMarker,
                                anchors: get_anchor_id_path(c, &path.0)?,
                                name: name.clone(),
                                sets: ZoneSets(
                                    sets.0
                                        .iter()
                                        .map(|set| {
                                            q_zone_sets.get(*set).map(|id| id.0).map_err(|_| {
                                                SiteGenerationError::BrokenAffiliation {
                                                    object: c,
                                                    group: *set,
                                                }
                                            })
                                        })
                                        .collect::<Result<_, _>>()?,
                                ),
                            },
                        );
                    }
                    if let Ok((kind, pose, id)) = q_lights.get(c) {
                        level.lights.insert(
                            id.0,
                            Light {
                                pose: pose.clone(),
                                kind: kind.clone(),
                            },
                        );
                    }
                    if let Ok((name, pose, properties, id)) = q_physical_cameras.get(c) {
                        level.physical_cameras.insert(
                            id.0,
                            PhysicalCamera {
                                name: name.clone(),
                                pose: pose.clone(),
                                properties: properties.clone(),
                                previewable: PreviewableMarker,
                            },
                        );
                    }
                    if let Ok((edge, o_edge, texture, id, height, bottom)) = q_walls.get(c) {
                        let edge = o_edge.map(|x| &x.0).unwrap_or(edge);
                        let anchors = get_anchor_id_edge(c, edge)?;
                        let texture = if let Affiliation(Some(e)) = texture {
                            Affiliation(Some(get_group_id(c, *e)?))
                        } else {
                            Affiliation(None)
                        };

                        level.walls.insert(
                            id.0,
                            Wall {
                                anchors,
                                texture,
                                top: *height,
                                bottom: *bottom,
                                marker: WallMarker,
                            },
                        );
                    }
                    if let Ok((pose, name, id)) = q_user_camera_poses.get(c) {
                        level.user_camera_poses.insert(
                            id.0,
                            UserCameraPose {
                                name: name.clone(),
                                pose: pose.clone(),
                                marker: UserCameraPoseMarker,
                            },
                        );
                    }
                }
                level
                    .rankings
                    .zones
                    .retain(|id| level.zones.contains_key(id));
                levels.insert(level_id.0, level);
            }
        }
    }
    return Ok(levels);
}

type QueryLift<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static NameInSite,
        &'static Edge<Entity>,
        Option<&'static Original<Edge<Entity>>>,
        &'static LiftCabin<Entity>,
        &'static IsStatic,
        &'static InitialLevel<Entity>,
        &'static SiteID,
        &'static ChildOf,
    ),
    Without<Pending>,
>;

fn generate_lifts(
    world: &mut World,
    site: Entity,
) -> Result<BTreeMap<u32, Lift<u32>>, SiteGenerationError> {
    let mut state: SystemState<(
        Query<(&SiteID, &Anchor), Without<Pending>>,
        QueryLiftDoor,
        Query<&SiteID, (With<LevelElevation>, Without<Pending>)>,
        QueryLift,
        Query<Entity, With<CabinAnchorGroup>>,
        Query<&ChildOf, Without<Pending>>,
        Query<&Children>,
        Query<&SiteID>,
    )> = SystemState::new(world);

    let (
        q_anchors,
        q_doors,
        q_levels,
        q_lifts,
        q_cabin_anchor_groups,
        q_child_of,
        q_children,
        q_site_id,
    ) = state.get(world);

    let mut lifts = BTreeMap::new();

    let get_anchor_id = |object, anchor| {
        let (site_id, _) = q_anchors
            .get(anchor)
            .map_err(|_| SiteGenerationError::BrokenAnchorReference { object, anchor })?;
        Ok(site_id.0)
    };

    let get_level_id = |entity| -> Result<u32, SiteGenerationError> {
        let site_id = q_levels
            .get(entity)
            .map_err(|_| SiteGenerationError::BrokenLevelReference(entity))?;
        Ok(site_id.0)
    };

    let get_anchor_id_edge = |object, edge: &Edge<Entity>| {
        let left = get_anchor_id(object, edge.left())?;
        let right = get_anchor_id(object, edge.right())?;
        Ok(Edge::new(left, right))
    };

    let confirm_entity_parent = |intended_parent, child| {
        if let Ok(actual_parent) = q_child_of.get(child) {
            if actual_parent.parent() == intended_parent {
                return true;
            }
        }

        return false;
    };

    let validate_site_anchor = |anchor| {
        if confirm_entity_parent(site, anchor) {
            return Ok(());
        }

        Err(SiteGenerationError::InvalidAnchorReference {
            site: q_site_id.get(site).unwrap().0,
            anchor: q_site_id.get(anchor).unwrap().0,
        })
    };

    let validate_site_anchors = |edge: &Edge<Entity>| {
        validate_site_anchor(edge.left())?;
        validate_site_anchor(edge.right())?;
        Ok(())
    };

    for (lift_entity, name, edge, o_edge, cabin, is_static, initial_level, id, child_of) in &q_lifts
    {
        if child_of.parent() != site {
            continue;
        }

        // TODO(MXG): Clean up this spaghetti
        let anchor_group_entity = match match q_children.get(lift_entity) {
            Ok(children) => children,
            Err(_) => return Err(SiteGenerationError::BrokenLift(id.0)),
        }
        .iter()
        .find(|c| q_cabin_anchor_groups.contains(*c))
        {
            Some(c) => c,
            None => return Err(SiteGenerationError::BrokenLift(id.0)),
        };

        let edge = o_edge.map(|x| &x.0).unwrap_or(edge);
        validate_site_anchors(edge)?;

        let validate_level_door_anchor = |door: Entity, anchor: Entity| {
            if confirm_entity_parent(anchor_group_entity, anchor) {
                return Ok(());
            }

            Err(SiteGenerationError::InvalidLiftDoorReference { door, anchor })
        };

        let validate_level_door_anchors = |door: Entity, edge: &Edge<Entity>| {
            validate_level_door_anchor(door, edge.left())?;
            validate_level_door_anchor(door, edge.right())?;
            get_anchor_id_edge(door, edge)
        };

        let mut cabin_anchors = BTreeMap::new();
        let mut cabin_doors = BTreeMap::new();
        if let Ok(children) = q_children.get(lift_entity) {
            for child in children {
                if let Ok(anchor_group) = q_cabin_anchor_groups.get(*child) {
                    if let Ok(anchor_children) = q_children.get(anchor_group) {
                        for anchor_child in anchor_children {
                            if let Ok((site_id, anchor)) = q_anchors.get(*anchor_child) {
                                cabin_anchors.insert(site_id.0, anchor.clone());
                            }
                        }
                    }
                }

                if let Ok((site_id, door_type, edge, o_edge, visits)) = q_doors.get(*child) {
                    let edge = o_edge.map(|x| &x.0).unwrap_or(edge);
                    cabin_doors.insert(
                        site_id.0,
                        LiftCabinDoor {
                            kind: door_type.clone(),
                            reference_anchors: validate_level_door_anchors(*child, edge)?,
                            visits: LevelVisits(
                                visits
                                    .iter()
                                    .map(|level| get_level_id(*level))
                                    .collect::<Result<_, _>>()?,
                            ),
                            marker: Default::default(),
                        },
                    );
                }
            }
        }

        let reference_anchors = get_anchor_id_edge(lift_entity, edge)?;
        lifts.insert(
            id.0,
            Lift {
                cabin_doors,
                properties: LiftProperties {
                    name: name.clone(),
                    reference_anchors,
                    cabin: cabin.to_u32(&q_doors),
                    is_static: is_static.clone(),
                    initial_level: InitialLevel(
                        initial_level
                            .0
                            .map_or(Ok(None), |level| get_level_id(level).map(|id| Some(id)))?,
                    ),
                },
                cabin_anchors,
            },
        );
    }

    return Ok(lifts);
}

fn generate_fiducials(
    world: &mut World,
    parent: Entity,
) -> Result<BTreeMap<u32, Fiducial<u32>>, SiteGenerationError> {
    let mut state: SystemState<(
        Query<&SiteID, (With<Anchor>, Without<Pending>)>,
        Query<&SiteID, (With<Group>, Without<Pending>)>,
        Query<
            (&Point<Entity>, &Affiliation<Entity>, &SiteID),
            (With<FiducialMarker>, Without<Pending>),
        >,
        Query<&Children>,
    )> = SystemState::new(world);

    let (q_anchor_ids, q_group_ids, q_fiducials, q_children) = state.get(world);

    let Ok(children) = q_children.get(parent) else {
        return Ok(BTreeMap::new());
    };

    let mut fiducials = BTreeMap::new();
    for child in children {
        let Ok((point, affiliation, site_id)) = q_fiducials.get(*child) else {
            continue;
        };
        let anchor = q_anchor_ids
            .get(point.0)
            .map_err(|_| SiteGenerationError::BrokenAnchorReference {
                object: *child,
                anchor: point.0,
            })?
            .0;
        let anchor = Point(anchor);
        let affiliation = if let Some(e) = affiliation.0 {
            let group_id = q_group_ids
                .get(e)
                .map_err(|_| SiteGenerationError::BrokenAffiliation {
                    object: *child,
                    group: e,
                })?
                .0;
            Affiliation(Some(group_id))
        } else {
            Affiliation(None)
        };

        fiducials.insert(
            site_id.0,
            Fiducial {
                anchor,
                affiliation,
                marker: Default::default(),
            },
        );
    }

    Ok(fiducials)
}

fn generate_fiducial_groups(
    world: &mut World,
    parent: Entity,
) -> Result<BTreeMap<u32, FiducialGroup>, SiteGenerationError> {
    let mut state: SystemState<(
        Query<(&NameInSite, &SiteID), (With<Group>, With<FiducialMarker>)>,
        Query<&Children>,
    )> = SystemState::new(world);

    let (q_groups, q_children) = state.get(world);

    let Ok(children) = q_children.get(parent) else {
        return Ok(BTreeMap::new());
    };

    let mut fiducial_groups = BTreeMap::new();
    for child in children {
        let Ok((name, site_id)) = q_groups.get(*child) else {
            continue;
        };
        fiducial_groups.insert(site_id.0, FiducialGroup::new(name.clone()));
    }

    Ok(fiducial_groups)
}

fn generate_texture_groups(
    world: &mut World,
    parent: Entity,
) -> Result<BTreeMap<u32, TextureGroup>, SiteGenerationError> {
    let mut state: SystemState<(
        Query<(&NameInSite, &Texture, &SiteID), With<Group>>,
        Query<&Children>,
    )> = SystemState::new(world);

    let (q_groups, q_children) = state.get(world);

    let Ok(children) = q_children.get(parent) else {
        return Ok(BTreeMap::new());
    };

    let mut texture_groups = BTreeMap::new();
    for child in children {
        let Ok((name, texture, site_id)) = q_groups.get(*child) else {
            continue;
        };
        texture_groups.insert(
            site_id.0,
            TextureGroup {
                name: name.clone(),
                texture: texture.clone(),
                group: Default::default(),
            },
        );
    }

    Ok(texture_groups)
}

fn generate_nav_graphs(
    world: &mut World,
    site: Entity,
) -> Result<BTreeMap<u32, NavGraph>, SiteGenerationError> {
    let mut state: SystemState<
        Query<
            (&NameInSite, &DisplayColor, &SiteID, &ChildOf),
            (With<NavGraphMarker>, Without<Pending>),
        >,
    > = SystemState::new(world);

    let q_nav_graphs = state.get(world);

    let mut nav_graphs = BTreeMap::new();
    for (name, color, id, child_of) in &q_nav_graphs {
        if child_of.parent() != site {
            continue;
        }

        nav_graphs.insert(
            id.0,
            NavGraph {
                name: name.clone(),
                color: color.clone(),
                marker: Default::default(),
            },
        );
    }

    return Ok(nav_graphs);
}

fn generate_mutex_groups(
    world: &mut World,
    parent: Entity,
) -> Result<BTreeMap<u32, MutexGroup>, SiteGenerationError> {
    let mut state: SystemState<(
        Query<(&NameInSite, &SiteID), (With<Group>, With<MutexMarker>)>,
        Query<&Children>,
    )> = SystemState::new(world);

    let (q_groups, q_children) = state.get(world);

    let Ok(children) = q_children.get(parent) else {
        return Ok(BTreeMap::new());
    };

    let mut mutex_groups = BTreeMap::new();
    for child in children {
        let Ok((name, site_id)) = q_groups.get(*child) else {
            continue;
        };
        mutex_groups.insert(site_id.0, MutexGroup::new(name.clone()));
    }

    Ok(mutex_groups)
}

fn generate_lanes(
    world: &mut World,
    site: Entity,
) -> Result<BTreeMap<u32, Lane<u32>>, SiteGenerationError> {
    let mut state: SystemState<(
        Query<
            (
                Entity,
                &Edge<Entity>,
                Option<&Original<Edge<Entity>>>,
                &Motion,
                &ReverseLane,
                &Affiliation<Entity>,
                &AssociatedGraphs<Entity>,
                &SiteID,
                &ChildOf,
            ),
            (With<LaneMarker>, Without<Pending>),
        >,
        Query<&SiteID, With<NavGraphMarker>>,
        Query<&SiteID, With<Anchor>>,
        Query<&SiteID, (With<Group>, Without<Pending>)>,
    )> = SystemState::new(world);

    let (q_lanes, q_nav_graphs, q_anchors, q_group_ids) = state.get(world);

    let get_anchor_id = |object, anchor| {
        let site_id = q_anchors
            .get(anchor)
            .map_err(|_| SiteGenerationError::BrokenAnchorReference { object, anchor })?;
        Ok(site_id.0)
    };

    let get_anchor_id_edge = |object, edge: &Edge<Entity>| {
        let left = get_anchor_id(object, edge.left())?;
        let right = get_anchor_id(object, edge.right())?;
        Ok(Edge::new(left, right))
    };

    let mut lanes = BTreeMap::new();
    for (e, edge, o_edge, forward, reverse, affiliation, graphs, lane_id, child_of) in &q_lanes {
        if child_of.parent() != site {
            continue;
        }

        let edge = o_edge.map(|x| &x.0).unwrap_or(edge);
        let edge = get_anchor_id_edge(e, edge)?;
        let graphs = graphs
            .to_u32(&q_nav_graphs)
            .map_err(|e| SiteGenerationError::BrokenNavGraphReference(e))?;

        let mutex = if let Some(group) = affiliation.0 {
            let group_id = q_group_ids
                .get(group)
                .map_err(|_| SiteGenerationError::BrokenAffiliation { object: e, group })?
                .0;
            Affiliation(Some(group_id))
        } else {
            Affiliation(None)
        };

        lanes.insert(
            lane_id.0,
            Lane {
                anchors: edge.clone(),
                forward: forward.clone(),
                reverse: reverse.clone(),
                mutex,
                graphs,
                marker: LaneMarker,
            },
        );
    }

    Ok(lanes)
}

fn generate_locations(
    world: &mut World,
    site: Entity,
) -> Result<BTreeMap<u32, Location<u32>>, SiteGenerationError> {
    let mut state: SystemState<(
        Query<
            (
                Entity,
                &Point<Entity>,
                Option<&Original<Point<Entity>>>,
                &LocationTags,
                &NameInSite,
                &Affiliation<Entity>,
                &AssociatedGraphs<Entity>,
                &SiteID,
                &ChildOf,
            ),
            Without<Pending>,
        >,
        Query<&SiteID, With<NavGraphMarker>>,
        Query<&SiteID, With<Anchor>>,
        Query<&SiteID, (With<Group>, With<MutexMarker>)>,
    )> = SystemState::new(world);

    let (q_locations, q_nav_graphs, q_anchors, q_mutex_groups) = state.get(world);

    let get_anchor_id = |object, anchor| {
        let site_id = q_anchors
            .get(anchor)
            .map_err(|_| SiteGenerationError::BrokenAnchorReference { object, anchor })?;
        Ok(site_id.0)
    };

    let mut locations = BTreeMap::new();
    for (e, point, o_point, tags, name, mutex, graphs, location_id, child_of) in &q_locations {
        if child_of.parent() != site {
            continue;
        }

        let point = o_point.map(|x| &x.0).unwrap_or(point);
        let point = get_anchor_id(e, point.0)?;
        let graphs = graphs
            .to_u32(&q_nav_graphs)
            .map_err(|e| SiteGenerationError::BrokenNavGraphReference(e))?;
        let mutex = if let Some(mutex_group) = mutex.0 {
            let mutex_group_id = q_mutex_groups.get(mutex_group).map_err(|_| {
                SiteGenerationError::BrokenAffiliation {
                    object: e,
                    group: mutex_group,
                }
            })?;
            Affiliation(Some(mutex_group_id.0))
        } else {
            Affiliation(None)
        };

        locations.insert(
            location_id.0,
            Location {
                anchor: Point(point),
                tags: tags.clone(),
                name: name.clone(),
                mutex,
                graphs,
            },
        );
    }

    Ok(locations)
}

fn generate_graph_rankings(
    world: &mut World,
    site: Entity,
) -> Result<Vec<u32>, SiteGenerationError> {
    let mut state: SystemState<(Query<&RecencyRanking<NavGraphMarker>>, Query<&SiteID>)> =
        SystemState::new(world);

    let (rankings, site_id) = state.get(world);
    let ranking = match rankings.get(site) {
        Ok(r) => r,
        Err(_) => return Ok(Vec::new()),
    };

    ranking
        .entities()
        .iter()
        .map(|e| {
            site_id
                .get(*e)
                .map(|s| s.0)
                .map_err(|_| SiteGenerationError::BrokenNavGraphReference(*e))
        })
        .collect()
}

fn generate_site_properties(
    world: &mut World,
    site: Entity,
) -> Result<SiteProperties<u32>, SiteGenerationError> {
    let mut state: SystemState<(
        Query<(
            &NameOfSite,
            &FilteredIssues<Entity>,
            &FilteredIssueKinds,
            &GeographicComponent,
            &SiteExtensionSettings,
            &BaseSdf,
        )>,
        Query<&SiteID>,
    )> = SystemState::new(world);

    let (q_properties, q_ids) = state.get(world);

    let Ok((name, issues, issue_kinds, geographic_offset, extension_settings, base_sdf)) =
        q_properties.get(site)
    else {
        return Err(SiteGenerationError::InvalidSiteEntity(site));
    };

    let mut converted_issues = BTreeSet::new();
    for issue in issues.iter() {
        let mut entities = BTreeSet::new();
        for e in issue.entities.iter() {
            let id = q_ids
                .get(*e)
                .map_err(|_| SiteGenerationError::BrokenIssueReference(*e))?;
            entities.insert(**id);
        }
        converted_issues.insert(IssueKey {
            entities,
            kind: issue.kind.clone(),
        });
    }

    Ok(SiteProperties {
        name: name.clone(),
        geographic_offset: geographic_offset.clone(),
        filtered_issues: FilteredIssues(converted_issues),
        filtered_issue_kinds: issue_kinds.clone(),
        extension_settings: extension_settings.clone(),
        base_sdf: base_sdf.clone(),
    })
}

fn migrate_relative_paths(
    site: Entity,
    new_path: &PathBuf,
    world: &mut World,
    // In((new_path, site)): In<(&PathBuf, Entity)>,
    // mut assets: Query<(Entity, &mut AssetSource)>,
    // mut default_files: Query<&mut DefaultFile>,
    // mut commands: Commands,
    // child_of: Query<&ChildOf>,
) {
    let old_path = if let Some(mut default_file) = world.get_mut::<DefaultFile>(site) {
        let old_path = default_file.0.clone();
        default_file.0 = new_path.clone();
        old_path
    } else {
        world.entity_mut(site).insert(DefaultFile(new_path.clone()));
        // If there was not already a default file then there is no way to
        // migrate relative paths because they had no reference path to actually
        // be relative to.
        return;
    };

    if let Some(mut base_sdf) = world.get_mut::<BaseSdf>(site) {
        if let BaseSdf::File(asset_path) = &mut *base_sdf {
            if !asset_path.as_os_str().is_empty()
                && !asset_path.to_string_lossy().trim().is_empty()
                && asset_path.is_relative()
            {
                if let Some(new_parent) = new_path.parent() {
                    if let Some(migrated) =
                        pathdiff::diff_paths(old_path.with_file_name(&asset_path), new_parent)
                    {
                        *asset_path = migrated;
                    }
                }
            }
        }
    }

    let mut state: SystemState<(Query<(Entity, &mut AssetSource)>, Query<&ChildOf>)> =
        SystemState::new(world);

    let (mut assets, child_of) = state.get_mut(world);

    for (mut e, mut source) in &mut assets {
        let asset_entity = e;
        if !source.is_local_relative() {
            continue;
        }

        loop {
            if e == site {
                if source.migrate_relative_path(&old_path, new_path).is_err() {
                    error!(
                        "Failed to migrate relative path for {asset_entity:?}: {:?}",
                        *source,
                    );
                    break;
                }
            }

            if let Ok(child_of) = child_of.get(e) {
                e = child_of.parent();
            } else {
                break;
            }
        }
    }
}

fn generate_model_descriptions(
    site: Entity,
    world: &mut World,
) -> Result<BTreeMap<u32, ModelDescriptionBundle>, SiteGenerationError> {
    let mut state: SystemState<(
        Query<
            (
                &SiteID,
                &NameInSite,
                &ModelProperty<AssetSource>,
                &ModelProperty<IsStatic>,
                Option<&ModelProperty<KnownObstacle>>,
                &ModelProperty<Scale>,
            ),
            (With<ModelMarker>, With<Group>, Without<Pending>),
        >,
        Query<&Children>,
    )> = SystemState::new(world);
    let (model_descriptions, children) = state.get(world);

    let mut res = BTreeMap::<u32, ModelDescriptionBundle>::new();
    if let Ok(children) = children.get(site) {
        for child in children.iter() {
            if let Ok((site_id, name, source, is_static, is_base_occupancy_grid, scale)) =
                model_descriptions.get(child)
            {
                let desc_bundle = ModelDescriptionBundle {
                    name: name.clone(),
                    source: source.clone(),
                    is_static: is_static.clone(),
                    known_obstacle: is_base_occupancy_grid.cloned().unwrap_or_default(),
                    scale: scale.clone(),
                    ..Default::default()
                };
                res.insert(site_id.0, desc_bundle);
            }
        }
    }
    Ok(res)
}

fn generate_robots(
    site: Entity,
    world: &mut World,
) -> Result<BTreeMap<u32, Robot>, SiteGenerationError> {
    let mut state: SystemState<(
        Query<(&SiteID, &ModelProperty<Robot>), (With<ModelMarker>, With<Group>, Without<Pending>)>,
        Query<&Children>,
    )> = SystemState::new(world);
    let (robots, children) = state.get(world);

    let mut res = BTreeMap::<u32, Robot>::new();
    if let Ok(children) = children.get(site) {
        for child in children.iter() {
            if let Ok((site_id, robot_property)) = robots.get(child) {
                let mut robot = robot_property.0.clone();
                // Remove any invalid properties
                robot.properties.retain(|k, _| !k.is_empty());
                res.insert(site_id.0, robot);
            }
        }
    }
    Ok(res)
}

fn generate_model_instances(
    site: Entity,
    world: &mut World,
) -> Result<BTreeMap<u32, Parented<u32, ModelInstance<u32>>>, SiteGenerationError> {
    let mut state: SystemState<(
        Query<(&SiteID, &ExportWith), (With<ModelMarker>, With<Group>, Without<Pending>)>,
        Query<
            (Entity, &SiteID, &NameInSite, &Pose, &Affiliation<Entity>),
            (With<ModelMarker>, Without<Group>, Without<Pending>),
        >,
        Query<(Entity, &SiteID), With<LevelElevation>>,
        Query<&ChildOf>,
    )> = SystemState::new(world);
    let (model_descriptions, model_instances, levels, child_of) = state.get(world);

    let mut site_levels_ids = HashMap::<Entity, u32>::new();
    for (level_entity, site_id) in levels.iter() {
        if child_of
            .get(level_entity)
            .is_ok_and(|co| co.parent() == site)
        {
            site_levels_ids.insert(level_entity, site_id.0);
        }
    }
    // Store model instance data in a HashMap for later access with mutable World
    let mut model_instances_data = HashMap::<
        Entity,
        (
            SiteID,
            NameInSite,
            Pose,
            u32,
            Option<SiteID>,
            HashMap<String, serde_json::Value>,
        ),
    >::new();
    for (instance_entity, instance_id, instance_name, instance_pose, instance_affiliation) in
        model_instances.iter()
    {
        let Some(level_id) = child_of
            .get(instance_entity)
            .ok()
            .map(|co| site_levels_ids.get(&co.parent()).copied())
            .flatten()
        else {
            error!("Unable to find parent for instance [{}]", instance_name.0);
            continue;
        };
        let (description_id, description_export) = instance_affiliation
            .0
            .and_then(|e| model_descriptions.get(e).ok())
            .unzip();

        model_instances_data.insert(
            instance_entity,
            (
                instance_id.clone(),
                instance_name.clone(),
                instance_pose.clone(),
                level_id.clone(),
                description_id.cloned(),
                description_export
                    .map(|e| e.0.clone())
                    .unwrap_or(HashMap::new()),
            ),
        );
    }

    let mut res = BTreeMap::<u32, Parented<u32, ModelInstance<u32>>>::new();
    for (entity, (id, name, pose, level_id, description_id, description_export)) in
        model_instances_data.iter()
    {
        let mut export_data = HashMap::<String, sdformat::XmlElement>::new();
        for (label, value) in description_export.iter() {
            if let Some(data) = world
                .resource_scope::<ExportHandlers, Option<sdformat::XmlElement>>(
                    move |world, mut export_handlers| {
                        if let Some(export_handler) = export_handlers.get_mut(label) {
                            export_handler.export(*entity, value.clone(), world)
                        } else {
                            None
                        }
                    },
                )
            {
                export_data.insert(label.clone(), data);
            }
        }
        let model_instance = ModelInstance::<u32> {
            name: name.clone(),
            pose: pose.clone(),
            description: Affiliation(description_id.map(|d| d.0)),
            export_data: ExportData(export_data),
            ..Default::default()
        };
        res.insert(
            id.0,
            Parented {
                parent: *level_id,
                bundle: model_instance,
            },
        );
    }
    Ok(res)
}

fn generate_scenarios(
    site: Entity,
    world: &mut World,
) -> Result<BTreeMap<u32, Scenario<u32>>, SiteGenerationError> {
    let mut state: SystemState<(
        Query<(
            Entity,
            &ScenarioModifiers<Entity>,
            &NameInSite,
            &SiteID,
            &Affiliation<Entity>,
        )>,
        Query<&SiteID, Without<Pending>>,
        Query<
            (
                Option<&Modifier<Pose>>,
                Option<&Modifier<Inclusion>>,
                Option<&Modifier<OnLevel<Entity>>>,
            ),
            With<Affiliation<Entity>>,
        >,
        Query<
            (Option<&Modifier<Inclusion>>, Option<&Modifier<TaskParams>>),
            With<Affiliation<Entity>>,
        >,
        Query<&Children>,
    )> = SystemState::new(world);
    let (scenarios, site_id, instance_modifiers, task_modifiers, children) = state.get(world);
    let mut res = BTreeMap::<u32, Scenario<u32>>::new();

    if let Ok(site_children) = children.get(site) {
        for site_child in site_children.iter() {
            if let Ok((entity, ..)) = scenarios.get(site_child) {
                let mut queue = vec![entity];

                while let Some(scenario) = queue.pop() {
                    if let Ok((_, scenario_modifiers, name, scenario_id, parent_scenario)) =
                        scenarios.get(scenario)
                    {
                        res.insert(
                            scenario_id.0,
                            Scenario {
                                instances: scenario_modifiers
                                    .iter()
                                    .filter_map(|(e_element, e_modifier)| {
                                        let Ok((pose, inclusion, on_level)) =
                                            instance_modifiers.get(*e_modifier)
                                        else {
                                            return Some(Err(SiteGenerationError::BrokenModifier(
                                                *e_modifier,
                                            )));
                                        };

                                        let on_level = match on_level
                                            .map(|l| **l)
                                            .and_then(|level| level.0)
                                        {
                                            Some(e) => Some({
                                                match site_id.get(e) {
                                                    Ok(id) => id.0,
                                                    Err(_) => return Some(Err(SiteGenerationError::BrokenLevelReference(e))),
                                                }
                                            }),
                                            None => None,
                                        };

                                        let modifier = InstanceModifier {
                                            pose: pose.map(|p| **p),
                                            inclusion: inclusion.map(|i| **i),
                                            on_level,
                                        };

                                        if modifier.is_default() {
                                            return None;
                                        }

                                        // Currently sub-assets such as visual and collision geometries
                                        // are automatically being assigned pose and inclusion modifiers
                                        // but we do not allow those to change, and we do not save them.
                                        // Those sub-assets do not have their own Site IDs, so we filter
                                        // them out here.
                                        //
                                        // TODO(@mxgrey): Figure out a setup that will prevent sub-assets
                                        // from having modifiers at all.
                                        let element_id =
                                            site_id.get(*e_element).map(|id| id.0).ok()?;

                                        Some(Ok((element_id, modifier)))
                                    })
                                    .collect::<Result<_, _>>()?,
                                tasks: scenario_modifiers
                                    .iter()
                                    .filter_map(|(e_element, e_modifier)| {
                                        let Ok((inclusion, task_params)) =
                                            task_modifiers.get(*e_modifier)
                                        else {
                                            return Some(Err(SiteGenerationError::BrokenModifier(
                                                *e_modifier,
                                            )));
                                        };

                                        if task_params.is_none() {
                                            // This is not a task modifier
                                            return None;
                                        }

                                        let modifier = TaskModifier {
                                            inclusion: inclusion.map(|i| **i),
                                            params: task_params.map(|p| (**p).clone()),
                                        };

                                        let Ok(id) = site_id.get(*e_element).map(|id| id.0) else {
                                            // Every task element must have a Site ID. If it is
                                            // missing, that implies an error has occurred.
                                            return Some(Err(SiteGenerationError::MissingSiteID(
                                                *e_element,
                                            )));
                                        };

                                        Some(Ok((id, modifier)))
                                    })
                                    .collect::<Result<_, _>>()?,
                                properties: ScenarioBundle {
                                    name: name.clone(),
                                    parent_scenario: match parent_scenario.0 {
                                        Some(parent) => {
                                            let parent_id = scenarios
                                                .get(parent)
                                                .map(|(_, _, _, id, _)| id.0)
                                                .map_err(|_| {
                                                    SiteGenerationError::MissingSiteID(parent)
                                                })?;
                                            Affiliation(Some(parent_id))
                                        }
                                        None => Affiliation(None),
                                    },
                                    // ScenarioModifiers are not serialized
                                    scenario_modifiers: ScenarioModifiers::default(),
                                },
                            },
                        );
                    }
                }
            }
        }
    }
    info!("Added scenarios: {:?}", res.len());
    Ok(res)
}

fn generate_tasks(
    site: Entity,
    world: &mut World,
) -> Result<BTreeMap<u32, Task<u32>>, SiteGenerationError> {
    let mut state: SystemState<(
        Query<(Entity, &SiteID, &Task<Entity>), Without<Pending>>,
        Query<&SiteID, (With<Robot>, Without<Pending>)>,
        Query<&Children>,
    )> = SystemState::new(world);
    let (tasks, robots, children) = state.get(world);
    let mut res = BTreeMap::<u32, Task<u32>>::new();
    if let Ok(children) = children.get(site) {
        for child in children.iter() {
            if let Ok((task_entity, site_id, task)) = tasks.get(child) {
                let task = match task {
                    Task::Dispatch(request) => Task::Dispatch(request.clone()),
                    Task::Direct(request) => {
                        let robot_entity = match request.robot.0 {
                            Some(e) => e,
                            None => return Err(SiteGenerationError::EmptyAffiliation(task_entity)),
                        };
                        Task::Direct(RobotTaskRequest::new(
                            match robots.get(robot_entity) {
                                Ok(id) => Affiliation(Some(id.0)),
                                Err(_) => {
                                    return Err(SiteGenerationError::MissingSiteID(robot_entity))
                                }
                            },
                            request.fleet.clone(),
                            request.request.clone(),
                        ))
                    }
                };
                res.insert(site_id.0, task);
            }
        }
    }
    Ok(res)
}

fn generate_zone_sets(world: &mut World, site: Entity) -> BTreeMap<u32, ZoneSet> {
    let mut state: SystemState<(
        Query<&Children>,
        Query<(&SiteID, &NameInSite, &DisplayColor), With<ZoneSetMarker>>,
    )> = SystemState::new(world);
    let (children, sets) = state.get(world);
    let mut result = BTreeMap::new();
    if let Ok(children) = children.get(site) {
        for child in children {
            if let Ok((id, name, color)) = sets.get(*child) {
                result.insert(
                    id.0,
                    ZoneSet {
                        name: name.clone(),
                        color: *color,
                        marker: ZoneSetMarker,
                    },
                );
            }
        }
    }
    result
}

pub fn generate_site(
    world: &mut World,
    site: Entity,
) -> Result<rmf_site_format::Site, SiteGenerationError> {
    assemble_edited_drawing(world);

    assign_site_ids(world, site)?;
    let anchors = collect_site_anchors(world, site);
    let levels = generate_levels(world, site)?;
    let zone_sets = generate_zone_sets(world, site);
    let lifts = generate_lifts(world, site)?;
    let fiducials = generate_fiducials(world, site)?;
    let fiducial_groups = generate_fiducial_groups(world, site)?;
    let textures = generate_texture_groups(world, site)?;
    let nav_graphs = generate_nav_graphs(world, site)?;
    let mutex_groups = generate_mutex_groups(world, site)?;
    let lanes = generate_lanes(world, site)?;
    let locations = generate_locations(world, site)?;
    let graph_ranking = generate_graph_rankings(world, site)?;
    let properties = generate_site_properties(world, site)?;
    let model_descriptions = generate_model_descriptions(site, world)?;
    let robots = generate_robots(site, world)?;
    let model_instances = generate_model_instances(site, world)?;
    let scenarios = generate_scenarios(site, world)?;
    let tasks = generate_tasks(site, world)?;

    let extensions = world.resource_scope::<ExtensionHooks, _>(|world, mut hooks| {
        let mut extensions = Extensions::default();
        for (extension, hook) in &mut hooks.hooks {
            let settings = properties
                .extension_settings
                .get(extension)
                .unwrap_or(&hook.default_settings);

            if settings.skip_during_save {
                continue;
            }

            if let Some(saving) = &mut hook.saving {
                let r = saving.run(SavingArgs { site }, world);
                saving.apply_deferred(world);

                match r {
                    Ok(data) => {
                        extensions.data.insert(Arc::clone(extension), data);
                    }
                    Err(error) => {
                        if settings.prevent_saving_on_error {
                            return Err(SiteGenerationError::ExtensionError {
                                extension: Arc::clone(extension),
                                error,
                            });
                        } else {
                            warn!("Error in extension [{extension}] while saving: {error}");
                        }
                    }
                }
            }
        }

        Ok(extensions)
    })?;

    disassemble_edited_drawing(world);
    return Ok(Site {
        format_version: rmf_site_format::SemVer::default(),
        anchors,
        properties,
        levels,
        zone_sets,
        lifts,
        fiducials,
        fiducial_groups,
        textures,
        navigation: Navigation {
            guided: Guided {
                graphs: nav_graphs,
                ranking: graph_ranking,
                lanes,
                locations,
                mutex_groups,
            },
        },
        model_descriptions,
        robots,
        model_instances,
        scenarios,
        tasks,
        extensions,
    });
}

pub fn export_grid(world: &mut World, path: &PathBuf) {
    let mut system_state: SystemState<(Query<(&Grid, &ChildOf)>, Query<&NameInSite>)> =
        SystemState::new(world);
    let (grids, names) = system_state.get(&world);
    let mut num_grids_saved = 0;
    for (grid, parent) in grids {
        let mut img = image::RgbImage::new(
            (grid.range.width() + 1) as u32,
            (grid.range.height() + 1) as u32,
        );

        img.fill(255u8);
        let Ok(name) = names.get(parent.0) else {
            error!("Could not get level name");
            continue;
        };

        for cell in &grid.occupied {
            img.put_pixel(
                (cell.x - grid.range.min_cell().x) as u32,
                (cell.y - grid.range.min_cell().y) as u32,
                image::Rgb([0, 0, 0]),
            );
        }

        let mut path = path.clone();
        path.push(format!("occupancy.{}.png", name.0));
        if let Err(err_str) = img.save(path) {
            error!("Could not save image: {:?}", err_str);
        } else {
            num_grids_saved += 1;
        }
    }
    info!("Successfully exported {} occupancy grids", num_grids_saved);
}

pub fn resolve_base_sdf_path(
    path: &std::path::Path,
    default_file: Option<&DefaultFile>,
) -> PathBuf {
    if path.is_relative() {
        if let Some(default_file) = default_file {
            if let Some(parent) = default_file.0.parent() {
                let candidate = parent.join(path);
                if candidate.is_file() || !path.exists() {
                    return candidate;
                }
            }
        }
    }
    path.to_path_buf()
}

pub fn resolve_and_read_base_sdf_file(
    path: &std::path::Path,
    default_file: Option<&DefaultFile>,
) -> Result<String, String> {
    if path.as_os_str().is_empty() || path.to_string_lossy().trim().is_empty() {
        return Err("Base SDF file path cannot be empty".to_string());
    }
    let resolved_path = resolve_base_sdf_path(path, default_file);
    if !resolved_path.exists() {
        return Err(format!(
            "Base SDF file does not exist at {}",
            resolved_path.display()
        ));
    }
    if !resolved_path.is_file() {
        return Err(format!(
            "Base SDF path at {} is not a file",
            resolved_path.display()
        ));
    }
    let xml = std::fs::read_to_string(&resolved_path).map_err(|e| {
        format!(
            "Unable to read base SDF file at {}: {e}",
            resolved_path.display()
        )
    })?;
    rmf_site_format::sdf::validate_base_sdf_xml(&xml)
        .map_err(|e| format!("Invalid base SDF file at {}: {e}", resolved_path.display()))?;
    Ok(xml)
}

pub fn save_site(world: &mut World) {
    let save_events: Vec<_> = world.resource_mut::<Events<SaveSite>>().drain().collect();
    for save_event in save_events {
        let mut new_path = save_event.to_location;
        let path_str = match new_path.to_str() {
            Some(s) => s,
            None => {
                error!("Unable to save file: Invalid path [{new_path:?}]");
                continue;
            }
        };
        match save_event.format {
            ExportFormat::Default => {
                if path_str.ends_with(".building.yaml") {
                    warn!("Detected old file format, converting to new format");
                    new_path = path_str.replace(".building.yaml", ".site.json").into();
                } else if !path_str.ends_with(".site.json") {
                    info!("Appending .site.json to {}", new_path.display());
                    new_path = new_path.with_extension("site.json");
                }

                info!("Saving to {}", new_path.display());
                let f = match std::fs::File::create(new_path.clone()) {
                    Ok(f) => f,
                    Err(err) => {
                        error!("Unable to save file: {err}");
                        continue;
                    }
                };

                let old_default_path = world.get::<DefaultFile>(save_event.site).cloned();
                migrate_relative_paths(save_event.site, &new_path, world);

                let site = match generate_site(world, save_event.site) {
                    Ok(site) => site,
                    Err(err) => {
                        error!("Unable to compile site: {err}");
                        continue;
                    }
                };

                match site.to_writer_json(f) {
                    Ok(()) => {
                        info!("Save successful");
                    }
                    Err(err) => {
                        if let Some(old_default_path) = old_default_path {
                            world.entity_mut(save_event.site).insert(old_default_path);
                        }
                        error!("Save failed: {err}");
                        continue;
                    }
                }

                // Indicate that the site has not changed since the last save.
                // Note that we will need to change this logic when we start
                // supporting multiple sites being open in one app.
                world.resource_mut::<SiteChanged>().0 = false;
            }
            ExportFormat::Sdf {
                base_sdf_path,
                options,
            } => {
                // TODO(luca) reduce code duplication with default exporting

                // Make sure to generate the site before anything else, because
                // generating the site will ensure that all items are assigned a
                // SiteID, and the SDF export process will not work correctly if
                // any are unassigned.
                let site = match generate_site(world, save_event.site) {
                    Ok(site) => site,
                    Err(err) => {
                        error!("Unable to compile site: {err}");
                        continue;
                    }
                };

                let default_file = world.get::<DefaultFile>(save_event.site).cloned();
                let base_sdf_xml = match &base_sdf_path {
                    Some(path) => match resolve_and_read_base_sdf_file(path, None) {
                        Ok(xml) => Some(xml),
                        Err(e) => {
                            error!("{e}");
                            continue;
                        }
                    },
                    None => match &site.properties.base_sdf {
                        BaseSdf::Default => None,
                        BaseSdf::Xml(xml) => {
                            if let Err(e) = rmf_site_format::sdf::validate_base_sdf_xml(xml) {
                                error!("Invalid embedded base SDF XML: {e}");
                                continue;
                            }
                            Some(xml.clone())
                        }
                        BaseSdf::File(path) => {
                            match resolve_and_read_base_sdf_file(path, default_file.as_ref()) {
                                Ok(xml) => Some(xml),
                                Err(e) => {
                                    error!("{e}");
                                    continue;
                                }
                            }
                        }
                    },
                };

                info!("Saving to {}", new_path.display());
                if !new_path.exists() {
                    if let Err(e) = std::fs::create_dir_all(&new_path) {
                        error!("Unable to create folder {}: {e}", new_path.display());
                        continue;
                    }
                } else {
                    if !new_path.is_dir() {
                        error!("SDF can only be exported to a folder");
                        continue;
                    }
                }
                let mut sdf_path = new_path.clone();
                sdf_path.push(&site.properties.name.0);
                sdf_path.set_extension("world");

                let mut meshes_dir = new_path.clone();
                meshes_dir.push("meshes");
                if let Err(e) = std::fs::create_dir_all(&meshes_dir) {
                    error!("Unable to create folder {}: {e}", meshes_dir.display());
                    continue;
                }
                if let Err(e) = collect_site_meshes(world, save_event.site, &meshes_dir, options) {
                    error!("Unable to collect site meshes: {e}");
                    continue;
                }

                let sdf =
                    match site.to_sdf_with_base_xml_and_options(base_sdf_xml.as_deref(), options) {
                        Ok(sdf) => sdf,
                        Err(err) => {
                            error!("Unable to convert site to sdf: {err}");
                            continue;
                        }
                    };
                let f = match std::fs::File::create(&sdf_path) {
                    Ok(f) => f,
                    Err(err) => {
                        error!("Unable to save file {}: {err}", sdf_path.display());
                        continue;
                    }
                };
                let config = yaserde::ser::Config {
                    perform_indent: true,
                    write_document_declaration: true,
                    ..Default::default()
                };
                if let Err(e) = yaserde::ser::serialize_with_writer(&sdf, f, &config) {
                    error!("Failed serializing site to sdf: {e}");
                    continue;
                }
            }
            ExportFormat::NavGraph => {
                let site = match generate_site(world, save_event.site) {
                    Ok(site) => site,
                    Err(err) => {
                        error!("Unable to compile site: {err}");
                        continue;
                    }
                };

                for (name, nav_graph) in legacy::nav_graph::NavGraph::from_site(&site) {
                    let graph_file = new_path.clone().join(name + ".nav.yaml");
                    info!(
                        "Saving legacy nav graph to {}",
                        graph_file.to_str().unwrap_or("<failed to render??>")
                    );
                    let f = match std::fs::File::create(graph_file) {
                        Ok(f) => f,
                        Err(err) => {
                            error!("Unable to save nav graph: {err}");
                            continue;
                        }
                    };
                    if let Err(err) = serde_yaml::to_writer(f, &nav_graph) {
                        error!("Failed to save nav graph: {err}");
                    }
                }

                info!(
                    "Saving all site nav graphs to {}",
                    new_path.to_str().unwrap_or("<failed to render??>")
                );
            }
            ExportFormat::OccupancyGrid => {
                export_grid(world, &new_path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::*;
    use std::{path::Path, time::Duration};
    use testdir::testdir;

    #[test]
    fn zone_entity_roundtrip() {
        use super::*;
        let mut world = World::new();
        let site = world
            .spawn((NameOfSite("Zones".into()), NextSiteID(200)))
            .id();
        let level = world
            .spawn((LevelProperties::default(), SiteID(10), ChildOf(site)))
            .id();
        let mut mapping = HashMap::new();
        for (id, point) in [(1, [0.0, 0.0]), (2, [4.0, 0.0]), (3, [0.0, 4.0])] {
            let entity = world
                .spawn((Anchor::from(point), SiteID(id + 100), ChildOf(level)))
                .id();
            mapping.insert(id, entity);
        }
        let zone: Zone<u32> = serde_json::from_value(serde_json::json!({
            "anchors": [1, 2, 3], "name": "Weak Wi-Fi"
        }))
        .unwrap();
        let zone_entity = world
            .spawn((
                zone.convert(&mapping).unwrap(),
                ChildOf(level),
                Visibility::Hidden,
            ))
            .id();
        assign_site_ids(&mut world, site).unwrap();
        let zone_id = world.get::<SiteID>(zone_entity).unwrap().0;
        assert_eq!(zone_id, 200);
        assign_site_ids(&mut world, site).unwrap();
        assert_eq!(world.get::<SiteID>(zone_entity).unwrap().0, zone_id);
        let ranking = RecencyRanking::<ZoneMarker>::from_u32(
            &vec![zone_id],
            &HashMap::from([(zone_id, zone_entity)]),
        )
        .unwrap();
        world.entity_mut(level).insert(ranking);
        // Hidden zones and their order are still saved.
        let saved = generate_levels(&mut world, site).unwrap();
        assert_eq!(saved[&10].rankings.zones, vec![zone_id]);
        let saved = &saved[&10].zones[&zone_id];
        assert_eq!(saved.anchors.0, vec![101, 102, 103]);
        assert_eq!(saved.name.0, "Weak Wi-Fi");

        let set = world
            .spawn((
                ZoneSet {
                    name: NameInSite("Survey".into()),
                    ..default()
                },
                ChildOf(site),
            ))
            .id();
        world
            .get_mut::<ZoneSets<Entity>>(zone_entity)
            .unwrap()
            .0
            .insert(set);
        assign_site_ids(&mut world, site).unwrap();
        let set_id = world.get::<SiteID>(set).unwrap().0;
        assert_eq!(set_id, zone_id + 1);
        assert_eq!(world.get::<NextSiteID>(site).unwrap().0, set_id + 1);
        assert_eq!(
            generate_zone_sets(&mut world, site)[&set_id].name.0,
            "Survey"
        );
        let saved = generate_levels(&mut world, site).unwrap();
        assert_eq!(
            saved[&10].zones[&zone_id].sets.0,
            std::collections::BTreeSet::from([set_id])
        );

        // Unfinished polygons are omitted from both geometry and display order.
        world.entity_mut(zone_entity).insert(Pending);
        let saved = generate_levels(&mut world, site).unwrap();
        assert!(saved[&10].zones.is_empty());
        assert!(saved[&10].rankings.zones.is_empty());
    }

    #[test]
    fn zone_save_rejects_broken_anchor() {
        use super::*;
        let mut world = World::new();
        let site = world.spawn(NameOfSite("Zones".into())).id();
        let level = world
            .spawn((LevelProperties::default(), SiteID(10), ChildOf(site)))
            .id();
        let missing_anchor = world.spawn_empty().id();
        world.spawn((
            Zone::from(rmf_site_format::Path(vec![missing_anchor])),
            SiteID(20),
            ChildOf(level),
        ));
        assert!(matches!(
            generate_levels(&mut world, site),
            Err(SiteGenerationError::BrokenAnchorReference { .. })
        ));
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn zone_layer_order_survives_reopening() {
        use rmf_site_format::{Anchor, Path as AnchorPath, Site, Zone};

        let target_test_dir = testdir!();
        let original = target_test_dir.join("original.site.json");
        let destination = target_test_dir.join("reopened.site.json");
        let mut site = Site::blank_L1("Zone ordering".into());
        let level = site.levels.get_mut(&1).unwrap();
        for (id, point) in [(10, [0.0, 0.0]), (11, [4.0, 0.0]), (12, [0.0, 4.0])] {
            level.anchors.insert(id, Anchor::from(point));
        }
        for id in [20, 21] {
            level
                .zones
                .insert(id, Zone::from(AnchorPath(vec![10, 11, 12])));
        }
        // Reverse creation order so rebuilding the ranking cannot pass unnoticed.
        level.rankings.zones = vec![21, 20];
        std::fs::write(&original, serde_json::to_vec(&site).unwrap()).unwrap();

        let mut app = App::new();
        app.insert_resource(Autoload::file(original, None))
            .add_plugins(
                SiteEditor::default().save_as_path(Some(destination.to_str().unwrap().to_owned())),
            )
            .add_plugins(TestTimeoutPlugin::new(Duration::from_secs(10)));
        app.run();

        let reopened = Site::from_bytes_json(&std::fs::read(destination).unwrap()).unwrap();
        assert_eq!(reopened.levels[&1].rankings.zones, vec![21, 20]);
        std::fs::remove_dir_all(target_test_dir).unwrap();
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn headless_load_and_save_roundtrip() {
        let target_test_dir = testdir!();
        let rmf_site_editor_manifest_dir_str = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        // Go from crates/rmf_site_editor to workspace root directory
        let workspace_dir = Path::new(&rmf_site_editor_manifest_dir_str)
            .parent()
            .unwrap()
            .parent()
            .unwrap();

        let assets_dir = workspace_dir.join("assets");
        let source = assets_dir.join("demo_maps").join("test.site.json");

        let test_site_dir = "sites";
        let original = target_test_dir
            .join(test_site_dir)
            .join("test_original.site.json");
        let destination = target_test_dir
            .join(test_site_dir)
            .join("test_destination.site.json");

        std::fs::create_dir_all(target_test_dir.join(test_site_dir)).unwrap();

        // Copy the source file into the test directory.
        //
        // Later we will do a diff between the two files to make sure they are
        // exactly equal, but saving to a new folder can alter the relative
        // paths within the site. To make sure the exported copy is exactly the
        // same as the original, the copy must be saved to the same folder as
        // the original. However we do not want tests to produce files in a
        // source folder, so we copy the source file into the target directory
        // and then do a roundtrip into the same directory.
        std::fs::copy(&source, &original).unwrap();

        #[cfg(unix)]
        {
            // Create a symlink to avoid a slew of error log messages while loading.
            // We can ignore the result of this, because the test should still pass
            // even if the symlinking doesn't work, we'll just see some noisy error
            // logs in stdout.
            let _ = std::os::unix::fs::symlink(
                assets_dir.join("models"),
                target_test_dir.join("models"),
            );
            let _ = std::os::unix::fs::symlink(
                assets_dir.join("drawings"),
                target_test_dir.join("drawings"),
            );
        }

        #[cfg(windows)]
        {
            let _ = std::os::windows::fs::symlink_dir(
                assets_dir.join("models"),
                target_test_dir.join("models"),
            );
            let _ = std::os::windows::fs::symlink_dir(
                assets_dir.join("drawings"),
                target_test_dir.join("drawings"),
            );
        }

        let destination = destination.to_str().unwrap().to_owned();

        let mut app = App::new();
        app.insert_resource(Autoload::file(original.clone(), None))
            .add_plugins(SiteEditor::default().save_as_path(Some(destination.clone())))
            .add_plugins(TestTimeoutPlugin::new(Duration::from_secs(10)));

        // Run until the file is saved or until the timeout occurs
        app.run();

        assert!(std::fs::exists(&destination).unwrap());

        #[cfg(not(target_os = "windows"))]
        {
            // For non-windows we can just compare the new and old files directly
            let original = original.to_str().unwrap().to_owned();
            assert!(file_diff::diff(&original, &destination));

            let source = source.to_str().unwrap().to_owned();
            assert!(file_diff::diff(&source, &destination));
        }

        #[cfg(target_os = "windows")]
        {
            use std::os::windows::prelude::*;
            // Windows uses different characters to represent newlines and path
            // separators, so we cannot do a 1-to-1 comparison between the original
            // and the generated file. We will simply check whether the new file
            // is within 10% the size of the original file size since the differences
            // incurred by these format changes should not be too significant.
            let original_file_size = std::fs::metadata(&original).unwrap().file_size() as f64;
            let destination_file_size = std::fs::metadata(&destination).unwrap().file_size() as f64;
            let difference_ratio =
                f64::abs(original_file_size - destination_file_size) / original_file_size;

            assert!(
                difference_ratio <= 0.1,
                " - Original file size: {original_file_size} \
                \n - Destination file size: {destination_file_size} \
                \n - Destination file contents:\n{}",
                std::fs::read_to_string(&destination).unwrap(),
            );
        }

        // At the end of a successful test we should delete the testdir.
        // This will avoid accumulating disk space with each test run.
        let _ = std::fs::remove_dir_all(target_test_dir);
    }

    pub(crate) struct TestTimeoutPlugin {
        max_duration: Duration,
    }

    impl TestTimeoutPlugin {
        pub(crate) fn new(max_duration: Duration) -> Self {
            Self { max_duration }
        }
    }

    impl Default for TestTimeoutPlugin {
        fn default() -> Self {
            TestTimeoutPlugin {
                max_duration: Duration::from_secs(30),
            }
        }
    }

    impl Plugin for TestTimeoutPlugin {
        fn build(&self, app: &mut App) {
            app.insert_resource(TestTimeout {
                max_duration: self.max_duration,
            })
            .add_systems(Update, test_timeout);
        }
    }

    #[derive(Resource)]
    struct TestTimeout {
        max_duration: Duration,
    }

    fn test_timeout(time: Res<Time>, timeout: Res<TestTimeout>, mut exit: EventWriter<AppExit>) {
        if time.elapsed() > timeout.max_duration {
            exit.write(AppExit::error());
        }
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn headless_export_cli_base_sdf_pathways() {
        use crate::site::{BaseSdf, ImportNavGraphs, LoadSite, NameOfSite, SaveSite};

        let target_test_dir = testdir!();
        let valid_sdf_xml = r#"<?xml version="1.0" ?>
<sdf version="1.9">
    <world name="cli_world">
        <gravity>0 0 -9.8</gravity>
        <magnetic_field>5.64e-6 2.29e-5 -4.24e-5</magnetic_field>
        <atmosphere type="adiabatic" />
        <scene>
            <ambient>1 1 1</ambient>
            <background>0.8 0.8 0.8</background>
            <grid>false</grid>
            <shadows>true</shadows>
        </scene>
    </world>
</sdf>"#;
        let invalid_sdf_xml = r#"<?xml version="1.0" ?><sdf version="1.9"></sdf>"#;

        let valid_base_file = target_test_dir.join("valid_base.sdf");
        std::fs::write(&valid_base_file, valid_sdf_xml).unwrap();
        let valid_base_str = valid_base_file.to_str().unwrap().to_owned();

        let invalid_base_file = target_test_dir.join("invalid_base.sdf");
        std::fs::write(&invalid_base_file, invalid_sdf_xml).unwrap();
        let invalid_base_str = invalid_base_file.to_str().unwrap().to_owned();

        let existing_file_as_target = target_test_dir.join("not_a_folder.txt");
        std::fs::write(&existing_file_as_target, "hello").unwrap();

        let out_dir = target_test_dir.join("out_sdf");
        let out_dir_str = out_dir.to_str().unwrap().to_owned();

        fn run_headless_check(
            sdf_target_path: Option<String>,
            cli_base_sdf: Option<String>,
            site_base_sdf: BaseSdf,
            override_flag: bool,
        ) -> Option<AppExit> {
            let mut app = App::new();
            app.add_plugins((
                MinimalPlugins,
                bevy::state::app::StatesPlugin,
                crossflow::CrossflowPlugin::default(),
            ))
            .init_state::<AppState>()
            .init_resource::<CurrentWorkspace>()
            .init_resource::<FileDialogServices>()
            .init_resource::<WorkspaceSavingServices>()
            .init_resource::<SiteLoadingServices>()
            .add_event::<SaveSite>()
            .add_event::<LoadSite>()
            .add_event::<ImportNavGraphs>()
            .add_event::<CreateNewWorkspace>()
            .insert_resource(Autoload {
                filename: None,
                import: None,
            })
            .insert_resource(site::HeadlessExportState::new(
                sdf_target_path,
                cli_base_sdf,
                override_flag,
                None,
                None,
            ))
            .add_systems(Update, site::headless_export);

            let site_entity = app
                .world_mut()
                .spawn((NameOfSite("test".to_owned()), site_base_sdf))
                .id();
            app.world_mut().resource_mut::<CurrentWorkspace>().root = Some(site_entity);
            app.world_mut()
                .resource_mut::<NextState<AppState>>()
                .set(AppState::SiteEditor);

            for _ in 0..20 {
                app.update();
                let exit = app
                    .world_mut()
                    .resource_mut::<Events<AppExit>>()
                    .drain()
                    .next();
                if let Some(exit) = exit {
                    return Some(exit);
                }
            }
            None
        }

        // 1. Site has saved BaseSdf::File and --base-sdf without --override-base-sdf -> error
        assert_eq!(
            run_headless_check(
                Some(out_dir_str.clone()),
                Some(valid_base_str.clone()),
                BaseSdf::File(valid_base_file.clone()),
                false,
            ),
            Some(AppExit::error())
        );

        // 2. Site has saved BaseSdf::Xml and --base-sdf without --override-base-sdf -> error
        assert_eq!(
            run_headless_check(
                Some(out_dir_str.clone()),
                Some(valid_base_str.clone()),
                BaseSdf::Xml(valid_sdf_xml.to_owned()),
                false,
            ),
            Some(AppExit::error())
        );

        // 3. Site has saved BaseSdf::File and --base-sdf WITH --override-base-sdf -> success
        assert_eq!(
            run_headless_check(
                Some(out_dir_str.clone()),
                Some(valid_base_str.clone()),
                BaseSdf::File(valid_base_file.clone()),
                true,
            ),
            Some(AppExit::Success)
        );

        // 4. Site has BaseSdf::Default and valid --base-sdf without --override-base-sdf -> success
        assert_eq!(
            run_headless_check(
                Some(out_dir_str.clone()),
                Some(valid_base_str.clone()),
                BaseSdf::Default,
                false,
            ),
            Some(AppExit::Success)
        );

        // 5. --base-sdf with empty filename -> error
        assert_eq!(
            run_headless_check(
                Some(out_dir_str.clone()),
                Some("   ".to_owned()),
                BaseSdf::Default,
                false,
            ),
            Some(AppExit::error())
        );

        // 6. --base-sdf with nonexistent filename -> error
        assert_eq!(
            run_headless_check(
                Some(out_dir_str.clone()),
                Some(
                    target_test_dir
                        .join("missing.sdf")
                        .to_str()
                        .unwrap()
                        .to_owned()
                ),
                BaseSdf::Default,
                false,
            ),
            Some(AppExit::error())
        );

        // 7. --base-sdf pointing to a directory instead of a file -> error
        assert_eq!(
            run_headless_check(
                Some(out_dir_str.clone()),
                Some(target_test_dir.to_str().unwrap().to_owned()),
                BaseSdf::Default,
                false,
            ),
            Some(AppExit::error())
        );

        // 8. --base-sdf pointing to an invalid SDF file (missing <world>) -> error
        assert_eq!(
            run_headless_check(
                Some(out_dir_str.clone()),
                Some(invalid_base_str.clone()),
                BaseSdf::Default,
                false,
            ),
            Some(AppExit::error())
        );

        // 9. --export-sdf target path is empty -> error
        assert_eq!(
            run_headless_check(
                Some("".to_owned()),
                Some(valid_base_str.clone()),
                BaseSdf::Default,
                false,
            ),
            Some(AppExit::error())
        );

        // 10. --export-sdf target path is an existing regular file (not a folder) -> error
        assert_eq!(
            run_headless_check(
                Some(existing_file_as_target.to_str().unwrap().to_owned()),
                Some(valid_base_str.clone()),
                BaseSdf::Default,
                false,
            ),
            Some(AppExit::error())
        );

        // 11. No --base-sdf, site has saved BaseSdf::File with empty path -> error
        assert_eq!(
            run_headless_check(
                Some(out_dir_str.clone()),
                None,
                BaseSdf::File(std::path::PathBuf::new()),
                false,
            ),
            Some(AppExit::error())
        );

        // 12. No --base-sdf, site has saved BaseSdf::File with nonexistent path -> error
        assert_eq!(
            run_headless_check(
                Some(out_dir_str.clone()),
                None,
                BaseSdf::File(target_test_dir.join("missing.sdf")),
                false,
            ),
            Some(AppExit::error())
        );

        // 13. No --base-sdf, site has saved BaseSdf::Xml with empty/invalid XML -> error
        assert_eq!(
            run_headless_check(
                Some(out_dir_str.clone()),
                None,
                BaseSdf::Xml("".to_owned()),
                false,
            ),
            Some(AppExit::error())
        );
        assert_eq!(
            run_headless_check(
                Some(out_dir_str.clone()),
                None,
                BaseSdf::Xml(invalid_sdf_xml.to_owned()),
                false,
            ),
            Some(AppExit::error())
        );

        // 14. No --base-sdf, site has valid saved BaseSdf::File or BaseSdf::Xml -> success
        assert_eq!(
            run_headless_check(
                Some(out_dir_str.clone()),
                None,
                BaseSdf::File(valid_base_file),
                false,
            ),
            Some(AppExit::Success)
        );
        assert_eq!(
            run_headless_check(
                Some(out_dir_str.clone()),
                None,
                BaseSdf::Xml(valid_sdf_xml.to_owned()),
                false,
            ),
            Some(AppExit::Success)
        );

        // 15. HeadlessExportState forwards SdfExportOptions (both default false and true) to SaveSite
        for expected_exclude_robots in [false, true] {
            let mut app = App::new();
            app.add_plugins((
                MinimalPlugins,
                bevy::state::app::StatesPlugin,
                crossflow::CrossflowPlugin::default(),
            ))
            .init_state::<AppState>()
            .init_resource::<CurrentWorkspace>()
            .init_resource::<FileDialogServices>()
            .init_resource::<WorkspaceSavingServices>()
            .init_resource::<SiteLoadingServices>()
            .add_event::<SaveSite>()
            .add_event::<LoadSite>()
            .add_event::<ImportNavGraphs>()
            .add_event::<CreateNewWorkspace>()
            .insert_resource(Autoload {
                filename: None,
                import: None,
            })
            .insert_resource(
                site::HeadlessExportState::new(Some(out_dir_str.clone()), None, false, None, None)
                    .with_sdf_export_options(rmf_site_format::SdfExportOptions {
                        exclude_robots: expected_exclude_robots,
                    }),
            )
            .add_systems(Update, site::headless_export);

            let site_entity = app
                .world_mut()
                .spawn((NameOfSite("test".to_owned()), BaseSdf::Default))
                .id();
            app.world_mut().resource_mut::<CurrentWorkspace>().root = Some(site_entity);
            app.world_mut()
                .resource_mut::<NextState<AppState>>()
                .set(AppState::SiteEditor);

            let mut captured_exclude_robots = None;
            let mut exit_status = None;
            for _ in 0..20 {
                app.update();
                for save_event in app.world_mut().resource_mut::<Events<SaveSite>>().drain() {
                    if let ExportFormat::Sdf { options, .. } = save_event.format {
                        captured_exclude_robots = Some(options.exclude_robots);
                    }
                }
                if let Some(exit) = app
                    .world_mut()
                    .resource_mut::<Events<AppExit>>()
                    .drain()
                    .next()
                {
                    exit_status = Some(exit);
                    break;
                }
            }
            assert_eq!(exit_status, Some(AppExit::Success));
            assert_eq!(captured_exclude_robots, Some(expected_exclude_robots));
        }

        let _ = std::fs::remove_dir_all(target_test_dir);
    }
}

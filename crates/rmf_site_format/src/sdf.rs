/*
 * Copyright (C) 2023 Open Source Robotics Foundation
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

use crate::{
    Anchor, Angle, AssetSource, BaseSdf, Category, DoorType, Level, LiftCabin, Pose, Rotation,
    Site, Swing,
};
use glam::Vec3;
use once_cell::sync::Lazy;
use sdformat::*;
use std::collections::BTreeMap;
use thiserror::Error;

const DEFAULT_CABIN_MASS: f64 = 1200.0;

static WORLD_TEMPLATE: Lazy<Result<SdfRoot, String>> =
    Lazy::new(|| yaserde::de::from_str(include_str!("templates/gz_world.sdf")));

#[derive(Debug, Error)]
pub enum SdfConversionError {
    #[error("An asset that can't be converted to an sdf world was found")]
    UnsupportedAssetType,
    #[error("Entity [{0}] referenced a non existing anchor")]
    BrokenAnchorReference(u32),
    #[error("Entity [{0}] referenced a non existing level")]
    BrokenLevelReference(u32),
    #[error("Parsing lift cabin for lift [{0}] failed")]
    LiftParsingError(String),
    #[error("Lift [{0}] had no initial level where it could be spawned")]
    MissingInitialLevel(String),
    #[error("Unable to find any scenarios")]
    UnableToFindScenario,
    #[error("Entity [{0}] referenced a non existing model instance")]
    BrokenModelInstanceReference(u32),
    #[error("Entity [{0}] referenced a non existing model description")]
    BrokenModelDescriptionReference(u32),
    #[error("Failed deserializing world template: {0}")]
    CorruptedWorldTemplate(String),
    #[error("Failed deserializing base SDF: {0}")]
    CorruptedBaseSdf(String),
    #[error("Base SDF is missing a <world> element")]
    MissingWorldInBaseSdf,
}

impl Pose {
    fn to_sdf(&self) -> SdfPose {
        let p = &self.trans;
        let r = match self.rot {
            Rotation::Yaw(angle) => format!("0 0 {}", angle.radians()),
            Rotation::EulerExtrinsicXYZ(rpy) => format!(
                "{} {} {}",
                rpy[0].radians(),
                rpy[1].radians(),
                rpy[2].radians()
            ),
            Rotation::Quat([x, y, z, w]) => {
                let (z, y, x) = glam::quat(x, y, z, w).to_euler(glam::EulerRot::ZYX);
                format!("{x} {y} {z}")
            }
        };
        SdfPose {
            data: format!("{} {} {} {}", p[0], p[1], p[2], r),
            ..Default::default()
        }
    }
}

fn make_sdf_door_link(mesh_prefix: &str, link_name: &str) -> SdfLink {
    SdfLink {
        name: link_name.to_string(),
        collision: vec![SdfCollision {
            name: format!("{link_name}_collision"),
            geometry: SdfGeometry::Mesh(SdfMeshShape {
                uri: format!("meshes/{mesh_prefix}_{link_name}.glb"),
                ..Default::default()
            }),
            surface: Some(SdfSurface {
                contact: Some(SdfSurfaceContact {
                    collide_bitmask: Some("0x02".into()),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        }],
        visual: vec![SdfVisual {
            name: format!("{link_name}_visual"),
            geometry: SdfGeometry::Mesh(SdfMeshShape {
                uri: format!("meshes/{mesh_prefix}_{link_name}.glb"),
                ..Default::default()
            }),
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn make_sdf_door(
    left_anchor: &Anchor,
    right_anchor: &Anchor,
    offset: Vec3,
    ros_interface: bool,
    kind: &DoorType,
    mesh_prefix: &str,
    model_name: &str,
) -> Result<SdfModel, SdfConversionError> {
    let left_trans = left_anchor.translation_for_category(Category::Door);
    let right_trans = right_anchor.translation_for_category(Category::Door);
    let center = [
        (left_trans[0] + right_trans[0]) / 2.0,
        (left_trans[1] + right_trans[1]) / 2.0,
    ];
    let dx = left_trans[0] - right_trans[0];
    let dy = left_trans[1] - right_trans[1];
    let door_length = (dx * dx + dy * dy).sqrt();
    let yaw = -dx.atan2(dy);
    let labels = match kind {
        DoorType::SingleSliding(_) | DoorType::SingleSwing(_) | DoorType::Model(_) => {
            Vec::from(["body"])
        }
        DoorType::DoubleSliding(_) | DoorType::DoubleSwing(_) => Vec::from(["right", "left"]),
    };
    let mut plugin = SdfPlugin {
        name: "register_component".into(),
        filename: "libregister_component.so".into(),
        ..Default::default()
    };
    let mut component = XmlElement {
        name: "component".into(),
        ..Default::default()
    };
    let mut door_plugin_inner = XmlElement {
        name: "door".into(),
        ..Default::default()
    };
    component.attributes.insert("name".into(), "Door".into());
    let mut component_data = ElementMap::default();
    door_plugin_inner
        .attributes
        .insert("name".to_string(), model_name.to_owned());
    let mut door_model = SdfModel {
        name: model_name.to_owned(),
        pose: Some(
            Pose {
                trans: (Vec3::from([center[0], center[1], 0.0]) + offset).to_array(),
                rot: Rotation::Yaw(Angle::Rad(yaw)),
            }
            .to_sdf(),
        ),
        r#static: Some(false),
        ..Default::default()
    };
    for label in labels.iter() {
        door_model.link.push(make_sdf_door_link(mesh_prefix, label));
    }
    let mut door_motion_params = vec![];
    let joints = match kind {
        DoorType::SingleSliding(door) => {
            door_plugin_inner
                .attributes
                .insert("type".into(), "SlidingDoor".into());
            door_plugin_inner
                .attributes
                .insert("left_joint_name".into(), "empty_joint".into());
            door_plugin_inner
                .attributes
                .insert("right_joint_name".into(), model_name.to_owned() + "_joint");
            door_motion_params.push(("v_max_door", "0.2"));
            door_motion_params.push(("a_max_door", "0.2"));
            door_motion_params.push(("a_nom_door", "0.08"));
            door_motion_params.push(("dx_min_door", "0.001"));
            door_motion_params.push(("f_max_door", "100.0"));
            let pose = Pose {
                trans: [0.0, (door_length / 2.0) * door.towards.sign(), 1.25],
                ..Default::default()
            }
            .to_sdf();
            vec![SdfJoint {
                name: model_name.to_owned() + "_joint",
                parent: "world".into(),
                child: "body".into(),
                r#type: "prismatic".into(),
                pose: Some(pose),
                axis: Some(SdfJointAxis {
                    xyz: Vector3d::new(0.0, door.towards.sign().into(), 0.0),
                    limit: Some(SdfJointAxisLimit {
                        lower: 0.0,
                        upper: door_length as f64,
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }]
        }
        DoorType::SingleSwing(door) => {
            door_plugin_inner
                .attributes
                .insert("type".into(), "SwingDoor".into());
            door_motion_params.push(("v_max_door", "0.5"));
            door_motion_params.push(("a_max_door", "0.3"));
            door_motion_params.push(("a_nom_door", "0.15"));
            door_motion_params.push(("dx_min_door", "0.01"));
            door_motion_params.push(("f_max_door", "500.0"));
            let side = door.pivot_on.sign() as f64;
            let (open, z) = match door.swing {
                Swing::Forward(angle) => (angle.radians() as f64, side),
                Swing::Backward(angle) => (angle.radians() as f64, -side),
                // Only use the forward position for double doors
                Swing::Both { forward, .. } => (forward.radians() as f64, side),
            };
            let lower = 0.0;
            let upper = open.abs();
            let pose = Pose {
                trans: [0.0, (door_length / 2.0) * door.pivot_on.sign(), 1.25],
                ..Default::default()
            }
            .to_sdf();
            let (left_joint_name, right_joint_name) =
                ("empty_joint", model_name.to_owned() + "_joint");
            door_plugin_inner
                .attributes
                .insert("left_joint_name".into(), left_joint_name.into());
            door_plugin_inner
                .attributes
                .insert("right_joint_name".into(), right_joint_name);
            vec![SdfJoint {
                name: model_name.to_owned() + "_joint",
                parent: "world".into(),
                child: "body".into(),
                r#type: "revolute".into(),
                axis: Some(SdfJointAxis {
                    xyz: Vector3d::new(0.0, 0.0, z),
                    limit: Some(SdfJointAxisLimit {
                        lower,
                        upper,
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                pose: Some(pose),
                ..Default::default()
            }]
        }
        DoorType::DoubleSliding(door) => {
            door_plugin_inner
                .attributes
                .insert("type".into(), "DoubleSlidingDoor".into());
            door_plugin_inner.attributes.insert(
                "left_joint_name".into(),
                model_name.to_owned() + "_left_joint",
            );
            door_plugin_inner.attributes.insert(
                "right_joint_name".into(),
                model_name.to_owned() + "_right_joint",
            );
            door_motion_params.push(("v_max_door", "0.2"));
            door_motion_params.push(("a_max_door", "0.2"));
            door_motion_params.push(("a_nom_door", "0.08"));
            door_motion_params.push(("dx_min_door", "0.001"));
            door_motion_params.push(("f_max_door", "100.0"));
            let right_pose = Pose {
                trans: [0.0, -door_length / 2.0, 1.25],
                ..Default::default()
            }
            .to_sdf();
            let left_pose = Pose {
                trans: [0.0, door_length / 2.0, 1.25],
                ..Default::default()
            }
            .to_sdf();
            let left_length = (door.left_right_ratio / (1.0 + door.left_right_ratio)) * door_length;
            let right_length = door_length - left_length;
            vec![
                SdfJoint {
                    name: model_name.to_owned() + "_right_joint",
                    parent: "world".into(),
                    child: "right".into(),
                    r#type: "prismatic".into(),
                    pose: Some(right_pose),
                    axis: Some(SdfJointAxis {
                        xyz: Vector3d::new(0.0, -1.0, 0.0),
                        limit: Some(SdfJointAxisLimit {
                            lower: 0.0,
                            upper: right_length as f64,
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                SdfJoint {
                    name: model_name.to_owned() + "_left_joint",
                    parent: "world".into(),
                    child: "left".into(),
                    r#type: "prismatic".into(),
                    pose: Some(left_pose),
                    axis: Some(SdfJointAxis {
                        xyz: Vector3d::new(0.0, -1.0, 0.0),
                        limit: Some(SdfJointAxisLimit {
                            lower: -left_length as f64,
                            upper: 0.0,
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ]
        }
        DoorType::DoubleSwing(door) => {
            door_plugin_inner
                .attributes
                .insert("type".into(), "DoubleSwingDoor".into());
            door_plugin_inner.attributes.insert(
                "left_joint_name".into(),
                model_name.to_owned() + "_left_joint",
            );
            door_plugin_inner.attributes.insert(
                "right_joint_name".into(),
                model_name.to_owned() + "_right_joint",
            );
            door_motion_params.push(("v_max_door", "0.5"));
            door_motion_params.push(("a_max_door", "0.3"));
            door_motion_params.push(("a_nom_door", "0.15"));
            door_motion_params.push(("dx_min_door", "0.01"));
            door_motion_params.push(("f_max_door", "500.0"));
            let (open, z) = match door.swing {
                Swing::Forward(angle) => (angle.radians() as f64, -1.0),
                Swing::Backward(angle) => (angle.radians() as f64, 1.0),
                // Only use the forward position for double doors
                Swing::Both { forward, .. } => (forward.radians() as f64, -1.0),
            };
            let upper = open.abs();
            let right_pose = Pose {
                trans: [0.0, -door_length / 2.0, 1.25],
                ..Default::default()
            }
            .to_sdf();
            let left_pose = Pose {
                trans: [0.0, door_length / 2.0, 1.25],
                ..Default::default()
            }
            .to_sdf();
            vec![
                SdfJoint {
                    name: model_name.to_owned() + "_right_joint",
                    parent: "world".into(),
                    child: "right".into(),
                    r#type: "revolute".into(),
                    axis: Some(SdfJointAxis {
                        xyz: Vector3d::new(0.0, 0.0, z),
                        limit: Some(SdfJointAxisLimit {
                            lower: 0.0,
                            upper,
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    pose: Some(right_pose),
                    ..Default::default()
                },
                SdfJoint {
                    name: model_name.to_owned() + "_left_joint",
                    parent: "world".into(),
                    child: "left".into(),
                    r#type: "revolute".into(),
                    axis: Some(SdfJointAxis {
                        xyz: Vector3d::new(0.0, 0.0, z),
                        limit: Some(SdfJointAxisLimit {
                            lower: -upper,
                            upper: 0.0,
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    pose: Some(left_pose),
                    ..Default::default()
                },
            ]
        }
        DoorType::Model(_) => {
            // Unimplemented! Use a fixed joint for now
            let pose = Pose {
                trans: [0.0, door_length / 2.0, 1.25],
                ..Default::default()
            }
            .to_sdf();
            vec![SdfJoint {
                name: model_name.to_owned() + "_joint",
                parent: "world".into(),
                child: "body".into(),
                r#type: "fixed".into(),
                pose: Some(pose),
                ..Default::default()
            }]
        }
    };
    let b = ros_interface.to_string();
    door_motion_params.push(("ros_interface", &b));
    door_model.joint.extend(joints);
    for (name, value) in door_motion_params.into_iter() {
        component_data.push(XmlElement {
            name: name.into(),
            data: ElementData::String(value.to_string()),
            ..Default::default()
        });
    }
    component_data.push(door_plugin_inner);
    component.data = ElementData::Nested(component_data);
    plugin.elements.push(component);
    door_model.plugin = vec![plugin];
    Ok(door_model)
}

pub fn validate_base_sdf_xml(xml: &str) -> Result<SdfRoot, SdfConversionError> {
    if xml.trim().is_empty() {
        return Err(SdfConversionError::CorruptedBaseSdf(
            "Base SDF XML cannot be empty".to_string(),
        ));
    }
    let root: SdfRoot = yaserde::de::from_str(xml).map_err(SdfConversionError::CorruptedBaseSdf)?;
    if root.world.is_empty() {
        return Err(SdfConversionError::MissingWorldInBaseSdf);
    }
    Ok(root)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SdfExportOptions {
    /// Exclude model instances whose affiliated model description has the `Robot` property.
    pub exclude_robots: bool,
}

impl Site {
    pub fn to_sdf(&self) -> Result<SdfRoot, SdfConversionError> {
        let base_xml = match &self.properties.base_sdf {
            BaseSdf::Default => None,
            BaseSdf::File(path) => {
                if path.as_os_str().is_empty() || path.to_string_lossy().trim().is_empty() {
                    return Err(SdfConversionError::CorruptedBaseSdf(
                        "Base SDF file path cannot be empty".to_string(),
                    ));
                }
                if !path.exists() {
                    return Err(SdfConversionError::CorruptedBaseSdf(format!(
                        "Base SDF file does not exist at {}",
                        path.display()
                    )));
                }
                if !path.is_file() {
                    return Err(SdfConversionError::CorruptedBaseSdf(format!(
                        "Base SDF path at {} is not a file",
                        path.display()
                    )));
                }
                Some(std::fs::read_to_string(path).map_err(|e| {
                    SdfConversionError::CorruptedBaseSdf(format!(
                        "Unable to read base SDF file at {}: {e}",
                        path.display()
                    ))
                })?)
            }
            BaseSdf::Xml(xml) => Some(xml.clone()),
        };
        self.to_sdf_with_base_xml_and_options(base_xml.as_deref(), SdfExportOptions::default())
    }

    pub fn to_sdf_with_base_xml(
        &self,
        base_sdf_xml: Option<&str>,
    ) -> Result<SdfRoot, SdfConversionError> {
        self.to_sdf_with_base_xml_and_options(base_sdf_xml, SdfExportOptions::default())
    }

    pub fn to_sdf_with_base_xml_and_options(
        &self,
        base_sdf_xml: Option<&str>,
        options: SdfExportOptions,
    ) -> Result<SdfRoot, SdfConversionError> {
        let get_anchor = |id: u32| -> Result<&Anchor, SdfConversionError> {
            self.get_anchor(id)
                .ok_or(SdfConversionError::BrokenAnchorReference(id))
        };
        let get_level = |id: u32| -> Result<&Level, SdfConversionError> {
            self.levels
                .get(&id)
                .ok_or(SdfConversionError::BrokenLevelReference(id))
        };
        let mut root: SdfRoot = match base_sdf_xml {
            Some(xml) => validate_base_sdf_xml(xml)?,
            None => WORLD_TEMPLATE
                .clone()
                .map_err(SdfConversionError::CorruptedWorldTemplate)?,
        };
        let world = root
            .world
            .first_mut()
            .ok_or(SdfConversionError::MissingWorldInBaseSdf)?;
        let mut min_elevation = f32::MAX;
        let mut max_elevation = f32::MIN;
        let mut toggle_floors_plugin = SdfPlugin {
            name: "toggle_floors".into(),
            filename: "toggle_floors".into(),
            ..Default::default()
        };
        let chargers_plugin = self.generate_chargers_plugin()?;
        world.plugin.push(chargers_plugin);
        // Only export default scenario into SDF for now
        let (_, default_scenario) = self
            .scenarios
            .first_key_value()
            .ok_or(SdfConversionError::UnableToFindScenario)?;
        for (level_id, level) in &self.levels {
            let mut level_model_names = vec![];
            let mut model_element_map = ElementMap::default();
            max_elevation = max_elevation.max(level.properties.elevation.0);
            min_elevation = min_elevation.min(level.properties.elevation.0);
            let mut floor_models_ele = XmlElement {
                name: "floor".into(),
                ..Default::default()
            };
            let level_model_name = &level.properties.name.0;
            floor_models_ele
                .attributes
                .insert("name".into(), level.properties.name.0.clone());
            floor_models_ele
                .attributes
                .insert("model_name".into(), level_model_name.clone());
            // Floors walls and static models are included in the level mesh
            world.model.push(SdfModel {
                name: level_model_name.clone(),
                r#static: Some(true),
                link: vec![SdfLink {
                    name: "link".into(),
                    collision: vec![SdfCollision {
                        name: "collision".into(),
                        geometry: SdfGeometry::Mesh(SdfMeshShape {
                            uri: format!("meshes/level_{}_collision.glb", level_id),
                            ..Default::default()
                        }),
                        surface: Some(SdfSurface {
                            contact: Some(SdfSurfaceContact {
                                collide_bitmask: Some("0x01".into()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }],
                    visual: vec![SdfVisual {
                        name: "visual".into(),
                        geometry: SdfGeometry::Mesh(SdfMeshShape {
                            uri: format!("meshes/level_{}_visual.glb", level_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            });
            for (model_instance_id, _) in &default_scenario.instances {
                let parented_model_instance = self.model_instances.get(model_instance_id).ok_or(
                    SdfConversionError::BrokenModelInstanceReference(*model_instance_id),
                )?;
                if parented_model_instance.parent != *level_id {
                    continue;
                }

                let Some(model_description_id) = parented_model_instance.bundle.description.0
                else {
                    continue;
                };
                let model_description_bundle =
                    self.model_descriptions.get(&model_description_id).ok_or(
                        SdfConversionError::BrokenModelDescriptionReference(*model_instance_id),
                    )?;

                if options.exclude_robots && self.robots.contains_key(&model_description_id) {
                    continue;
                }

                let mut added = false;
                // TODO(luca) We need this because there is no concept of ingestor or dispenser in
                // rmf_site yet. Remove when there is
                if model_description_bundle.source.0
                    == AssetSource::Search("OpenRobotics/TeleportIngestor".to_string())
                {
                    world.include.push(SdfWorldInclude {
                        uri: "model://TeleportIngestor".to_string(),
                        name: Some(parented_model_instance.bundle.name.0.clone()),
                        pose: Some(parented_model_instance.bundle.pose.to_sdf()),
                        ..Default::default()
                    });
                    added = true;
                } else if model_description_bundle.source.0
                    == AssetSource::Search("OpenRobotics/TeleportDispenser".to_string())
                {
                    world.include.push(SdfWorldInclude {
                        uri: "model://TeleportDispenser".to_string(),
                        name: Some(parented_model_instance.bundle.name.0.clone()),
                        pose: Some(parented_model_instance.bundle.pose.to_sdf()),
                        ..Default::default()
                    });
                    added = true;
                }
                // Non static models are included separately and are not part of the static world
                else if !model_description_bundle.is_static.0.0 {
                    let mut model_plugins: Vec<SdfPlugin> = Vec::new();
                    let mut slotcar_definition = None;
                    for (label, export_data) in parented_model_instance.bundle.export_data.0.iter()
                    {
                        let mut sdf_plugin = SdfPlugin {
                            name: label.clone(),
                            filename: "lib".to_string() + label + ".so",
                            ..Default::default()
                        };
                        if let ElementData::Nested(element_map) = export_data.data.clone() {
                            for element in element_map.all() {
                                sdf_plugin.elements.push(element.clone());
                            }
                        }
                        if label == "slotcar" {
                            slotcar_definition = Some(sdf_plugin);
                        } else {
                            model_plugins.push(sdf_plugin);
                        }
                    }
                    // For slotcar robots we just want to include them and add experimental
                    // params update
                    if let Some(slotcar) = slotcar_definition {
                        let mut replacement = SdfParams::default();
                        let mut plugin_element = XmlElement::default();
                        plugin_element
                            .attributes
                            .insert("name".into(), slotcar.name.clone());
                        plugin_element
                            .attributes
                            .insert("filename".into(), slotcar.filename);
                        plugin_element
                            .attributes
                            .insert("element_id".into(), slotcar.name);
                        plugin_element
                            .attributes
                            .insert("action".into(), "modify".into());
                        plugin_element.name = "plugin".into();
                        plugin_element.data = ElementData::Nested(slotcar.elements);
                        replacement.0.push(plugin_element);
                        let model_name = model_description_bundle.source.0.model_name();
                        world.include.push(SdfWorldInclude {
                            uri: format!("model://{}", model_name),
                            experimental_params: Some(replacement),
                            name: Some(parented_model_instance.bundle.name.0.clone()),
                            pose: Some(parented_model_instance.bundle.pose.to_sdf()),
                            ..Default::default()
                        });
                    } else {
                        world.model.push(SdfModel {
                            name: parented_model_instance.bundle.name.0.clone(),
                            r#static: Some(model_description_bundle.is_static.0.0),
                            pose: Some(parented_model_instance.bundle.pose.to_sdf()),
                            link: vec![SdfLink {
                                name: "link".into(),
                                collision: vec![SdfCollision {
                                    name: "collision".into(),
                                    geometry: SdfGeometry::Mesh(SdfMeshShape {
                                        uri: format!(
                                            "meshes/model_{}_collision.glb",
                                            model_description_id
                                        ),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                }],
                                visual: vec![SdfVisual {
                                    name: "visual".into(),
                                    geometry: SdfGeometry::Mesh(SdfMeshShape {
                                        uri: format!(
                                            "meshes/model_{}_visual.glb",
                                            model_description_id
                                        ),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                }],
                                ..Default::default()
                            }],
                            plugin: model_plugins,
                            ..Default::default()
                        });
                    }
                    added = true;
                }
                if added {
                    level_model_names.push(parented_model_instance.bundle.name.0.clone());
                }
            }
            // Now add all the doors
            for (door_id, door) in &level.doors {
                let left_anchor = get_anchor(door.anchors.left())?;
                let right_anchor = get_anchor(door.anchors.right())?;
                let door_model = make_sdf_door(
                    left_anchor,
                    right_anchor,
                    Vec3::new(0.0, 0.0, level.properties.elevation.0),
                    true,
                    &door.kind,
                    format!("door_{door_id}").as_str(),
                    door.name.0.as_str(),
                )?;
                level_model_names.push(door_model.name.clone());
                world.model.push(door_model);
            }
            for model_name in level_model_names.into_iter() {
                let model_element = XmlElement {
                    name: "model".into(),
                    attributes: [("name".into(), model_name.into())].into(),
                    ..Default::default()
                };
                model_element_map.push(model_element);
            }
            floor_models_ele.data = ElementData::Nested(model_element_map);
            toggle_floors_plugin.elements.push(floor_models_ele);
        }
        for (lift_id, lift) in &self.lifts {
            let get_lift_anchor = |id: u32| -> Result<&Anchor, SdfConversionError> {
                lift.cabin_anchors
                    .get(&id)
                    .ok_or(SdfConversionError::BrokenAnchorReference(id))
            };
            // Cabin
            let LiftCabin::Rect(ref cabin) = lift.properties.cabin;
            let pose = lift
                .properties
                .center(self)
                .ok_or(SdfConversionError::LiftParsingError(
                    lift.properties.name.0.clone(),
                ))?;
            let mut plugin = SdfPlugin {
                name: "register_component".into(),
                filename: "libregister_component.so".into(),
                ..Default::default()
            };
            let mut component = XmlElement {
                name: "component".into(),
                ..Default::default()
            };
            component.attributes.insert("name".into(), "Lift".into());
            let mut component_data = ElementMap::default();
            let mut elements = vec![];
            let lift_name = &lift.properties.name.0;
            elements.push(("lift_name", lift_name.clone()));
            let initial_floor = lift
                .properties
                .initial_level
                .0
                .and_then(|id| self.levels.get(&id))
                .map(|level| level.properties.name.0.clone())
                .or_else(|| {
                    lift.any_valid_level().and_then(|id| {
                        self.levels
                            .get(&id)
                            .map(|level| level.properties.name.0.clone())
                    })
                })
                .ok_or(SdfConversionError::MissingInitialLevel(lift_name.clone()))?;
            elements.push(("initial_floor", initial_floor));
            elements.push(("v_max_cabin", "2.0".to_string()));
            elements.push(("a_max_cabin", "1.2".to_string()));
            elements.push(("a_nom_cabin", "1.0".to_string()));
            elements.push(("dx_min_cabin", "0.001".to_string()));
            elements.push(("f_max_cabin", "25323.0".to_string()));
            elements.push(("cabin_joint_name", "cabin_joint".to_string()));
            let mut levels: BTreeMap<u32, ElementMap> = BTreeMap::new();
            let mut lift_models = Vec::new();
            let mut lift_joints = vec![SdfJoint {
                name: "cabin_joint".into(),
                r#type: "prismatic".into(),
                parent: "world".into(),
                child: "platform".into(),
                axis: Some(SdfJointAxis {
                    xyz: Vector3d::new(0.0, 0.0, 1.0),
                    limit: Some(SdfJointAxisLimit {
                        lower: -std::f64::INFINITY,
                        upper: std::f64::INFINITY,
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }];
            for (face, door_placement) in cabin.doors().iter() {
                let Some(door_placement) = door_placement else {
                    continue;
                };
                // TODO(luca) use door struct for offset / shift
                // TODO(luca) remove unwrap
                let door = lift.cabin_doors.get(&door_placement.door).unwrap();
                let cabin_door_name = format!("CabinDoor_{}_door_{}", lift_name, face.label());
                let cabin_mesh_prefix = format!("lift_{}_{}", lift_id, face.label());
                let left_anchor = get_lift_anchor(door.reference_anchors.left())?;
                let right_anchor = get_lift_anchor(door.reference_anchors.right())?;
                let x_offset = -face.u()
                    * (door_placement.thickness() / 2.0
                        + door_placement
                            .custom_gap
                            .unwrap_or_else(|| cabin.gap.unwrap_or(0.01)));
                let mut cabin_door = make_sdf_door(
                    left_anchor,
                    right_anchor,
                    x_offset,
                    false,
                    &door.kind,
                    &cabin_mesh_prefix,
                    &cabin_door_name,
                )?;
                for mut joint in cabin_door.joint.drain(..) {
                    // Move the joint to the lift and change its parenthood accordingly
                    joint.parent = "platform".into();
                    joint.child = format!("{}::{}", cabin_door.name, joint.child);
                    lift_joints.push(joint);
                }
                lift_models.push(cabin_door.into());
                for visit in door.visits.0.iter() {
                    let level = get_level(*visit)?;
                    let shaft_door_name = format!(
                        "ShaftDoor_{}_{}_door_{}",
                        level.properties.name.0,
                        lift_name,
                        face.label()
                    );
                    let left_anchor = get_lift_anchor(door.reference_anchors.left())?;
                    let right_anchor = get_lift_anchor(door.reference_anchors.right())?;
                    let shaft_door = make_sdf_door(
                        left_anchor,
                        right_anchor,
                        Vec3::from(pose.trans) + Vec3::new(0.0, 0.0, level.properties.elevation.0),
                        false,
                        &door.kind,
                        &cabin_mesh_prefix,
                        &shaft_door_name,
                    )?;
                    // Add the pose of the lift to have world coordinates
                    world.model.push(shaft_door);
                    // Add the shaft door to the level transparency plugin
                    toggle_floors_plugin.elements.for_each_mut("floor", |elem| {
                        if elem.attributes.get("name") == Some(&level.properties.name.0) {
                            if let ElementData::Nested(ref mut map) = elem.data {
                                map.push(XmlElement {
                                    name: "model".into(),
                                    attributes: [("name".into(), shaft_door_name.clone())].into(),
                                    ..Default::default()
                                });
                            }
                        }
                    });
                    let level = levels.entry(*visit).or_default();
                    let element = XmlElement {
                        name: "door_pair".into(),
                        attributes: [
                            ("cabin_door".to_string(), cabin_door_name.clone()),
                            ("shaft_door".to_string(), shaft_door_name),
                        ]
                        .into(),
                        ..Default::default()
                    };
                    level.push(element);
                }
            }
            for (key, door_pairs) in levels.into_iter() {
                let level = get_level(key)?;
                component_data.push(XmlElement {
                    name: "floor".into(),
                    attributes: [
                        ("name".to_string(), level.properties.name.0.clone()),
                        (
                            "elevation".to_string(),
                            level.properties.elevation.0.to_string(),
                        ),
                    ]
                    .into(),
                    data: ElementData::Nested(door_pairs),
                    ..Default::default()
                });
            }
            for (name, value) in elements.into_iter() {
                component_data.push(XmlElement {
                    name: name.into(),
                    data: ElementData::String(value),
                    ..Default::default()
                });
            }
            component.data = ElementData::Nested(component_data);
            plugin.elements.push(component);
            world.model.push(SdfModel {
                name: lift.properties.name.0.clone(),
                r#static: Some(lift.properties.is_static.0),
                pose: Some(pose.to_sdf()),
                link: vec![SdfLink {
                    name: "platform".into(),
                    collision: vec![SdfCollision {
                        name: "collision".into(),
                        geometry: SdfGeometry::Mesh(SdfMeshShape {
                            uri: format!("meshes/lift_{}.glb", lift_id),
                            ..Default::default()
                        }),
                        surface: Some(SdfSurface {
                            contact: Some(SdfSurfaceContact {
                                collide_bitmask: Some("0x04".into()),
                                ..Default::default()
                            }),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }],
                    visual: vec![SdfVisual {
                        name: "visual".into(),
                        geometry: SdfGeometry::Mesh(SdfMeshShape {
                            uri: format!("meshes/lift_{}.glb", lift_id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }],
                    inertial: Some(SdfInertial {
                        mass: Some(DEFAULT_CABIN_MASS),
                        inertia: Some(lift.properties.cabin.moment_of_inertia(DEFAULT_CABIN_MASS)),
                        ..Default::default()
                    }),
                    ..Default::default()
                }],
                joint: lift_joints,
                model: lift_models,
                plugin: vec![plugin],
                ..Default::default()
            });
            // TODO(luca) lifts in the legacy pipeline seem to also have a "ramp" joint to allow
            // easier transition of robots into lifts.
            // From tests simulation seems to also work without it, probably due to having changed
            // from full joint with wheel torques to just kinematic simulation for whole robots.
        }

        world.name = self.properties.name.0.clone();
        if let Some(gui) = world.gui.as_mut() {
            gui.plugin.push(toggle_floors_plugin);
            if let Some(minimal_scene) = gui
                .plugin
                .iter_mut()
                .find(|plugin| plugin.filename == "MinimalScene")
            {
                if let Some(camera_pose) = minimal_scene.elements.get_mut("camera_pose") {
                    if let Some(user_camera_pose) = self
                        .levels
                        .first_key_value()
                        .and_then(|(_, level)| level.user_camera_poses.values().next())
                    {
                        // TODO(luca) use level elevation here? It also seems that quaternion
                        // notation in Gazebo and Bevy is different, check
                        let mut pose = user_camera_pose.pose.clone();
                        pose.rot = Rotation::EulerExtrinsicXYZ([
                            Angle::Rad(0.0),
                            Angle::Rad(0.6),
                            Angle::Rad(1.57),
                        ]);
                        pose.trans[0] = pose.trans[0] + 10.0;
                        camera_pose.data = ElementData::String(pose.to_sdf().data);
                    }
                }
            }
        }
        Ok(root)
    }

    fn generate_chargers_plugin(&self) -> Result<SdfPlugin, SdfConversionError> {
        let get_anchor_and_elevations =
            |id: u32| -> Result<(&Anchor, Vec<f32>), SdfConversionError> {
                let (anchor, level) = self
                    .get_anchor_and_level(id)
                    .ok_or(SdfConversionError::BrokenAnchorReference(id))?;
                let elevations = if let Some(level) = level {
                    vec![level.properties.elevation.0]
                } else {
                    self.levels
                        .values()
                        .map(|l| l.properties.elevation.0)
                        .collect()
                };
                Ok((anchor, elevations))
            };
        let charger_locations: Vec<_> = self
            .navigation
            .guided
            .locations
            .values()
            .filter(|location| location.tags.0.iter().any(|tag| tag.is_charger()))
            .collect();
        let mut charger_plugin = SdfPlugin {
            name: "register_component".into(),
            filename: "libregister_component.so".into(),
            ..Default::default()
        };
        let mut component = XmlElement {
            name: "component".into(),
            ..Default::default()
        };
        component
            .attributes
            .insert("name".into(), "Chargers".into());
        let mut component_data = ElementMap::default();
        for location in charger_locations.iter() {
            let (anchor, elevations) = get_anchor_and_elevations(location.anchor.0)?;
            let tf = anchor.translation_for_category(Category::Site);
            for elevation in elevations.iter() {
                let element = XmlElement {
                    name: "rmf_charger".into(),
                    attributes: [
                        ("name".into(), location.name.0.clone()),
                        ("x".into(), tf[0].to_string()),
                        ("y".into(), tf[1].to_string()),
                        ("z".into(), elevation.to_string()),
                    ]
                    .into(),
                    ..Default::default()
                };
                component_data.push(element);
            }
        }
        component.data = ElementData::Nested(component_data);
        charger_plugin.elements.push(component);
        Ok(charger_plugin)
    }
}

#[cfg(test)]
mod tests {
    use crate::legacy::building_map::BuildingMap;
    use sdformat::yaserde;
    use testdir::testdir;

    #[test]
    fn serialize_sdf() {
        let data = std::fs::read("../../assets/demo_maps/office.building.yaml").unwrap();
        let map = BuildingMap::from_bytes(&data).unwrap();
        let site = map.to_site().unwrap();
        // Convert to an sdf
        let sdf = site.to_sdf().unwrap();
        let config = yaserde::ser::Config {
            perform_indent: true,
            write_document_declaration: true,
            ..Default::default()
        };
        let s = yaserde::ser::to_string_with_config(&sdf, &config).unwrap();
        let output_dir = testdir!();
        std::fs::write(output_dir.join("test.sdf"), s).unwrap();
    }

    #[test]
    fn serialize_sdf_with_default_base_xml() {
        let data = std::fs::read("../../assets/demo_maps/office.building.yaml").unwrap();
        let map = BuildingMap::from_bytes(&data).unwrap();
        let site = map.to_site().unwrap();
        // Convert to an sdf using to_sdf_with_base_xml(None)
        let sdf = site.to_sdf_with_base_xml(None).unwrap();
        let config = yaserde::ser::Config {
            perform_indent: true,
            write_document_declaration: true,
            ..Default::default()
        };
        let s = yaserde::ser::to_string_with_config(&sdf, &config).unwrap();
        let output_dir = testdir!();
        std::fs::write(output_dir.join("test.sdf"), s).unwrap();
    }

    #[test]
    fn serialize_sdf_with_custom_base() {
        let data = std::fs::read("../../assets/demo_maps/office.building.yaml").unwrap();
        let map = BuildingMap::from_bytes(&data).unwrap();
        let site = map.to_site().unwrap();

        let custom_base = r#"<?xml version="1.0" ?>
<sdf version="1.9">
    <world name="custom_world">
        <physics name="1ms" type="ignored">
            <max_step_size>0.001</max_step_size>
            <real_time_factor>1.0</real_time_factor>
            <real_time_update_rate>1000</real_time_update_rate>
        </physics>
        <gravity>0 0 -9.8</gravity>
        <magnetic_field>5.64e-6 2.29e-5 -4.24e-5</magnetic_field>
        <atmosphere type="adiabatic" />
        <scene>
            <ambient>1 1 1</ambient>
            <background>0.8 0.8 0.8</background>
            <grid>false</grid>
            <shadows>true</shadows>
        </scene>
        <light type="directional" name="sun">
            <cast_shadows>true</cast_shadows>
            <pose>0 0 10 0 0 0</pose>
            <diffuse>0.8 0.8 0.8 1</diffuse>
            <specular>0.2 0.2 0.2 1</specular>
            <attenuation>
                <range>1000</range>
                <constant>0.9</constant>
                <linear>0.01</linear>
                <quadratic>0.001</quadratic>
            </attenuation>
            <direction>-0.5 0.1 -0.9</direction>
        </light>
    </world>
</sdf>"#;

        let sdf = site.to_sdf_with_base_xml(Some(custom_base)).unwrap();
        assert_eq!(sdf.world[0].name, "building");
        assert_eq!(sdf.world[0].physics[0].name.as_deref(), Some("1ms"));
        assert_eq!(sdf.world[0].light[0].name, "sun");
    }

    #[test]
    fn serialize_sdf_with_missing_world_returns_error() {
        let data = std::fs::read("../../assets/demo_maps/office.building.yaml").unwrap();
        let map = BuildingMap::from_bytes(&data).unwrap();
        let site = map.to_site().unwrap();

        let base_without_world = r#"<?xml version="1.0" ?>
<sdf version="1.9">
</sdf>"#;

        let err = site
            .to_sdf_with_base_xml(Some(base_without_world))
            .unwrap_err();
        assert!(matches!(
            err,
            super::SdfConversionError::MissingWorldInBaseSdf
        ));
    }

    #[test]
    fn serialize_sdf_with_site_base_sdf_property() {
        let data = std::fs::read("../../assets/demo_maps/office.building.yaml").unwrap();
        let map = BuildingMap::from_bytes(&data).unwrap();
        let mut site = map.to_site().unwrap();

        let custom_base = r#"<?xml version="1.0" ?>
<sdf version="1.9">
    <world name="embedded_world">
        <physics name="2ms" type="ignored">
            <max_step_size>0.002</max_step_size>
            <real_time_factor>1.0</real_time_factor>
            <real_time_update_rate>500</real_time_update_rate>
        </physics>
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

        site.properties.base_sdf = crate::BaseSdf::Xml(custom_base.to_string());
        let json = site.to_bytes_json().unwrap();
        let roundtripped = crate::Site::from_bytes_json(&json).unwrap();
        assert_eq!(
            roundtripped.properties.base_sdf,
            crate::BaseSdf::Xml(custom_base.to_string())
        );

        let sdf = roundtripped.to_sdf().unwrap();
        assert_eq!(sdf.world[0].physics[0].name.as_deref(), Some("2ms"));
    }

    #[test]
    fn serialize_sdf_with_empty_or_invalid_base_sdf_returns_error() {
        let data = std::fs::read("../../assets/demo_maps/office.building.yaml").unwrap();
        let map = BuildingMap::from_bytes(&data).unwrap();
        let mut site = map.to_site().unwrap();

        // Empty file path
        site.properties.base_sdf = crate::BaseSdf::File(std::path::PathBuf::new());
        assert!(matches!(
            site.to_sdf().unwrap_err(),
            super::SdfConversionError::CorruptedBaseSdf(_)
        ));

        // Nonexistent file path
        site.properties.base_sdf =
            crate::BaseSdf::File(std::path::PathBuf::from("nonexistent_base_sdf_file.sdf"));
        assert!(matches!(
            site.to_sdf().unwrap_err(),
            super::SdfConversionError::CorruptedBaseSdf(_)
        ));

        // Directory instead of a file
        site.properties.base_sdf = crate::BaseSdf::File(std::path::PathBuf::from("../../assets"));
        assert!(matches!(
            site.to_sdf().unwrap_err(),
            super::SdfConversionError::CorruptedBaseSdf(_)
        ));

        // Empty XML
        site.properties.base_sdf = crate::BaseSdf::Xml("   ".to_string());
        assert!(matches!(
            site.to_sdf().unwrap_err(),
            super::SdfConversionError::CorruptedBaseSdf(_)
        ));
    }

    #[test]
    fn serialize_sdf_excludes_robots_when_enabled() {
        use crate::{
            Affiliation, AssetSource, ExportData, Inclusion, InstanceModifier, IsStatic,
            ModelDescriptionBundle, ModelInstance, ModelProperty, NameInSite, Parented, Pose,
            Robot, Scenario, SdfExportOptions, Site,
        };
        use sdformat::{ElementData, ElementMap, XmlElement};
        use std::collections::HashMap;

        let mut site = Site::blank_L1("robot_filter_test".to_owned());
        let level_id = *site.levels.keys().next().unwrap();

        // 1. Static scene object (non-robot)
        site.model_descriptions.insert(
            10,
            ModelDescriptionBundle {
                name: NameInSite("workcell".to_owned()),
                source: ModelProperty(AssetSource::Search("workcell".to_owned())),
                is_static: ModelProperty(IsStatic(true)),
                ..Default::default()
            },
        );
        // 2. Non-static dynamic prop (non-robot, e.g., cart/pallet)
        site.model_descriptions.insert(
            11,
            ModelDescriptionBundle {
                name: NameInSite("cart".to_owned()),
                source: ModelProperty(AssetSource::Search("cart".to_owned())),
                is_static: ModelProperty(IsStatic(false)),
                ..Default::default()
            },
        );
        // 3. Slotcar robot
        site.model_descriptions.insert(
            12,
            ModelDescriptionBundle {
                name: NameInSite("slotcar_bot".to_owned()),
                source: ModelProperty(AssetSource::Search("slotcar_bot".to_owned())),
                is_static: ModelProperty(IsStatic(false)),
                ..Default::default()
            },
        );
        site.robots.insert(12, Robot::default());
        // 4. Generic non-slotcar robot
        site.model_descriptions.insert(
            13,
            ModelDescriptionBundle {
                name: NameInSite("generic_bot".to_owned()),
                source: ModelProperty(AssetSource::Search("generic_bot".to_owned())),
                is_static: ModelProperty(IsStatic(false)),
                ..Default::default()
            },
        );
        site.robots.insert(13, Robot::default());

        let mut slotcar_export = HashMap::new();
        slotcar_export.insert(
            "slotcar".to_owned(),
            XmlElement {
                data: ElementData::Nested(ElementMap::default()),
                ..Default::default()
            },
        );

        site.model_instances.insert(
            100,
            Parented {
                parent: level_id,
                bundle: ModelInstance {
                    name: NameInSite("workcell_0".to_owned()),
                    pose: Pose::default(),
                    description: Affiliation(Some(10)),
                    ..Default::default()
                },
            },
        );
        site.model_instances.insert(
            101,
            Parented {
                parent: level_id,
                bundle: ModelInstance {
                    name: NameInSite("cart_0".to_owned()),
                    pose: Pose::default(),
                    description: Affiliation(Some(11)),
                    ..Default::default()
                },
            },
        );
        site.model_instances.insert(
            102,
            Parented {
                parent: level_id,
                bundle: ModelInstance {
                    name: NameInSite("slotcar_bot_0".to_owned()),
                    pose: Pose::default(),
                    description: Affiliation(Some(12)),
                    export_data: ExportData(slotcar_export),
                    ..Default::default()
                },
            },
        );
        site.model_instances.insert(
            103,
            Parented {
                parent: level_id,
                bundle: ModelInstance {
                    name: NameInSite("generic_bot_0".to_owned()),
                    pose: Pose::default(),
                    description: Affiliation(Some(13)),
                    ..Default::default()
                },
            },
        );

        let mut scenario = Scenario::default();
        for id in [100, 101, 102, 103] {
            scenario.instances.insert(
                id,
                InstanceModifier {
                    inclusion: Some(Inclusion::Included),
                    ..Default::default()
                },
            );
        }
        site.scenarios.insert(1, scenario);

        // Default behavior (exclude_robots: false) keeps both robots and the dynamic prop
        let with_robots = site
            .to_sdf_with_base_xml_and_options(
                None,
                SdfExportOptions {
                    exclude_robots: false,
                },
            )
            .unwrap();
        let world_with = &with_robots.world[0];
        assert!(
            world_with
                .include
                .iter()
                .any(|inc| inc.name.as_deref() == Some("slotcar_bot_0"))
        );
        assert!(world_with.model.iter().any(|m| m.name == "generic_bot_0"));
        assert!(world_with.model.iter().any(|m| m.name == "cart_0"));

        // With exclude_robots: true, both robots are skipped while the dynamic prop and level remain
        let without_robots = site
            .to_sdf_with_base_xml_and_options(
                None,
                SdfExportOptions {
                    exclude_robots: true,
                },
            )
            .unwrap();
        let world_without = &without_robots.world[0];
        assert!(world_without.include.is_empty());
        assert!(
            !world_without
                .model
                .iter()
                .any(|m| m.name == "generic_bot_0" || m.name == "slotcar_bot_0")
        );
        assert!(world_without.model.iter().any(|m| m.name == "cart_0"));
        assert!(world_without.model.iter().any(|m| m.name == "L1"));

        // Verify toggle_floors GUI plugin also omits excluded robots while retaining cart_0
        let gui_xml = yaserde::ser::to_string(&without_robots).unwrap();
        assert!(!gui_xml.contains("slotcar_bot_0"));
        assert!(!gui_xml.contains("generic_bot_0"));
        assert!(gui_xml.contains("cart_0"));
    }
}

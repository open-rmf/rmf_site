/*
 * Copyright (C) 2025 Open Source Robotics Foundation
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

use bevy::prelude::*;
use bevy_rich_text3d::Text3d;

use crate::WorkspaceSaver;

use crate::{
    site::{
        resolve_and_read_base_sdf_file, DefaultFile, DoorType, GlobalFloorVisibility,
        LayerVisibility, ModelLoadingState,
    },
    Autoload, WorkspaceLoader,
};
use crossflow::Promise;
use rmf_site_format::{BaseSdf, NameOfSite, SdfExportOptions};

/// Manages a simple state machine where we:
///   * Wait for a few iterations,
///   * Make sure the world is loaded.
///   * Send a save event.
///   * Wait for a few iterations.
///   * Exit.
//
// TODO(@mxgrey): Introduce a "workspace has finished loading" event, and create
// a workflow that reacts to that event.
#[derive(Resource)]
pub struct HeadlessExportState {
    iterations: u32,
    world_loaded: bool,
    export_request_sent: bool,
    sdf_target_path: Option<String>,
    sdf_base_path: Option<String>,
    override_base_sdf: bool,
    sdf_export_options: SdfExportOptions,
    nav_target_path: Option<String>,
    save_target_path: Option<String>,
    loading: Option<Promise<()>>,
}

impl HeadlessExportState {
    pub fn new(
        sdf_target_path: Option<String>,
        sdf_base_path: Option<String>,
        override_base_sdf: bool,
        nav_target_path: Option<String>,
        save_target_path: Option<String>,
    ) -> Self {
        Self {
            iterations: 0,
            world_loaded: false,
            export_request_sent: false,
            sdf_target_path,
            sdf_base_path,
            override_base_sdf,
            sdf_export_options: SdfExportOptions::default(),
            nav_target_path,
            save_target_path,
            loading: None,
        }
    }

    pub fn with_sdf_export_options(mut self, options: SdfExportOptions) -> Self {
        self.sdf_export_options = options;
        self
    }
}

pub fn headless_export(
    mut workspace_saver: WorkspaceSaver,
    mut exit: EventWriter<bevy::app::AppExit>,
    missing_models: Query<(), With<ModelLoadingState>>,
    mut export_state: ResMut<HeadlessExportState>,
    sites: Query<(Entity, &NameOfSite, &BaseSdf, Option<&DefaultFile>)>,
    autoload: Option<ResMut<Autoload>>,
    mut workspace_loader: WorkspaceLoader,
    mut floor_visibilities: Query<&mut GlobalFloorVisibility>,
    mut doors: Query<&mut DoorType>,
    texts: Query<Entity, With<Text3d>>,
    mut commands: Commands,
) {
    let Some(mut autoload) = autoload else {
        error!("Cannot perform a headless export since Autoload was not used");
        exit.write(bevy::app::AppExit::error());
        return;
    };

    if let Some(filename) = autoload.filename.take() {
        export_state.loading = Some(workspace_loader.load_from_path(filename));
    }

    if export_state
        .loading
        .as_mut()
        .is_some_and(|promise| promise.peek().is_pending())
    {
        // Do not iterate while the promise of loading the file is still pending.
        // It involves async tasks which might not align with frame cycles,
        // especially on single-threaded machines.
        return;
    }

    let is_for_simulation =
        export_state.sdf_target_path.is_some() && export_state.save_target_path.is_none();

    if is_for_simulation {
        for mut vis in &mut floor_visibilities {
            // Make all floors opaque during headless export
            vis.general = LayerVisibility::Opaque;
            vis.without_drawings = LayerVisibility::Opaque;
        }

        for mut door in &mut doors {
            // Set all doors to closed during headless export so that their joints
            // are aligned correctly.
            door.set_closed();
        }

        for text in &texts {
            // Remove visual cue text from objects before exporting
            commands.entity(text).despawn();
        }
    }

    export_state.iterations += 1;
    if export_state.iterations < 5 {
        // Do at least five iterations before exporting to give all systems a
        // chance to run and settle.
        //
        // We should consider designing a more rigorous event-driven system instead
        // of relying on the regular schedule.
        return;
    }
    if sites.is_empty() {
        error!("No site is loaded so we cannot export anything");
        exit.write(bevy::app::AppExit::error());
        return;
    }

    if missing_models.is_empty() {
        if !export_state.world_loaded {
            export_state.iterations = 0;
            export_state.world_loaded = true;
        } else {
            if !export_state.export_request_sent && export_state.iterations > 5 {
                if let Some(sdf_target_path) = &export_state.sdf_target_path {
                    if sdf_target_path.trim().is_empty() {
                        error!("--export-sdf target path cannot be empty");
                        exit.write(bevy::app::AppExit::error());
                        return;
                    }

                    let path = std::path::PathBuf::from(sdf_target_path.clone());
                    if path.exists() && !path.is_dir() {
                        error!("SDF can only be exported to a folder: {}", path.display());
                        exit.write(bevy::app::AppExit::error());
                        return;
                    }

                    if let Some(base_path_str) = &export_state.sdf_base_path {
                        if !export_state.override_base_sdf
                            && sites
                                .iter()
                                .any(|(_, _, base_sdf, _)| !base_sdf.is_default())
                        {
                            error!(
                                "The site already has a base SDF saved in it, \
                                but --base-sdf was specified on the command line. \
                                Add --override-base-sdf to override the site's saved base SDF."
                            );
                            exit.write(bevy::app::AppExit::error());
                            return;
                        }

                        let base_path = std::path::PathBuf::from(base_path_str);
                        if let Err(err) = resolve_and_read_base_sdf_file(&base_path, None) {
                            error!("{err}");
                            exit.write(bevy::app::AppExit::error());
                            return;
                        }
                    } else {
                        for (_, _, base_sdf, default_file) in &sites {
                            match base_sdf {
                                BaseSdf::Default => {}
                                BaseSdf::File(site_base_path) => {
                                    if let Err(err) =
                                        resolve_and_read_base_sdf_file(site_base_path, default_file)
                                    {
                                        error!("{err}");
                                        exit.write(bevy::app::AppExit::error());
                                        return;
                                    }
                                }
                                BaseSdf::Xml(xml) => {
                                    if let Err(err) =
                                        rmf_site_format::sdf::validate_base_sdf_xml(xml)
                                    {
                                        error!("Invalid embedded base SDF XML: {err}");
                                        exit.write(bevy::app::AppExit::error());
                                        return;
                                    }
                                }
                            }
                        }
                    }

                    let base_path = export_state
                        .sdf_base_path
                        .as_ref()
                        .map(std::path::PathBuf::from);
                    workspace_saver.export_sdf_to_path(
                        path,
                        base_path,
                        export_state.sdf_export_options,
                    );
                }

                if let Some(nav_target_path) = &export_state.nav_target_path {
                    let path = std::path::PathBuf::from(nav_target_path.clone());
                    workspace_saver.export_nav_graphs_to_path(path);
                }

                if let Some(save_target_path) = &export_state.save_target_path {
                    let path = std::path::PathBuf::from(save_target_path.clone());
                    workspace_saver.save_to_path(path);
                }

                export_state.export_request_sent = true;
                export_state.iterations = 0;
            } else if export_state.export_request_sent && export_state.iterations > 5 {
                exit.write(bevy::app::AppExit::Success);
            }
        }
    }
}

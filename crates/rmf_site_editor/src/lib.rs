use bevy::{
    app::ScheduleRunnerPlugin, asset::UnapprovedPathMode, log::LogPlugin,
    pbr::DirectionalLightShadowMap, prelude::*,
};
use bevy_egui::EguiPlugin;
#[cfg(not(target_arch = "wasm32"))]
use clap::Parser;
use main_menu::MainMenuPlugin;

pub mod aabb;
pub mod autoload;
pub use autoload::*;

pub mod asset_loaders;
use asset_loaders::*;

pub mod exit_confirmation;
use exit_confirmation::ExitConfirmationPlugin;

// Bevy plugins that are public dependencies, mixing versions won't work for downstream users
pub use bevy;
pub use bevy_egui;
pub use bevy_rich_text3d::Text3dPlugin;
pub use crossflow;

pub mod keyboard;
use keyboard::*;
pub mod color_picker;

pub mod widgets;
use rmf_site_animate::VisualCueAnimationsPlugin;
use widgets::*;
pub mod occupancy;
use occupancy::OccupancyPlugin;
pub mod issue;
use issue::*;

pub mod layers;

pub mod demo_world;
pub mod log;
mod recency;
use log::LogHistoryPlugin;
use recency::*;

pub mod interaction;
pub mod main_menu;
pub mod site;

pub mod workspace;
use workspace::*;

pub mod sdf_loader;

pub mod site_asset_io;
use sdf_loader::*;

pub mod wireframe;
use wireframe::*;

use aabb::AabbUpdatePlugin;
use interaction::InteractionPlugin;
use site::{OSMViewPlugin, PolygonNavPlugin, SitePlugin};
use site_asset_io::SiteAssetIoPlugin;

pub mod mapf_rse;
use mapf_rse::NegotiationPlugin;

pub mod osm_slippy_map;
use bevy::render::{
    batching::gpu_preprocessing::{GpuPreprocessingMode, GpuPreprocessingSupport},
    render_resource::{AddressMode, SamplerDescriptor},
    settings::{WgpuFeatures, WgpuSettings},
    RenderApp, RenderPlugin,
};
pub use osm_slippy_map::*;

#[derive(Debug, Clone, Copy, Resource)]
pub struct DebugMode(pub bool);

impl FromWorld for DebugMode {
    fn from_world(_: &mut World) -> Self {
        DebugMode(false)
    }
}

#[cfg_attr(not(target_arch = "wasm32"), derive(Parser))]
pub struct CommandLineArgs {
    /// Filename of a Site (.site.json) or Building (.building.yaml) file to load.
    /// Exclude this argument to get the main menu.
    pub filename: Option<String>,
    /// Name of a Site (.site.json) file to import on top of the base FILENAME.
    #[cfg_attr(not(target_arch = "wasm32"), arg(short, long))]
    pub import: Option<String>,
    /// Run in headless mode and export the loaded site to the requested path.
    /// This requires you to specify FILENAME, and it can be used with export_nav.
    #[cfg_attr(not(target_arch = "wasm32"), arg(long))]
    pub export_sdf: Option<String>,
    /// Run in headless mode and export the nav graphs to the requested path.
    /// This requires you to specify FILENAME, and it can be used with export_sdf.
    #[cfg_attr(not(target_arch = "wasm32"), arg(long))]
    pub export_nav: Option<String>,
    /// Base SDF file to use when exporting. If not specified, the base SDF saved inside the site
    /// file (as a file path or embedded XML) is used, or the default base world if none is saved.
    /// If a base SDF is already saved inside the site file, specifying this option will cause an
    /// error unless `--override-base-sdf` is also passed.
    #[cfg_attr(not(target_arch = "wasm32"), arg(long, requires = "export_sdf"))]
    pub base_sdf: Option<String>,
    /// Override the base SDF saved inside the site file with the file specified by --base-sdf.
    #[cfg_attr(
        not(target_arch = "wasm32"),
        arg(long, default_value_t = false, requires = "export_sdf")
    )]
    pub override_base_sdf: bool,
    /// Exclude model instances whose affiliated model description has the Robot property when
    /// exporting to SDF.
    #[cfg_attr(
        not(target_arch = "wasm32"),
        arg(long, default_value_t = false, requires = "export_sdf")
    )]
    pub exclude_robots: bool,
}

#[derive(Clone, Default, Eq, PartialEq, Debug, Hash, States)]
pub enum AppState {
    #[default]
    MainMenu,
    SiteEditor,
    SiteVisualizer,
    SiteDrawingEditor,
}

impl AppState {
    pub fn in_displaying_mode() -> impl Condition<()> {
        IntoSystem::into_system(|state: Res<State<AppState>>| match state.get() {
            AppState::MainMenu => false,
            AppState::SiteEditor | AppState::SiteVisualizer | AppState::SiteDrawingEditor => true,
        })
    }
}

fn handle_errors(error: BevyError, ctx: bevy::ecs::error::ErrorContext) {
    warn!(
        "Encountered an error in {} `{}`: {}",
        ctx.kind(),
        ctx.name(),
        error
    );
}

pub fn run(command_line_args: Vec<String>) {
    bevy::ecs::error::GLOBAL_ERROR_HANDLER
        .set(handle_errors)
        .expect("The error handler can only be set once, globally.");
    let mut app = App::new();
    app.add_plugins(SiteEditor::from_cli_args(command_line_args));
    app.run();
}

#[derive(Default)]
pub struct SiteEditor {
    /// Contains Some(path) if the site editor is running in headless mode
    /// exporting its site as an SDF.
    export_sdf: Option<String>,
    /// Contains Some(path) if the site editor is running in headless mode
    /// using a custom base SDF.
    base_sdf: Option<String>,
    /// Whether to override a base SDF already saved in the site file when
    /// `base_sdf` is specified.
    override_base_sdf: bool,
    /// Whether to exclude model instances whose description has the Robot property when exporting
    /// to SDF.
    exclude_robots: bool,
    /// Contains Some(path) if the site editor is running in headless mode
    /// exporting its nav graphs.
    export_nav: Option<String>,
    autoload: Option<Autoload>,
    /// Contains Some(path) if the site editor is running in headless mode and
    /// saving the contents of the site as a new path. This is primarily used
    /// for unit testing.
    save_as_path: Option<String>,
}

impl SiteEditor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_cli_args(command_line_args: Vec<String>) -> Self {
        let mut _export_sdf = None;
        let mut _base_sdf = None;
        let mut _override_base_sdf = false;
        let mut _exclude_robots = false;
        let mut _export_nav = None;
        let mut autoload = None;

        #[cfg(not(target_arch = "wasm32"))]
        {
            let command_line_args = CommandLineArgs::parse_from(command_line_args);
            if let Some(path) = command_line_args.filename {
                autoload = Some(Autoload::file(
                    path.into(),
                    command_line_args.import.map(Into::into),
                ));
            }
            _export_sdf = command_line_args.export_sdf;
            _base_sdf = command_line_args.base_sdf;
            _override_base_sdf = command_line_args.override_base_sdf;
            _exclude_robots = command_line_args.exclude_robots;
            _export_nav = command_line_args.export_nav;
        }

        Self {
            export_sdf: _export_sdf,
            base_sdf: _base_sdf,
            override_base_sdf: _override_base_sdf,
            exclude_robots: _exclude_robots,
            export_nav: _export_nav,
            autoload,
            save_as_path: None,
        }
    }

    pub fn export_sdf(mut self, export_to_file: Option<String>) -> Self {
        self.export_sdf = export_to_file;
        self
    }

    pub fn base_sdf(mut self, base_file: Option<String>) -> Self {
        self.base_sdf = base_file;
        self
    }

    pub fn override_base_sdf(mut self, override_base: bool) -> Self {
        self.override_base_sdf = override_base;
        self
    }

    pub fn exclude_robots(mut self, exclude: bool) -> Self {
        self.exclude_robots = exclude;
        self
    }

    pub fn export_nav(mut self, export_to_file: Option<String>) -> Self {
        self.export_nav = export_to_file;
        self
    }

    pub fn save_as_path(mut self, path: Option<String>) -> Self {
        self.save_as_path = path;
        self
    }

    pub fn is_headless(&self) -> bool {
        self.is_headless_export()
    }

    // This is a separate function from is_headless just in case there are other
    // reasons to run headless in the future, e.g. headless simulation.
    pub fn is_headless_export(&self) -> bool {
        self.export_sdf.is_some() || self.export_nav.is_some() || self.save_as_path.is_some()
    }
}

impl Plugin for SiteEditor {
    fn build(&self, app: &mut App) {
        if let Some(autoload) = self.autoload.clone() {
            app.insert_resource(autoload);
        }
        let mut plugins = DefaultPlugins
            .set(AssetPlugin {
                unapproved_path_mode: UnapprovedPathMode::Deny,
                ..Default::default()
            })
            .build();

        let headless = {
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.is_headless()
            }
            #[cfg(target_arch = "wasm32")]
            {
                false
            }
        };
        plugins = if headless {
            plugins
                .set(WindowPlugin {
                    primary_window: None,
                    exit_condition: bevy::window::ExitCondition::DontExit,
                    close_when_requested: false,
                })
                .disable::<bevy::winit::WinitPlugin>()
        } else {
            plugins.set(WindowPlugin {
                primary_window: Some(Window {
                    title: "RMF Site Editor".to_owned(),
                    #[cfg(not(target_arch = "wasm32"))]
                    resolution: (1600., 900.).into(),
                    #[cfg(target_arch = "wasm32")]
                    canvas: Some(String::from("#rmf_site_editor_canvas")),
                    #[cfg(target_arch = "wasm32")]
                    fit_canvas_to_parent: true,
                    ..default()
                }),
                close_when_requested: false,
                ..default()
            })
        };
        app.add_plugins((
            SiteAssetIoPlugin,
            plugins
                .disable::<LogPlugin>()
                .set(ImagePlugin {
                    default_sampler: SamplerDescriptor {
                        address_mode_u: AddressMode::Repeat,
                        address_mode_v: AddressMode::Repeat,
                        address_mode_w: AddressMode::Repeat,
                        ..Default::default()
                    }
                    .into(),
                })
                .set(RenderPlugin {
                    render_creation: WgpuSettings {
                        #[cfg(not(target_arch = "wasm32"))]
                        features: WgpuFeatures::POLYGON_MODE_LINE,
                        ..default()
                    }
                    .into(),
                    ..default()
                }),
        ));

        app.insert_resource(DirectionalLightShadowMap { size: 2048 })
            .init_state::<AppState>()
            .add_plugins((
                AssetLoadersPlugin,
                LogHistoryPlugin,
                AabbUpdatePlugin,
                EguiPlugin {
                    enable_multipass_for_primary_context: false,
                },
                ExitConfirmationPlugin,
                EditorInputPlugin,
                SitePlugin,
                PolygonNavPlugin,
                InteractionPlugin::new().headless(self.is_headless()),
                VisualCueAnimationsPlugin,
                OccupancyPlugin,
                WorkspacePlugin,
                IssuePlugin,
                crossflow::CrossflowPlugin::default(),
            ));

        // Load font for wasm
        app.insert_resource(bevy_rich_text3d::LoadFonts {
            font_embedded: vec![include_bytes!("../../../assets/fonts/FiraSans-Regular.ttf")],
            ..Default::default()
        });
        app.add_plugins(Text3dPlugin {
            load_system_fonts: true,
            ..Default::default()
        });

        if self.is_headless() {
            // Turn off GPU preprocessing in headless mode so that this can
            // work in GitHub CI. Without this, we were encountering this error:
            // https://github.com/bevyengine/bevy/issues/18932
            app.sub_app_mut(RenderApp)
                .insert_resource(GpuPreprocessingSupport {
                    max_supported_mode: GpuPreprocessingMode::None,
                });
        } else {
            // Turn on plugins used by the GUI.
            app.add_plugins((StandardUiPlugin::default(), MainMenuPlugin))
                // Note order matters, plugins that edit the menus must be initialized after the UI
                .add_plugins((site::ViewMenuPlugin, OSMViewPlugin, SiteWireframePlugin))
                .add_plugins(NegotiationPlugin::default());
        }

        if self.is_headless_export() {
            // We really don't need a high update rate here since we are IO bound, set a low rate
            // to save CPU.
            // TODO(luca) this still seems to take quite some time, check where the bottleneck is.
            app.add_plugins(ScheduleRunnerPlugin::run_loop(
                std::time::Duration::from_secs_f64(1.0 / 10.0),
            ));
            app.insert_resource(
                site::HeadlessExportState::new(
                    self.export_sdf.clone(),
                    self.base_sdf.clone(),
                    self.override_base_sdf,
                    self.export_nav.clone(),
                    self.save_as_path.clone(),
                )
                .with_sdf_export_options(rmf_site_format::SdfExportOptions {
                    exclude_robots: self.exclude_robots,
                }),
            );
            app.add_systems(Last, site::headless_export);
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn cli_base_sdf_requires_export_sdf() {
        assert!(CommandLineArgs::try_parse_from([
            "rmf_site_editor",
            "office.site.json",
            "--base-sdf",
            "base.sdf",
        ])
        .is_err());

        assert!(CommandLineArgs::try_parse_from([
            "rmf_site_editor",
            "office.site.json",
            "--override-base-sdf",
        ])
        .is_err());

        let args = CommandLineArgs::try_parse_from([
            "rmf_site_editor",
            "office.site.json",
            "--export-sdf",
            "out_dir",
            "--base-sdf",
            "base.sdf",
            "--override-base-sdf",
        ])
        .unwrap();
        assert_eq!(args.export_sdf.as_deref(), Some("out_dir"));
        assert_eq!(args.base_sdf.as_deref(), Some("base.sdf"));
        assert!(args.override_base_sdf);
        assert!(!args.exclude_robots);
    }

    #[test]
    fn cli_exclude_robots_requires_export_sdf() {
        assert!(CommandLineArgs::try_parse_from([
            "rmf_site_editor",
            "office.site.json",
            "--exclude-robots",
        ])
        .is_err());

        let args = CommandLineArgs::try_parse_from([
            "rmf_site_editor",
            "office.site.json",
            "--export-sdf",
            "out_dir",
            "--exclude-robots",
        ])
        .unwrap();
        assert_eq!(args.export_sdf.as_deref(), Some("out_dir"));
        assert!(args.exclude_robots);
    }
}

use sh_assets::i18n::{self as lang, ExpectText as _};
mod area;
mod camp;
mod combat_orders;
mod draft_tools;
mod draft_arrows;
mod draft_drag;
mod draft_remove;
mod draft_stroke;
mod expedition;
mod placement;
mod placement_drag;
mod placement_hint;
mod restock;
mod cursors;
mod diagnostics;
mod loading;
mod input;
mod picking;
mod blueprints;
mod template_preview;
mod map_preview;
mod mods;
mod saves;
mod shortcuts;
mod stairs;
mod walk;
#[cfg(target_os = "windows")]
mod window_size;

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use glam::{IVec2, IVec3, Mat4, Vec2, Vec3};
use sh_assets::{AssetDatabase, AssetPaths};
use sh_assets::building_template::{BrushCache, TowerLayout};
use sh_net::{HostNetworkServer, RemoteClientSession};
use sh_mods::ModRuntime;
use sh_sim::installation::{ItemSource, StockSelection};
use sh_sim::{
    EmbarkConfig, GameWorld, KingdomKind, PlayerCommand, SaveSlotMeta, SimEvent,
    StressColonyInit, StressScenario, VoxelRayHit, list_save_slots,
};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{DeviceEvent, DeviceId, ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::keyboard::{ModifiersState, PhysicalKey};
use crate::settings::hotkeys::{Hold, PressedKeys, held};
use winit::window::{Fullscreen, Window, WindowId};

use crate::audio::{AudioEngine, BgmTrack, SfxKind};
use crate::camera::OrbitCamera;
use crate::model_cache::ModelCache;
use crate::renderer::{FurniturePreview, OverlayBox, VulkanRenderer};
use crate::settings::GameSettings;
use crate::stress_bench::{ConstructionTest, StressBenchPhase, StressBenchState};
use crate::ui::{
    CraftQueueOp, DebugScene, ScreenState, SelectedTarget, ToolMode, UiState, build_ui,
};
use crate::ui_game_skin::configure_egui_style;
use crate::ui_assets::UiTextures;
use crate::ui_settlement::SettlementMapCache;
use crate::vfx::ParticleSystem;
use picking::pick_world_target;


//建造场景只需工地编号，性能压测另外记录初始化耗时。
enum DebugInit {
    Construction(u32, ConstructionTest),
    Stress(StressColonyInit, f32),
}

//后台生成的地图及其调试场景。
struct LoadedWorldPayload {
    world: GameWorld,
    debug_init: Option<DebugInit>,
}

//开局和读档共用异步加载界面。读档失败时保留之前的世界和界面。
struct AsyncWorldLoader {
    title: String,
    progress: Arc<Mutex<(f32, String)>>,
    rx: mpsc::Receiver<Result<LoadedWorldPayload, String>>,
    restore_from: Option<ScreenState>,
    ready_payload: Option<LoadedWorldPayload>,
    display_progress: f32,
    elapsed: f32,
    bg_seed: usize,
}

//应用生命周期内固定外部路径，重载仅更新选中的模组。
pub struct GameApp {
    paths: AssetPaths,
    initial_settings: GameSettings,
    assets: Option<AssetDatabase>,
    boot: Option<loading::Boot>,
    state: Option<RunningState>,
}

//失焦时窗口可能仍然可见。仅在最小化或完全遮挡时停用交换链。
#[derive(Clone, Copy, PartialEq, Eq)]
enum SurfaceState { Ready, Hidden, Refresh }

impl SurfaceState {
    //恢复、切屏和缩放可能接连到达，取帧前只按最终客户区配置一次。
    fn update(&mut self, window: &Window, event: &WindowEvent) -> Option<winit::dpi::PhysicalSize<u32>> {
        match event {
            WindowEvent::Occluded(true) => *self = Self::Hidden,
            WindowEvent::Resized(size) if size.width == 0 || size.height == 0 => *self = Self::Hidden,
            WindowEvent::Focused(true) | WindowEvent::Occluded(false)
            | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                *self = Self::Refresh;
                window.request_redraw();
            }
            WindowEvent::RedrawRequested if *self == Self::Refresh => {
                let size = window.inner_size();
                if size.width == 0 || size.height == 0 || window.is_minimized() == Some(true) {
                    *self = Self::Hidden;
                } else {
                    *self = Self::Ready;
                    return Some(size);
                }
            }
            _ => {}
        }
        None
    }
}

struct RunningState {
    project_root: PathBuf,
    surface_state: SurfaceState,
    window: Arc<Window>,
    renderer: VulkanRenderer,
    egui_ctx: egui::Context,
    egui_winit: egui_winit::State,
    ui_textures: UiTextures,
    game_cursors: cursors::GameCursors,
    ui_state: UiState,
    stress_bench: StressBenchState,
    profiler: crate::profiler::Monitor,
    settings: GameSettings,
    embark: EmbarkConfig,
    map_cache: SettlementMapCache,
    loader: Option<AsyncWorldLoader>,
    mod_job: Option<loading::Job>,
    shell_time: f32,
    audio: AudioEngine,
    particles: ParticleSystem,
    scripts: ModRuntime,
    world: GameWorld,
    camera: OrbitCamera,
    walk: Option<walk::Walk>,
    gamepad: walk::Gamepad,
    models: ModelCache,
    screen: ScreenState,
    tool: ToolMode,
    selected: Option<SelectedTarget>,
    hover_hit: Option<VoxelRayHit>,
    hovered_order: Option<SelectedTarget>,
    drag_start_cell: Option<IVec3>,
    drag_current_xz: Option<IVec2>,
    keys_down: PressedKeys,
    modifiers: ModifiersState,
    world_input_rect: egui::Rect,
    pointer_gesture: input::PointerGesture,
    last_cursor: Option<(DeviceId, PhysicalPosition<f64>)>,
    drag_start_cursor: Vec2,
    drag_start_normal: IVec3,
    paint_cells: HashSet<IVec3>,
    last_paint_cell: Option<IVec3>,
    draft_arrows: draft_arrows::Arrows,
    draft_drag: Option<draft_drag::Drag>,
    last_draft_click: Option<(Instant, IVec3, IVec3, Vec2)>,
    mine_brush_width: i32,
    mine_vertical_offset: i32,
    right_dragging: bool,
    right_drag_dist: f32,
    middle_dragging: bool,
    last_frame: Instant,
    motion: crate::motion::RenderMotion,
    dt_smooth: f32,
    fps_window: crate::frame_time::FpsWindow,
    // 联机双模句柄（房主直开 Listen Server / 客机连接独立服务端或好友房间）与存档列表缓存
    host_server: Option<HostNetworkServer>,
    remote_client: Option<RemoteClientSession>,
    save_slots: Vec<SaveSlotMeta>,
    last_autosave_day: u32,
    save_elapsed: f32,
    save_job: Option<saves::PendingSave>,
    //开房后选人、物资和选址共用这份名册，标题页和试玩使用各自的配置。
    host_embark: Option<EmbarkConfig>,
    brush_cache: BrushCache,
    template_preview: Option<template_preview::TemplatePreview>,
    removal_preview: Option<draft_remove::RemovalPreview>,
    pending_blueprint: Option<blueprints::Pending>,
    pending_placements: VecDeque<placement::Pending>,
    furniture_drag: Option<placement_drag::Gesture>,
}

impl GameApp {
    //保存启动时已经验证过的挂载位置。
    pub fn new(paths: AssetPaths, initial_settings: GameSettings) -> Self {
        Self {
            paths,
            initial_settings,
            assets: None,
            boot: None,
            state: None,
        }
    }

    //模组定义通过校验后，沿用启动画面的设备创建场景。
    fn enter_menu(&mut self, event_loop: &ActiveEventLoop, loaded: loading::Loaded) -> Result<(), String> {
        let loading::Boot { window, mut settings, mut display, ctx: egui_ctx, mut art, .. } = self.boot.take().unwrap();
        let (assets, locales) = loaded;
        art.draw(&egui_ctx, display.ui_surface(), &window, 80, lang::tr("client.app.initializing_menus_rendering_lines"));
        let embark = EmbarkConfig::new(20261210u32, settings.default_colony_scale);
        let mut world = GameWorld::menu_world(&embark, assets.resources.clone(), assets.crops.clone());
        let mut renderer = VulkanRenderer::new(display, &assets, settings.graphics)?;
        art.draw(&egui_ctx, renderer.ui_surface(), &window, 85, lang::tr("client.app.loading_models_skeletal_animations"));
        let models = ModelCache::load(&renderer.device, &assets)?;
        art.draw(&egui_ctx, renderer.ui_surface(), &window, 91, lang::tr("client.app.loading_particles_terrain"));
        let particles = ParticleSystem::load(&renderer.device, &assets, &models)?;
        renderer.sync_dirty_chunks(&mut world, &assets);
        art.draw(&egui_ctx, renderer.ui_surface(), &window, 94, lang::tr("client.app.load_interfaces_fonts_cursors"));
        configure_egui_style(&egui_ctx, |path| assets.read_media(path))?;
        let ui_textures = UiTextures::load(&egui_ctx, &assets)?;
        let game_cursors = cursors::GameCursors::load(event_loop, &assets)?;

        let mut egui_winit = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            Some(renderer.device.limits().max_texture_dimension_2d as usize),
        );
        //窗口在加载画面期间就可能获得焦点，工单拖动从首帧起就需要真实状态。
        egui_winit.egui_input_mut().focused = window.has_focus();

        art.draw(&egui_ctx, renderer.ui_surface(), &window, 97, lang::tr("client.app.when_loading_sound_mod_running"));
        sh_assets::i18n::set_english_backup(!world.ace_enabled() || settings.english_backup);
        let audio = AudioEngine::new(&assets, &settings);
        let scripts = ModRuntime::load(&assets);
        let size = window.inner_size();
        let aspect = size.width.max(1) as f32 / size.height.max(1) as f32;
        let mut camera = OrbitCamera::new(world.camp_center, aspect);
        camera.pan_speed_mult = settings.camera_pan_speed;
        camera.rot_speed_mult = settings.camera_rot_speed;
        camera.zoom_speed_mult = settings.camera_zoom_speed;

        let save_slots = list_save_slots(&self.paths.root);
        let saved_templates = crate::build_editor::load_saved_templates(&self.paths.root, &world.resources);
        let last_autosave_day = world.calendar.total_day();
        let brush_cache = assets.brushes.cache();
        locales.commit();
        settings.init_multiplayer_names();
        self.assets = Some(assets);
        let mut ui_state = UiState::default();
        ui_state.saved_templates = saved_templates;
        self.state = Some(RunningState {
            project_root: self.paths.root.clone(),
            surface_state: SurfaceState::Ready,
            window,
            renderer,
            egui_ctx,
            egui_winit,
            ui_textures,
            game_cursors,
            ui_state,
            stress_bench: StressBenchState::default(),
            profiler: Default::default(),
            settings,
            embark,
            map_cache: SettlementMapCache::default(),
            loader: None,
            mod_job: None,
            shell_time: 0.0,
            audio,
            particles,
            scripts,
            world,
            camera,
            walk: None,
            gamepad: Default::default(),
            models,
            screen: ScreenState::Title,
            //进入地图时使用选择工具。
            tool: ToolMode::Select,
            selected: None,
            hover_hit: None,
            hovered_order: None,
            drag_start_cell: None,
            drag_current_xz: None,
            keys_down: PressedKeys::new(),
            modifiers: ModifiersState::empty(),
            world_input_rect: egui::Rect::NOTHING,
            pointer_gesture: Default::default(),
            last_cursor: None,
            drag_start_cursor: Vec2::ZERO,
            drag_start_normal: IVec3::Y,
            paint_cells: HashSet::new(),
            last_paint_cell: None,
            draft_arrows: Default::default(),
            draft_drag: None,
            last_draft_click: None,
            mine_brush_width: 1,
            mine_vertical_offset: 0,
            right_dragging: false,
            right_drag_dist: 0.0,
            middle_dragging: false,
            last_frame: Instant::now(),
            motion: Default::default(),
            dt_smooth: 1.0 / 60.0,
            fps_window: Default::default(),
            host_server: None,
            remote_client: None,
            save_slots,
            last_autosave_day,
            save_elapsed: 0.0,
            save_job: None,
            host_embark: None,
            brush_cache,
            template_preview: None,
            removal_preview: None,
            pending_blueprint: None,
            pending_placements: VecDeque::new(),
            furniture_drag: None,
        });
        log::info!(target: "mods", "{}", lang::tr("client.app.interface_resources_place"));
        Ok(())
    }
}

impl RunningState {
    //联机窗口失焦时按时钟结算，绕开切屏期间可能阻塞的取帧和呈现。
    fn background_tick(&self) -> bool {
        self.surface_state == SurfaceState::Hidden
            || self.screen == ScreenState::InGame && (self.host_server.is_some() || self.remote_client.is_some())
                && !self.window.has_focus()
    }
}

impl ApplicationHandler for GameApp {
    //窗口创建后先显示加载画卷，主菜单等待模组装配完成。
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.state.is_some() || self.boot.is_some() { return; }
        match loading::Boot::start(event_loop, &self.paths, std::mem::take(&mut self.initial_settings)) {
            Ok(boot) => { boot.window.request_redraw(); self.boot = Some(boot); }
            Err(err) => { log::error!("{}", lang::trf("client.app.starting_failed", &[format_args!("{err}")])); event_loop.exit(); }
        }
    }

    fn device_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _device_id: DeviceId,
        event: DeviceEvent,
    ) {
        let Some(state) = self.state.as_mut() else { return; };
        if let DeviceEvent::MouseMotion { delta: (dx, dy) } = event {
            state.camera_mouse_motion(dx as f32, dy as f32);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        if let Some(boot) = &mut self.boot {
            if let Some(loaded) = boot.event(event_loop, &self.paths, event)
                && let Err(err) = self.enter_menu(event_loop, loaded) {
                log::error!("{}", lang::trf("client.app.failed_initialize_main_menu", &[format_args!("{err}")]));
                event_loop.exit();
            }
            return;
        }
        let (Some(state), Some(assets)) = (self.state.as_mut(), self.assets.as_mut()) else {
            return;
        };

        if let Some(size) = state.surface_state.update(&state.window, &event) {
            state.renderer.configure_surface(size.width, size.height);
            state.camera.set_aspect(size.width, size.height);
        } else if state.surface_state != SurfaceState::Ready {
            state.world_input_rect = egui::Rect::NOTHING;
        }
        if matches!(event, WindowEvent::Focused(false) | WindowEvent::Occluded(true) | WindowEvent::CloseRequested) {
            state.leave_walk();
        }
        if matches!(event, WindowEvent::Focused(false) | WindowEvent::Occluded(true)) {
            state.reset_world_input();
            state.modifiers = ModifiersState::empty();
            state.pointer_gesture = Default::default();
            state.last_cursor = None;
            //后台可能暂停绘制，切回后不能继续提交切出前的拖动。
            if let Some(page) = state.ui_state.workshop_pages.get_mut(&state.ui_state.workshop_job) {
                page.cancel_sorting();
            }
        }
        if matches!(event, WindowEvent::RedrawRequested) && state.background_tick() {
            return;
        }
        if state.walk_event(&event) { return; }
        if state.mod_job.is_some() {
            match event {
                WindowEvent::RedrawRequested => loading::reload(state, assets),
                WindowEvent::Focused(_) => {
                    let _ = state.egui_winit.on_window_event(&state.window, &event);
                }
                WindowEvent::CloseRequested if state.screen == ScreenState::InGame => {
                    state.ui_state.quit_request.get_or_insert(crate::ui_settings::QuitTarget::Desktop);
                }
                WindowEvent::CloseRequested => event_loop.exit(),
                _ => {}
            }
            return;
        }

        //录制期间先截取按下和松开事件，避免录入的功能键同时触发游戏操作。
        if let WindowEvent::KeyboardInput { event: key, is_synthetic, .. } = &event
            && let PhysicalKey::Code(code) = key.physical_key
        {
            if state.ui_state.show_settings_panel && state.ui_state.hotkey_capturing.is_some() {
                if !is_synthetic && !key.repeat {
                    crate::ui_settings::controls::capture(&mut state.ui_state, code, state.modifiers, key.state.is_pressed());
                }
                return;
            }
            if key.state.is_pressed() && !is_synthetic
                && state.system_shortcut(code, key.repeat, assets) {
                return;
            }
        }
        if let WindowEvent::MouseInput { button, state: edge, .. } = &event {
            match state.button_owner(*button, *edge) {
                Some(input::PointerOwner::Map) => {
                    state.game_mouse_button(assets, *button, *edge);
                    return;
                }
                Some(input::PointerOwner::Ui) => {}
                None => return,
            }
        }
        if let WindowEvent::MouseWheel { delta, .. } = &event
            && state.pointer_in_world()
        {
            state.scroll_world(*delta);
            return;
        }
        let egui_resp = state.egui_winit.on_window_event(&state.window, &event);

        match event {
            WindowEvent::CloseRequested if state.screen == ScreenState::InGame => {
                state.reset_world_input();
                state.ui_state.quit_request.get_or_insert(crate::ui_settings::QuitTarget::Desktop);
                state.window.request_redraw();
            }
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::ModifiersChanged(modifiers) => {
                state.modifiers = modifiers.state();
                for (&code, actions) in &mut state.keys_down {
                    *actions = state.settings.held_actions(code, state.modifiers, state.walk.is_some());
                }
            }
            WindowEvent::KeyboardInput { event, is_synthetic, .. } => {
                if let PhysicalKey::Code(code) = event.physical_key {
                    if event.state == ElementState::Released {
                        state.keys_down.remove(&code);
                    } else if !is_synthetic && !event.repeat {
                        state.press_game_key(code, egui_resp.consumed);
                    }
                }
            }
            WindowEvent::CursorMoved { device_id, position } => {
                let previous = state.cursor_pixels();
                state.last_cursor = Some((device_id, position));
                if state.tool == ToolMode::BuildPaint && state.drag_start_cell.is_some()
                    && let Some(start) = previous && state.pointer_in_world()
                    && !held(&state.keys_down, Hold::Drag)
                {
                    state.paint_to_cursor(start);
                }
            }
            WindowEvent::CursorLeft { .. } => state.pointer_left_window(),
            WindowEvent::RedrawRequested => advance_frame(event_loop, state, assets, &self.paths),
            _ => {}
        }
    }

    //关闭时提交最后一段性能数据。
    fn exiting(&mut self, _: &ActiveEventLoop) {
        if let Some(s) = &mut self.state {
            s.profiler.finish(&s.world, s.renderer.stats, &s.renderer.gpu_name);
        }
    }

    //最小化后系统可能不再派发重绘事件，按时钟推进后台模拟，不轮询交换链。
    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let (Some(state), Some(assets)) = (&mut self.state, &mut self.assets) {
            if state.background_tick() {
                let period = std::time::Duration::from_millis(33);
                if state.last_frame.elapsed() >= period {
                    if state.mod_job.is_some() {
                        loading::reload(state, assets);
                    } else {
                        advance_frame(event_loop, state, assets, &self.paths);
                    }
                }
                event_loop.set_control_flow(ControlFlow::WaitUntil(state.last_frame + period));
                return;
            }
            event_loop.set_control_flow(ControlFlow::Poll);
            state.window.request_redraw();
        }
    }
}

//前后台共用同一条模拟、存档和性能采集路径。
fn advance_frame(event_loop: &ActiveEventLoop, state: &mut RunningState, assets: &mut AssetDatabase, paths: &AssetPaths) {
    state.profiler.begin_frame();
    let was_playing = state.screen == ScreenState::InGame;
    let quit = tick_and_render(state, assets, paths);
    if was_playing && state.screen != ScreenState::InGame {
        state.profiler.finish(&state.world, state.renderer.stats, &state.renderer.gpu_name);
    } else {
        state.profiler.frame(&state.world, state.renderer.stats, &state.renderer.gpu_name);
    }
    if quit { event_loop.exit(); }
}

//把确认的名册、难度和选址作为同一份配置交给地图生成线程。
fn begin_async_embark_loading(cfg: EmbarkConfig, state: &mut RunningState, assets: &AssetDatabase) {
    let bg_seed = cfg.world_seed as usize % 7;
    let title = if cfg.town_name.trim().is_empty() {
        lang::tr("client.app.morning_fireplace").to_string()
    } else {
        cfg.town_name.clone()
    };
    let resources = assets.resources.clone();
    let crops = assets.crops.clone();
    let progress = Arc::new(Mutex::new((0.03_f32, lang::tr("client.app.ecoworld_generator_being_activated").to_string())));
    let progress_worker = progress.clone();
    let (tx, rx) = mpsc::channel();

    std::thread::spawn(move || {
        let new_world = GameWorld::new_from_embark(&cfg, resources, crops, |p, stage| {
            if let Ok(mut g) = progress_worker.lock() {
                *g = (p, stage.to_string());
            }
        });
        let _ = tx.send(new_world.map(|world| LoadedWorldPayload {
            world,
            debug_init: None,
        }));
    });

    state.stress_bench.reset();
    state.loader = Some(AsyncWorldLoader {
        title,
        progress,
        rx,
        ready_payload: None,
        restore_from: None,
        display_progress: 0.04,
        elapsed: 0.0,
        bg_seed,
    });
    state.screen = ScreenState::Loading;
    state.shell_time = 0.0;
    state.selected = None;
    state.clear_marquee();
    state.ui_state.show_esc_menu = false;
    state.ui_state.show_settings_panel = false;
    state.ui_state.show_mods_panel = false;
    state.ui_state.show_about_panel = false;
    state.audio.play_ui(SfxKind::UiEmbark);
}

//在后台生成与普通存档隔离的调试地图。
fn begin_async_debug_loading(
    state: &mut RunningState,
    assets: &AssetDatabase,
    scenario: DebugScene,
) {
    let resources = assets.resources.clone();
    let crops = assets.crops.clone();
    let (templates, tower) = match scenario {
        DebugScene::Construction(ConstructionTest::Tower) => (Vec::new(), Some(TowerLayout::load(assets))),
        DebugScene::Stress(StressScenario::Battle500v500) => (Vec::new(), None),
        _ => (assets.building_templates.clone(), None),
    };
    let (init_stage, loader_title, bg_seed) = match scenario {
        DebugScene::Construction(ConstructionTest::Inn) => (lang::tr("client.app.initialization_construction_tests"), lang::tr("client.app.construction_tests_persons"), 2),
        DebugScene::Construction(ConstructionTest::Tower) => (lang::tr("client.app.i_m_initializing_artillery_tower"), lang::tr("client.app.artillery_tower_compaction_persons"), 2),
        DebugScene::Stress(StressScenario::Colony500) => (
            lang::tr("client.app.initializing_super_flat_pressure_tests"),
            lang::tr("client.app.metering_super_colonials_people"),
            2,
        ),
        DebugScene::Stress(StressScenario::Battle500v500) => (
            lang::tr("client.app.initializing_v500"),
            lang::tr("client.app.i_mean_s_like_know"),
            4,
        ),
    };
    let progress = Arc::new(Mutex::new((0.03_f32, init_stage.to_string())));
    let progress_worker = progress.clone();
    let (tx, rx) = mpsc::channel();

    std::thread::spawn(move || {
        let t0 = Instant::now();
        let report = |p: f32, stage: &'static str| {
            if let Ok(mut g) = progress_worker.lock() {
                *g = (p, stage.to_string());
            }
        };
        let scenario = match scenario {
            DebugScene::Construction(test) => {
                let result = tower.transpose()
                    .and_then(|layout| GameWorld::new_construction_test(resources, crops, &templates, layout, report))
                    .map(|(world, id)| LoadedWorldPayload { world, debug_init: Some(DebugInit::Construction(id, test)) });
                let _ = tx.send(result);
                return;
            }
            DebugScene::Stress(scenario) => scenario,
        };
        let (new_world, init) = match scenario {
            StressScenario::Colony500 => {
                GameWorld::new_stress_colony(resources, crops, &templates, report)
            }
            StressScenario::Battle500v500 => {
                GameWorld::new_stress_battle(resources, crops, report)
            }
        };
        let gen_ms = t0.elapsed().as_secs_f32() * 1000.0;
        let _ = tx.send(Ok(LoadedWorldPayload {
            world: new_world,
            debug_init: Some(DebugInit::Stress(init, gen_ms)),
        }));
    });

    state.host_embark = None;
    state.stress_bench.reset();
    state.loader = Some(AsyncWorldLoader {
        title: loader_title.to_string(),
        progress,
        rx,
        ready_payload: None,
        restore_from: None,
        display_progress: 0.04,
        elapsed: 0.0,
        bg_seed,
    });
    state.screen = ScreenState::Loading;
    state.shell_time = 0.0;
    state.selected = None;
    state.clear_marquee();
    state.ui_state.show_esc_menu = false;
    state.ui_state.show_settings_panel = false;
    state.ui_state.show_mods_panel = false;
    state.ui_state.show_about_panel = false;
    state.audio.play_ui(SfxKind::UiEmbark);
}

// 将用户设置实时应用到音频、Vulkan 渲染器、窗口全屏状态与镜头灵敏度
fn apply_live_settings(state: &mut RunningState) {
    sh_assets::i18n::set_language(&state.settings.language);
    sh_assets::i18n::set_english_backup(!state.world.ace_enabled() || state.settings.english_backup);
    state.ui_state.dev_toolbar_hidden = false;
    state.audio.apply_settings(&state.settings);
    state.renderer.apply_graphics(state.settings.graphics);
    state.camera.pan_speed_mult = state.settings.camera_pan_speed;
    state.camera.rot_speed_mult = state.settings.camera_rot_speed;
    state.camera.zoom_speed_mult = state.settings.camera_zoom_speed;
    let is_fs = state.window.fullscreen().is_some();
    if state.settings.fullscreen != is_fs {
        state.window.set_fullscreen(state.settings.fullscreen.then_some(Fullscreen::Borderless(None)));
        state.surface_state = SurfaceState::Refresh;
        state.window.request_redraw();
    }
}

//选中库中或地面的实物，下一次点击指定安装位置。
fn begin_stored_placement(state: &mut RunningState, kind: sh_sim::ResourceId, source: StockSelection) {
    let def = state.world.resources.get(kind);
    if def.meta.furniture.is_none() { return; }
    state.egui_ctx.memory_mut(|m| m.stop_text_input());
    state.ui_state.selected_furniture_uri = Some(def.uri.clone());
    state.ui_state.selected_furniture_source = Some(source);
    state.ui_state.placement_notice = None;
    state.ui_state.placement_rot_steps = 0;
    state.ui_state.show_town_panel = false;
    state.ui_state.show_furniture_panel = false;
    state.ui_state.open_submenu = None;
    state.selected = None;
    state.tool = ToolMode::PlaceFurniture;
    state.audio.play_ui(SfxKind::BulletinPopup);
}

//拖动期间始终在起点水平面上投影，越过悬崖时不会跳到后排地面。
fn pick_marquee_xz(world: &GameWorld, origin: Vec3, dir: Vec3, height: f32) -> Option<IVec2> {
    if dir.y.abs() < 1e-5 {
        return None;
    }
    let distance = (height - origin.y) / dir.y;
    if distance < 0.0 {
        return None;
    }
    let point = origin + dir * distance;
    Some(IVec2::new(
        (point.x.floor() as i32).clamp(0, world.terrain.size_x() - 1),
        (point.z.floor() as i32).clamp(0, world.terrain.size_z() - 1),
    ))
}

// 在按下时重新命中地形和世界实体，避免用到上一帧的悬停格。
fn begin_left_action(state: &mut RunningState, assets: &AssetDatabase) {
    let Some(cursor) = state.cursor_pixels() else { return };
    let Some((ray_o, ray_d)) = state.cursor_ray() else { return };
    state.hover_hit = state.pointer_terrain_hit(ray_o, ray_d);
    if let Some(picker) = &mut state.ui_state.mod_picker {
        if let Some(hit) = state.hover_hit && picker.add(hit.cell + IVec3::Y) {
            let cmd = state.ui_state.mod_picker.take().unwrap().finish();
            dispatch_player_command(state, cmd);
        }
        return;
    }
    state.renderer.scene.sync(&state.world, assets, &state.models);

    match state.tool {
        ToolMode::BuildRemove => {
            state.drag_start_cell = state.removal_target().map(|(p, _)| p);
            state.drag_start_cursor = cursor;
        }
        ToolMode::BuildEraser | ToolMode::BuildPaint => state.begin_draft_edit(ray_o, ray_d),
        ToolMode::BuildStairs => {
            state.drag_start_cell = state.draft_cell(ray_o, ray_d).or_else(|| state.hover_hit.map(|h| h.cell));
            state.drag_start_cursor = cursor;
        }
        ToolMode::Select => {
            if state.ui_state.editing_draft(state.tool, state.selected) && state.begin_draft_drag(assets, cursor, (ray_o, ray_d)) { return; }
            state.ui_state.active_draft.select_part(None);
            state.ui_state.custom_build.close_drawer(crate::ui_build::BuildDrawer::Materials);
            state.ui_state.open_submenu = None;
            let picked = pick_world_target(state, assets, ray_o, ray_d, state.hover_hit);
            //链接页内点选另一只箱子只切换勾选，始终保留原箱和过滤条件。
            if let Some(links) = &mut state.ui_state.storage_links {
                if let Some(SelectedTarget::Furniture(id)) = picked
                    && links.toggle_map(&state.world, id) {
                    state.audio.play_ui(SfxKind::UiSmallClick);
                }
                return;
            }
            state.selected = picked;
            //点选本城已安装的床直接打开原有床位分配窗，背包里的成品仍进入放置模式。
            if let Some(SelectedTarget::Furniture(id)) = state.selected
                && state.world.furniture.iter().any(|f| f.id == id && f.owner == state.world.viewer
                    && f.is_bed && f.built && !f.should_restock)
            {
                state.ui_state.bed_search.clear();
                state.ui_state.bed_picker_open_for = Some(id);
            }
            if let Some(SelectedTarget::DroppedItem(id)) = state.selected
                && let Some(d) = state.world.dropped_items.iter().find(|d| d.id == id)
                && d.loot_requested_by.is_none() && d.reserved_by.is_none() && state.world.drop_owner(d) == state.world.viewer
                && state.world.resources.get(d.kind).meta.furniture.is_some()
                && !state.world.can_use_seed(state.world.drop_owner(d), d.kind)
                && state.world.resources.tonics().find(d.kind).is_none()
            {
                begin_stored_placement(state, d.kind, StockSelection::Exact(ItemSource::Ground(id)));
            } else if state.selected.is_some() {
                state.audio.play_ui(SfxKind::UiClick);
            }
        }
        ToolMode::PlaceCampBanner | ToolMode::MoveCampProp(_) => state.submit_camp(),
        ToolMode::Harvest
        | ToolMode::Forage
        | ToolMode::MineTunnel
        | ToolMode::MineCustom
        | ToolMode::LootItem
        | ToolMode::ClearItem
        | ToolMode::Stockpile
        | ToolMode::Farm
        | ToolMode::ZoneTrapping
        | ToolMode::ZonePasture
        | ToolMode::BuildCustomRoom
        | ToolMode::BuildCustomWall
        | ToolMode::BuildCustomFloor
        | ToolMode::BuildBlocks
        | ToolMode::BuildRoad
        | ToolMode::BuildRoof
        | ToolMode::Cancel => {
            //点到树冠或堆场实物时以实际占用格为起点，避免斜视时选到后方地面。
            let resource_cell = if matches!(state.tool, ToolMode::Harvest | ToolMode::ClearItem | ToolMode::Cancel) {
                match pick_world_target(state, assets, ray_o, ray_d, state.hover_hit) {
                    Some(SelectedTarget::HarvestNode(id)) => state.world.harvest_node(id).map(|node| node.cell - IVec3::Y),
                    Some(SelectedTarget::DroppedItem(id)) if matches!(state.tool, ToolMode::ClearItem | ToolMode::Cancel) =>
                        state.world.dropped_items.iter().find(|d| d.id == id && (d.stored_slot.is_some() || d.clear_requested_by.is_some()))
                            .map(|d| d.cell - IVec3::Y),
                    _ => None,
                }
            } else {
                None
            };
            let start = if state.tool.is_building_draft_tool() && state.ui_state.active_draft.base_ground_y.is_some() {
                draft_brush_cell(state)
            } else { resource_cell.or_else(|| {
                let hit = state.hover_hit?;
                let cell = hit.cell;
                if !matches!(state.tool, ToolMode::MineTunnel | ToolMode::MineCustom) && hit.normal != IVec3::Y {
                    return None;
                }
                Some(cell)
            }) };
            if let Some(cell) = start {
                state.drag_start_cell = Some(cell);
                state.drag_current_xz = Some(IVec2::new(cell.x, cell.z));
                state.drag_start_cursor = cursor;
                state.drag_start_normal = state.hover_hit.map_or(IVec3::Y, |hit| hit.normal);
                if state.tool.is_building_draft_tool() {
                    state.draft_drag = Some(draft_drag::Drag::drawing(state.tool, state.ui_state.active_draft.revision));
                }
            }
        }
        ToolMode::BuildLadder => {
            if let Some(hit) = state.hover_hit {
                if state.world.ladder_column(hit.cell, IVec2::new(hit.normal.x, hit.normal.z)).is_none() {
                    state.audio.play_ui(SfxKind::UiCancel);
                    return;
                }
                dispatch_player_command(
                    state,
                    PlayerCommand::PlaceStandaloneLadder {
                        hit_cell: hit.cell.to_array(),
                        normal_xz: [hit.normal.x, hit.normal.z],
                    },
                );
                state.audio.play_ui(SfxKind::UiConfirm);
            }
        }
        ToolMode::Teleport(citizen_id) => {
            let Some(hit) = state.hover_hit.filter(|h| h.normal == IVec3::Y) else { return; };
            let cell = hit.cell + hit.normal;
            if state.world.teleport_target(state.world.viewer, citizen_id, cell).is_none() {
                state.audio.play_ui(SfxKind::UiCancel);
                return;
            }
            dispatch_player_command(state, PlayerCommand::TeleportCitizen { citizen_id, cell: cell.to_array() });
            state.tool = ToolMode::Select;
            state.audio.play_ui(SfxKind::UiConfirm);
        }
        ToolMode::PartyDefend | ToolMode::PartyAttack | ToolMode::PartyMove => {
            let target = match state.tool {
                ToolMode::PartyAttack => state.aim_attack(assets, ray_o, ray_d),
                ToolMode::PartyDefend => pick_world_target(state, assets, ray_o, ray_d, state.hover_hit),
                _ => None,
            };
            state.issue_order(state.ui_state.selected_party_idx, state.ui_state.ordering_citizen, state.tool, target);
        }
        ToolMode::SignalPing => {
            if let Some(hit) = state.hover_hit {
                let pos = (hit.cell + hit.normal).as_vec3() + Vec3::new(0.5, 0.0, 0.5);
                dispatch_player_command(state, PlayerCommand::SendSignalPing { pos: pos.to_array() });
                state.tool = ToolMode::Select;
                state.audio.play_ui(SfxKind::BannerGrab);
            }
        }
        ToolMode::BuildSplitWall => {
            if let Some(cell) = state.draft_cell(ray_o, ray_d) {
                let result = state.ui_state.active_draft.split_wall(
                    cell, assets, &mut state.brush_cache, &state.ui_state.custom_build.column_brush,
                );
                state.audio.play_ui(if result.is_ok() { SfxKind::BuildDrag } else { SfxKind::BuildError });
                state.ui_state.active_draft.feedback = Some(result.unwrap_or_else(|msg| msg).into());
            }
        }
        ToolMode::BuildEyedropper => {
            if let Some(cell) = state.draft_cell(ray_o, ray_d)
                && let Some(brush_uri) = crate::build_editor::apply_eyedropper_click(&state.ui_state.active_draft, cell, assets)
            {
                state.choose_building_brush(assets, brush_uri);
            }
        }
        ToolMode::PlaceTemplate => template_preview::place_template(state, assets),
        ToolMode::BuildFixture | ToolMode::BuildPortal => match state.draft_fixture() {
            Ok(fixture) => {
                let portal = state.ui_state.active_draft.place_fixture(fixture, &state.world.resources);
                state.audio.play_ui(if portal { SfxKind::BuildWindow } else { SfxKind::BuildDecor });
            }
            Err(reason) => {
                state.ui_state.active_draft.feedback = Some(reason.into());
                state.audio.play_ui(SfxKind::BuildError);
            }
        },
        ToolMode::PlaceFurniture | ToolMode::MoveFurniture(_) | ToolMode::MovePlant(_) => {
            let Some(target) = state.furniture_target() else {
                placement::show_error(state, sh_sim::installation::PlacementError::InvalidLocation.message());
                return;
            };
            if let Some(problem) = target.problem {
                placement::show_error(state, problem);
                return;
            }
            placement::submit(state, target);
        }
        ToolMode::Place => {
            if let Some(hit) = state.hover_hit {
                let target = hit.cell + hit.normal;
                dispatch_player_command(
                    state,
                    PlayerCommand::PlaceStoneVoxel {
                        cell: target.to_array(),
                    },
                );
                state.audio.play_ui(SfxKind::DropWood);
            }
        }
    }
}

// 尺子、地面预览和提交共用含起止格在内的边长。
fn clamped_marquee_end(state: &RunningState, start: IVec2, raw_end: IVec2) -> IVec2 {
    let tool = state.tool;
    let max_side = match tool {
        ToolMode::Farm => {
            let surface = state.world.crops.layouts.get(state.ui_state.farm_layout as usize)
                .map_or(11, |s| i32::from(s.size.max));
            state.world.crops.underfarm.as_ref().map_or(surface, |u| i32::from(u.max_side).max(surface))
        }
        ToolMode::Harvest | ToolMode::ZoneTrapping | ToolMode::ZonePasture => 50,
        ToolMode::Forage => i32::from(state.world.resources.activities.gathering.as_ref().unwrap().side[1]),
        ToolMode::MineTunnel | ToolMode::MineCustom => state.world.resources.construction_rules().mine_max_length,
        ToolMode::BuildCustomRoom
        | ToolMode::BuildCustomWall
        | ToolMode::BuildCustomFloor
        | ToolMode::BuildBlocks
        | ToolMode::BuildRoad
        | ToolMode::BuildRoof => 32,
        _ => return raw_end,
    };
    let limit = IVec2::splat(max_side - 1);
    let mut delta = (raw_end - start).clamp(-limit, limit);
    if tool == ToolMode::BuildCustomWall {
        if delta.x.abs() >= delta.y.abs() {
            delta.y = 0;
        } else {
            delta.x = 0;
        }
    }
    start + delta
}

//释放鼠标时提交玩家实际看到的选区。
fn finish_left_drag(state: &mut RunningState, assets: &AssetDatabase) {
    if matches!(state.tool, ToolMode::BuildPaint | ToolMode::BuildEraser) {
        state.finish_draft_edit(assets);
        return;
    }
    let area = state.active_area();
    state.clear_marquee();
    let Some(area) = area else { return };
    let (a, b) = (area.start, area.end);
    if matches!(state.tool, ToolMode::ZoneTrapping | ToolMode::ZonePasture) {
        if state.world.animal_zone_center(a, b, state.tool == ToolMode::ZoneTrapping).is_none() {
            state.audio.play_ui(SfxKind::UiCancel);
            return;
        }
        let (a, b) = (a.to_array(), b.to_array());
        let cmd = if state.tool == ToolMode::ZonePasture {
            PlayerCommand::CreatePastureRect { a, b }
        } else {
            PlayerCommand::CreateTrappingRect { a, b }
        };
        dispatch_player_command(state, cmd);
        return;
    }

    if state.tool == ToolMode::Farm {
        let cmd = PlayerCommand::CreateFarmRect {
            a: a.to_array(),
            b: b.to_array(),
            floor_y: area.min.y + 1,
            layout: state.ui_state.farm_layout,
            rotated: state.ui_state.farm_rotated,
        };
        dispatch_player_command(state, cmd);
        return;
    }

    let mut dispatched = true;
    match state.tool {
        ToolMode::Forage => {
            let side = state.world.resources.activities.gathering.as_ref().unwrap().side;
            if (a - b).abs().min_element() + 1 < i32::from(side[0]) {
                state.audio.play_ui(SfxKind::UiCancel);
                return;
            }
            dispatch_player_command(state, PlayerCommand::ForageRect {
                a: a.to_array(), b: b.to_array(), floor_y: area.min.y + 1,
            });
        }
        ToolMode::Harvest => {
            let node_ids = state.harvest_nodes_visible_in_rect(a, b, area.min.y);
            dispatch_player_command(
                state,
                PlayerCommand::MarkHarvestSelection {
                    a: a.to_array(),
                    b: b.to_array(),
                    node_ids,
                },
            );
        }
        ToolMode::MineTunnel | ToolMode::MineCustom if state.subtracting_mine() => {
            dispatch_player_command(
                state,
                PlayerCommand::SubtractMiningVolume {
                    min: area.min.to_array(),
                    max: area.max.to_array(),
                },
            );
        }
        ToolMode::MineTunnel | ToolMode::MineCustom => {
            let depth = area.max.y - area.min.y + 1;
            dispatch_player_command(
                state,
                PlayerCommand::CreateMiningRect {
                    a: a.to_array(),
                    b: b.to_array(),
                    top_y: area.max.y,
                    depth,
                    is_tunnel: state.tool == ToolMode::MineTunnel,
                },
            );
        }
        ToolMode::LootItem => {
            dispatch_player_command(
                state,
                PlayerCommand::LootItemsRect {
                    a: a.to_array(),
                    b: b.to_array(),
                },
            );
        }
        ToolMode::ClearItem => {
            let floor_y = area.min.y + 1;
            let targets = state.world.clear_targets(state.world.viewer, a, b, floor_y);
            if targets.is_empty() {
                state.audio.play_ui(SfxKind::UiCancel);
            } else {
                state.ui_state.build_confirmation = Some(crate::ui_build_designer::BuildConfirmation::ClearItems {
                    a: a.to_array(), b: b.to_array(), floor_y, targets,
                });
            }
            return;
        }
        ToolMode::Stockpile => {
            dispatch_player_command(
                state,
                PlayerCommand::CreateStockpileRect {
                    a: a.to_array(),
                    b: b.to_array(),
                    floor_y: area.min.y + 1,
                },
            );
            return;
        }
        ToolMode::Cancel => {
            dispatch_player_command(
                state,
                PlayerCommand::CancelAllTasksRect {
                    a: a.to_array(),
                    b: b.to_array(),
                },
            );
        }
        _ => dispatched = false,
    }
    if dispatched {
        state.audio.play_ui(SfxKind::UiConfirm);
    }
}


//单机和客机共用同一事件播放入口，声音按镜头所观察的位置衰减。
fn present_world_events(state: &mut RunningState, assets: &AssetDatabase) {
    let _timing = sh_assets::profile::subsystem("client.app.world_events_sound_effects", concat!(module_path!(), "::present_world_events"));
    let events = &state.world.events;
    //连续轨道先同步本帧的终点和流量，离散的一次性动作在推进后触发。
    for &event in events {
        match event {
            SimEvent::Teleported { citizen_id, .. } => state.motion.snap(citizen_id),
            SimEvent::FlightStart { .. } | SimEvent::FlightTurn { .. } | SimEvent::FlightEnd { .. } | SimEvent::FlightImpact { .. } => {
                state.motion.record_flight(event);
            }
            SimEvent::Waterfall { pos, drop, mass } if !state.world.paused => {
                state.particles.emit_waterfall(pos, drop, mass, state.camera.eye_position());
            }
            _ => {}
        }
    }
    let delta = state.motion.effect_delta(state.world.sim_time);
    let elapsed = if state.world.paused { 0.0 } else { delta };
    state.audio.advance_scene(elapsed);
    let display_time = state.motion.display_time(state.world.sim_time);
    state.motion.sample_flights(&state.world, display_time, elapsed);
    state.motion.sync_actors(&state.world);
    state.particles.track_actor_effects(&state.models, &state.motion, &state.world, elapsed);
    let right = state.camera.flat_right();
    let local_pid = state.remote_client.as_ref().map_or(0, |r| r.local_player_id);
    let listener = if state.walk.is_some() { state.camera.eye_position() } else { state.camera.target };
    state.audio.set_listener(listener, right, local_pid);
    //先按接触时点挂上本帧的命中轨道，和飞行末段一起推进。
    state.motion.present_impacts(display_time, |at, effect| {
        if !state.world.combat_effect_in_view(effect) { return; }
        let delay = (elapsed - (display_time - at)).max(0.0);
        state.particles.combat_effect(effect, delay);
        state.audio.handle_sim_event(SimEvent::Combat(effect));
    });
    state.particles.update(
        elapsed,
        &state.motion,
        &state.world,
        state.world.weather_events.rainbow,
        state.settings.graphics.disable_weather_effect_rendering && state.world.ace_enabled(),
        state.world.is_dark_for_lamps(),
        &state.camera,
    );
    for &event in events {
        if matches!(event, SimEvent::Waterfall { .. } | SimEvent::FlightStart { .. }
            | SimEvent::FlightTurn { .. } | SimEvent::FlightEnd { .. } | SimEvent::FlightImpact { .. }) { continue; }
        if let SimEvent::Combat(effect) = event && !state.world.combat_effect_in_view(effect) { continue; }
        //新区域由房主回传编号，仅为实际划区的玩家选中并播放放置音。
        match event {
            SimEvent::StockpileCreated { owner, zone_id } | SimEvent::FarmCreated { owner, zone_id }
            | SimEvent::AnimalZoneCreated { owner, zone_id, .. } => {
                if owner == local_pid {
                    if let Some(id) = zone_id {
                        state.selected = Some(match event {
                            SimEvent::StockpileCreated { .. } => {
                                state.ui_state.stockpile_contents = false;
                                SelectedTarget::StockpileZone(id)
                            }
                            SimEvent::AnimalZoneCreated { pasture: true, .. } => SelectedTarget::PastureZone(id),
                            SimEvent::AnimalZoneCreated { pasture: false, .. } => SelectedTarget::TrappingZone(id),
                            _ => SelectedTarget::FarmZone(id),
                        });
                        state.ui_state.open_submenu = None;
                        state.audio.play_ui(SfxKind::PlaceStructure);
                    } else {
                        if matches!(event, SimEvent::StockpileCreated { .. }) {
                            state.ui_state.quest_banner = Some(crate::ui::QuestFeedbackBanner {
                                title: lang::tr("client.app.cannot_delimit_stacks").into(),
                                subtitle: lang::tr("client.app.please_re_check_same_level").into(),
                                accent_rgb: [254, 193, 117], age: 0.0, duration: 3.8, focus_pos: None,
                            });
                        }
                        //划区前后人员可能变化，只向发起人提示当前缺少的职业。
                        let required = match event {
                            SimEvent::FarmCreated { .. } => Some(sh_sim::JobId::Farmer),
                            SimEvent::AnimalZoneCreated { pasture: false, .. } => Some(sh_sim::JobId::Trapper),
                            _ => None,
                        };
                        if let Some(job) = required && state.world.job_staff_stats(owner, job).0 == 0 {
                            state.ui_state.quest_banner = Some(crate::ui::QuestFeedbackBanner {
                                title: lang::tr("client.app.area_demarcated").into(),
                                subtitle: lang::trf("client.app.we_need_least_one_man", &[format_args!("{}", job.localized_label())]),
                                accent_rgb: [254, 193, 117], age: 0.0, duration: 3.8, focus_pos: None,
                            });
                            if matches!((job, state.tool),
                                (sh_sim::JobId::Farmer, ToolMode::Farm) | (sh_sim::JobId::Trapper, ToolMode::ZoneTrapping)) {
                                state.tool = ToolMode::Select;
                            }
                        }
                        state.audio.play_ui(SfxKind::UiCancel);
                    }
                }
                continue;
            }
            SimEvent::FarmChangeRejected { owner, zone_id, reason } => {
                if owner == local_pid {
                    use sh_sim::farming::FarmChangeError;
                    let zone = state.world.farm_zones.iter().find(|z| z.id == zone_id && z.owner == owner);
                    let subtitle = match reason {
                        FarmChangeError::MissingField => lang::tr("client.app.farm_withdrawn_does_belong_city").to_owned(),
                        FarmChangeError::MissingCrop => lang::tr("client.app.crop_cannot_found_current_package").to_owned(),
                        FarmChangeError::SeedRequired => lang::tr("client.app.need_use_matching_seeds_unlock").to_owned(),
                        FarmChangeError::WrongField => lang::tr("client.app.crop_t_grown_current_field").to_owned(),
                        FarmChangeError::LevelRequired(level) => lang::trf("client.app.i_need_least_one_farmers", &[format_args!("{level}")]),
                    };
                    state.ui_state.quest_banner = Some(crate::ui::QuestFeedbackBanner {
                        title: zone.map_or_else(|| lang::tr("client.app.farm_operation_effective").into(), |z| lang::trf("client.app.unable_replant", &[format_args!("{}", z.name)])),
                        subtitle, accent_rgb: [254, 193, 117], age: 0.0, duration: 3.8,
                        focus_pos: state.world.farm_plots.iter().find(|p| p.zone_id == zone_id && p.owner == owner)
                            .map(|p| p.world_center()),
                    });
                    state.audio.play_ui(SfxKind::UiCancel);
                }
                continue;
            }
            SimEvent::TownTonicResult { owner, item, success } => {
                if owner == local_pid && let Some(tonic) = state.world.resources.tonics().find(item) {
                    let name = &state.world.resources.get(item).display_name;
                    let title = if success { lang::trf("client.app.used", &[format_args!("{name}")]) } else { lang::trf("client.app.unable_use", &[format_args!("{name}")]) };
                    let subtitle = if success {
                        crate::ui_hud::tonics::description(state.world.resources.tonics(), tonic)
                    } else {
                        lang::tr("client.app.matching_agent_available_suitable_resident").into()
                    };
                    state.audio.play_ui(if success { SfxKind::UiConfirm } else { SfxKind::UiCancel });
                    state.ui_state.quest_banner = Some(crate::ui::QuestFeedbackBanner {
                        title, subtitle, accent_rgb: if success { [173, 230, 135] } else { [254, 193, 117] },
                        focus_pos: None, age: 0.0, duration: 3.8,
                    });
                }
                continue;
            }
            SimEvent::CropSeedUsed { owner, crop, success } => {
                if owner == local_pid {
                    let def = state.world.crops.get(crop);
                    let (title, subtitle) = if success {
                        (lang::tr("client.app.unlocked"), lang::tr("client.app.crop_selected_field"))
                    } else if state.world.crop_known(owner, &def.key) {
                        (lang::tr("client.app.already_learned"), lang::tr("client.app.seed_consumption_time"))
                    } else {
                        (lang::tr("client.app.unable_unlock"), lang::tr("client.app.specifies_torrents_have_occupied_removed"))
                    };
                    state.audio.play_ui(if success { SfxKind::UiConfirm } else { SfxKind::UiCancel });
                    state.ui_state.quest_banner = Some(crate::ui::QuestFeedbackBanner {
                        title: format!("{title} · {}", def.display_name),
                        subtitle: subtitle.to_owned(),
                        accent_rgb: if success { [173, 230, 135] } else { [254, 193, 117] },
                        focus_pos: None, age: 0.0, duration: 3.8,
                    });
                }
                continue;
            }
            SimEvent::TownAlertToggled { owner, .. } | SimEvent::ShopTraded { owner, .. }
            | SimEvent::TownTierUp { owner, .. } | SimEvent::QuestFailed { owner, .. }
            | SimEvent::QuestCompleted { owner, .. } | SimEvent::QuestAccepted { owner, .. }
            | SimEvent::BannerPlaced { owner, .. } if owner != local_pid => continue,
            _ => {}
        }
        match event {
            SimEvent::CitizenEmote { citizen_id, action, pos } => {
                if let Some(c) = state.world.citizens.iter().find(|c| c.id == citizen_id) {
                    state.particles.citizen_emote_effect(&state.models, &state.world, c, pos, action);
                } else if let Some((_, _, guest)) = state.world.celebration_actors().find(|&(id, _, _)| id == citizen_id)
                    && let Some(emote) = guest.celebration.filter(|e| e.confetti)
                    && let Some(rig) = state.models.rigged_creature(guest.qb)
                {
                    let entity = glam::Mat4::from_scale_rotation_translation(
                        Vec3::splat(guest.scale), glam::Quat::from_rotation_y(guest.yaw.expect_text("client.app.guests_celebration_need_directed")), pos,
                    );
                    state.particles.guest_confetti(entity, rig, emote);
                }
            }
            SimEvent::HarvestHit { pos, yaw, citizen_id, pickaxe } => {
                if let Some(c) = state.world.citizens.iter().find(|c| c.id == citizen_id) {
                    state.particles.harvest_impact(&state.models, &state.world, c, pos, yaw, pickaxe);
                }
            }
            _ => state.particles.handle_sim_event(event),
        }
        //保留居民身上的晋升特效，精简通知时不播放额外的升级提示音。
        if state.settings.reduced_notifications && matches!(event, SimEvent::CitizenLevelUp { .. } | SimEvent::CitizenPromoted { .. }) {
            continue;
        }
        state.audio.handle_sim_event(event);
        //任务接取和晋升由公告栏展示。
        match event {
            SimEvent::QuestCompleted { pos, is_epic, .. } => {
                state.ui_state.quest_banner = Some(crate::ui::QuestFeedbackBanner {
                    title: if is_epic {
                        lang::tr("client.app.city_s_celebrating").to_string()
                    } else {
                        lang::tr("client.app.mission_complete_reward_reached_camp").to_string()
                    },
                    subtitle: lang::tr("client.app.war_booties_gold_coins_formulas").to_string(),
                    accent_rgb: if is_epic { [112, 242, 134] } else { [252, 218, 108] },
                    focus_pos: Some(pos),
                    age: 0.0,
                    duration: if is_epic { 4.6 } else { 3.8 },
                });
            }
            SimEvent::QuestFailed { .. } => {
                state.ui_state.quest_banner = Some(crate::ui::QuestFeedbackBanner {
                    title: lang::tr("client.app.mandate_terminated_expired").to_string(),
                    subtitle: lang::tr("client.app.we_retake_new_commission_next").to_string(),
                    accent_rgb: [228, 108, 86],
                    focus_pos: None,
                    age: 0.0,
                    duration: 3.2,
                });
            }
            SimEvent::TitanSummoned { pos, slayer } => {
                state.ui_state.quest_banner = Some(crate::ui::QuestFeedbackBanner {
                    title: if slayer { lang::tr("client.app.amberstone_crossfire_awakened_corrupt_titans") } else { lang::tr("client.app.orcs_ring_corruption_titan_wakes") }.into(),
                    subtitle: lang::tr("client.app.storm_titan_swept_earth_please").to_string(),
                    accent_rgb: [224, 96, 246],
                    focus_pos: Some(pos),
                    age: 0.0,
                    duration: 5.2,
                });
            }
            _ => {}
        }
    }
    //晋升诏书在公告列表里暂存时仍沿用旧等级音乐，确认后才切换。
    let pending = state.world.bulletins.iter().filter(|b| b.visible_for(local_pid)).filter_map(|b| {
        if let sh_sim::BulletinKind::CityTierAchieved { tier } = b.kind { Some(tier) } else { None }
    }).min();
    state.audio.set_pending_tier(pending);
    state.audio.sync_world_audio(&state.world, &state.motion, assets, local_pid);
}

//普通退出与存档成功后的退出共用同一套场景清理，保存失败时不会释放世界。
fn leave_session(state: &mut RunningState, assets: &AssetDatabase, target: crate::ui_settings::QuitTarget) -> bool {
    state.leave_walk();
    if target == crate::ui_settings::QuitTarget::Desktop {
        state.settings.save(&state.project_root);
        return true;
    }
    if let Some(mut h) = state.host_server.take() {
        h.shutdown();
    }
    if let Some(mut r) = state.remote_client.take() {
        r.disconnect();
        state.embark = EmbarkConfig::new(state.embark.world_seed, state.settings.default_colony_scale);
    }
    state.host_embark = None;
    state.save_slots = list_save_slots(&state.project_root);
    state.screen = ScreenState::Title;
    state.loader = None;
    state.stress_bench.reset();
    //主菜单允许重排模组编号，先释放旧城镇中的实物、工单和模型引用。
    state.world = GameWorld::menu_world(&state.embark, assets.resources.clone(), assets.crops.clone());
    state.renderer.scene = Default::default();
    state.renderer.mining_cut = Default::default();
    state.renderer.building_cut = Default::default();
    state.motion = Default::default();
    state.particles.reset_world_emitters();
    state.renderer.reset_titan();
    state.template_preview = None;
    state.pending_blueprint = None;
    state.pending_placements.clear();
    state.selected = None;
    state.tool = ToolMode::Select;
    state.reset_world_input();
    state.ui_state = UiState {
        title_splash_skipped: true,
        title_fade: 1.0,
        saved_templates: std::mem::take(&mut state.ui_state.saved_templates),
        scanned_mods: state.ui_state.scanned_mods.take(),
        ..UiState::default()
    };
    state.audio.set_bgm_track(BgmTrack::Title, assets);
    false
}

//按当前资源视图处理模拟、输入和渲染。
fn tick_and_render(
    state: &mut RunningState,
    assets: &mut AssetDatabase,
    paths: &AssetPaths,
) -> bool {
    let _timing = sh_assets::profile::function(concat!(module_path!(), "::tick_and_render"));
    state.audio.poll_device(assets, state.screen == ScreenState::InGame);
    if let Some(target) = saves::poll(state) {
        return leave_session(state, assets, target);
    }
    let now = Instant::now();
    let interval = now - state.last_frame;
    if !state.background_tick() { state.fps_window.push(interval); }
    let frame_secs = interval.as_secs_f32();
    let raw_dt = frame_secs.min(0.25);
    state.last_frame = now;
    state.dt_smooth = state.dt_smooth * 0.75 + raw_dt * 0.25;
    let cam_dt = state.dt_smooth;
    state.shell_time += raw_dt;

    // 驱动开局各界面平滑动效计时器（标题淡入、故事逐字浮现与三层画框渐显、物资切换、地图重掷）
    if state.screen == ScreenState::Title && state.ui_state.title_splash_skipped {
        state.ui_state.title_fade = (state.ui_state.title_fade + raw_dt / 0.45).min(1.0);
    }
    if state.screen == ScreenState::SelectStory {
        state.ui_state.story_step_time += raw_dt;
        let (t_bg, t_cit, t_mon) = match state.ui_state.story_step {
            crate::ui::StoryStep::PickKingdom => (0.0_f32, 0.0_f32, 0.0_f32),
            crate::ui::StoryStep::PickBiome => (0.0, 0.52, 0.0),
            crate::ui::StoryStep::PickGameMode => (0.82, 0.84, 0.0),
            crate::ui::StoryStep::Ready => (1.0, 1.0, 1.0),
        };
        let rate = (raw_dt * 3.2).min(1.0);
        state.ui_state.story_pic_bg_alpha += (t_bg - state.ui_state.story_pic_bg_alpha) * rate;
        state.ui_state.story_pic_cit_alpha += (t_cit - state.ui_state.story_pic_cit_alpha) * rate;
        state.ui_state.story_pic_mon_alpha += (t_mon - state.ui_state.story_pic_mon_alpha) * rate;
    }
    if state.screen == ScreenState::SelectSettlement {
        state.ui_state.settlement_roll_anim = (state.ui_state.settlement_roll_anim + raw_dt * 4.5).min(1.0);
    }
    if state.screen == ScreenState::InGame {
        if state.ui_state.show_immigration_dialog {
            state.ui_state.immigration_anim_t = (state.ui_state.immigration_anim_t + raw_dt).min(10.0);
        }
        if let Some(banner) = &mut state.ui_state.quest_banner {
            banner.age += raw_dt;
            if banner.age >= banner.duration {
                state.ui_state.quest_banner = None;
            }
        }
    }

    // 轮询后台异步世界生成线程，驱动平滑加载进度条并在就绪后无缝进入 3D 世界
    let mut loading_progress = 0.0_f32;
    let mut loading_stage = String::new();
    let mut loading_title = state.embark.town_name.clone();
    let mut loading_bg_seed = 0usize;
    let mut finished_payload: Option<LoadedWorldPayload> = None;
    let mut load_error = None;
    if state.screen == ScreenState::Loading
        && let Some(loader) = state.loader.as_mut()
    {
        loader.elapsed += raw_dt;
        loading_title = loader.title.clone();
        if loader.ready_payload.is_none() {
            match loader.rx.try_recv() {
                Ok(Ok(payload)) => loader.ready_payload = Some(payload),
                Ok(Err(reason)) => load_error = Some(reason),
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => load_error = Some(lang::tr("client.app.backstage_map_loads_abnormally").into()),
            }
        }
        let (target_p, stage) = loader
            .progress
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| (0.5, lang::tr("client.app.building_world").to_string()));
        let effective_target = if loader.ready_payload.is_some() { 1.0 } else { target_p.min(0.94) };
        let step_rate = if loader.ready_payload.is_some() { 0.85 } else { 0.65 };
        loader.display_progress = (loader.display_progress + raw_dt * step_rate).min(effective_target);
        loading_progress = loader.display_progress;
        loading_stage = if loader.ready_payload.is_some() && loader.display_progress > 0.95 {
            lang::tr("client.app.uploading_vulkan_topographic_segment_grid").to_string()
        } else {
            stage
        };
        loading_bg_seed = loader.bg_seed;

        if loader.ready_payload.is_some() && (loader.restore_from.is_some()
            || (loader.display_progress >= 0.995 && loader.elapsed >= 1.15)) {
            finished_payload = loader.ready_payload.take();
        }
    }
    if let Some(reason) = load_error {
        let from = state.loader.take().and_then(|l| l.restore_from);
        state.screen = from.unwrap_or(ScreenState::Title);
        state.host_embark = None;
        state.ui_state.show_save_panel = true;
        state.ui_state.save_feedback = Some(reason.clone());
        log::error!("{}", lang::trf("client.app.failed_load_map", &[format_args!("{reason}")]));
        state.audio.play_ui(SfxKind::UiCancel);
    }
    if let Some(payload) = finished_payload {
        let restored = state.loader.take().is_some_and(|l| l.restore_from.is_some());
        if restored || payload.debug_init.is_some() {
            state.selected = None;
            state.template_preview = None;
            state.pending_blueprint = None;
            state.pending_placements.clear();
            state.ui_state = UiState {
                saved_templates: std::mem::take(&mut state.ui_state.saved_templates),
                scanned_mods: state.ui_state.scanned_mods.take(),
                ..UiState::default()
            };
        }
        state.audio.reset_world_audio();
        state.world = payload.world;
        state.world.town_mut(0).auto_rescue = state.settings.auto_rescue;
        state.world.apply_town_preferences(0, state.settings.ace);
        state.renderer.scene = Default::default();
        state.last_autosave_day = state.world.calendar.total_day();
        state.save_elapsed = 0.0;
        if restored && state.world.ace_enabled() { state.world.paused = state.settings.load_paused; }
        state.ui_state.dev_toolbar_hidden = state.settings.dev_mode && state.world.ace_enabled() && !state.settings.show_debugtools_on_load;
        state.motion = Default::default();
        state.renderer.mining_cut = Default::default();
        state.renderer.building_cut = Default::default();
        state.world.terrain.mark_all_dirty();
        let t_up = Instant::now();
        state.renderer.sync_dirty_chunks(&mut state.world, assets);
        state.renderer.sync_dirty_buildings(&mut state.world,Default::default(),state.camera.eye_position());
        let upload_ms = t_up.elapsed().as_secs_f32() * 1000.0;
        state.particles.reset_world_emitters();
        state.renderer.reset_titan();
        match payload.debug_init {
            Some(DebugInit::Construction(id, test)) => {
                state.stress_bench.phase = StressBenchPhase::Construction(id, test);
                let center = state.world.buildings[0].center_world();
                if test == ConstructionTest::Tower {
                    state.camera.set_stress_overview(center, 0.52, 0.48, 122.0);
                } else {
                    state.camera.reset(center);
                }
                state.selected = Some(SelectedTarget::Building(id));
            }
            Some(DebugInit::Stress(init, gen_ms)) => {
                match init.scenario {
                    StressScenario::Colony500 => state.camera.set_stress_overview(state.world.camp_center, std::f32::consts::FRAC_PI_4, 0.72, 142.0),
                    StressScenario::Battle500v500 => state.camera.set_stress_overview(state.world.camp_center, 0.58, 0.68, 108.0),
                }
                state.stress_bench.begin(init, gen_ms, upload_ms, &state.world);
            }
            None => {
                state.stress_bench.reset();
                state.camera.reset(state.world.camp_center);
            }
        }
        state.scripts = ModRuntime::load(assets);
        if restored {
            state.scripts.fire_world_loaded(&mut state.world);
        } else {
            state.scripts.fire_world_init(&mut state.world);
        }
        state.ui_state.vision = Default::default();
        state.tool = if state.world.is_camp_placed {
            ToolMode::Select
        } else {
            state.ui_state.placement_rot_steps = 0;
            ToolMode::PlaceCampBanner
        };
        state.reset_world_input();
        state.screen = ScreenState::InGame;
        state.audio.play_ui(SfxKind::LoadingSuccess);
        state.audio.sync_world_audio(&state.world, &state.motion, assets, 0);
    }

    match state.screen {
        ScreenState::InGame => {
            state.update_walk(raw_dt);
            if state.walk.is_none() {
                state.camera.observe_titan(&state.world);
                state.update_camera_input(cam_dt);
            }
        }
        _ => {
            state.camera.orbit_demo(cam_dt, state.world.camp_center);
            state.hover_hit = None;
        }
    }

    let tower_view = matches!(state.stress_bench.phase, StressBenchPhase::Construction(_, ConstructionTest::Tower));
    let slice = match state.ui_state.vision.mode {
        crate::terrain_vision::TerrainMode::Slice(y) if state.screen == ScreenState::InGame => Some(y),
        _ => None,
    };
    if state.walk.is_none() {
        state.camera.update(cam_dt, &state.world.terrain, tower_view, slice);
    }
    if state.screen == ScreenState::InGame && state.walk.is_none() {
        state.update_world_pointer();
        if state.furniture_drag.is_some() { state.update_furniture_drag(assets); }
        state.preview_drag(assets);
    }
    let report_modal_open = state.stress_bench.phase == StressBenchPhase::ReportOpen;
    if state.screen == ScreenState::InGame && state.host_embark.take().is_some() {
        state.world.mp_settings.allow_remote_connections = true;
        state.world.mp_settings.room_name = state.settings.mp_host_room_name.trim().to_owned();
        let host_name = state.settings.mp_host_name.trim();
        if !host_name.is_empty() && let Some(host) = state.world.players.iter_mut().find(|p| p.is_host) {
            host.display_name = host_name.to_owned();
        }
        state.world.mp_settings.server_port = state.ui_state.mp_host_port;
        state.world.mp_settings.dedicated = false;
        state.world.mp_settings.max_players = state.ui_state.mp_host_max_players.clamp(2, sh_sim::MAX_MULTIPLAYER_PLAYERS);
        state.world.mp_settings.game_speed_anarchy = state.ui_state.mp_host_anarchy;
        match HostNetworkServer::bind(state.ui_state.mp_host_port) {
            Ok(srv) => {
                state.host_server = Some(srv);
                state.ui_state.mp_status_error = None;
            }
            Err(e) => {
                state.ui_state.mp_status_error = Some(e);
            }
        }
    }

    //关闭加入窗口或切换到开房时取消尚未完成的握手，防止延迟到达的地图覆盖本地开局。
    if state.screen == ScreenState::Title
        && (!state.ui_state.show_mp_join_modal || state.ui_state.mp_modal_tab != 0)
        && let Some(mut remote) = state.remote_client.take()
    {
        remote.disconnect();
    }

    //客机由网络同步与插值驱动画面，不重复本地模拟。
    let local_walk = state.walk.as_ref().map(|walk| walk.network_pose(state.camera.yaw));
    let mut remote_snapshot_world: Option<GameWorld> = None;
    if let Some(remote) = state.remote_client.as_mut() {
        remote_snapshot_world = remote.poll(
            &mut state.world,
            raw_dt,
            state.camera.target,
            local_walk,
            &assets.resources,
            &assets.crops,
        );
        if let Some((id, error)) = remote.rejected_promotion.take() {
            state.ui_state.promotion_citizen_id = Some(id);
            state.ui_state.promotion_stamp_anim = None;
            state.ui_state.promotion_error = Some(error);
            state.audio.play_ui(SfxKind::UiCancel);
        }
        if let Some(err) = remote.last_error.take() {
            log::warn!("{}", lang::trf("client.app.online_failure", &[format_args!("{err}")]));
            state.ui_state.mp_status_error = Some(err);
            //选人或选物资时断线也要退回加入窗口，不能继续用已失效的客机会话落营。
            if matches!(state.screen, ScreenState::SelectRoster | ScreenState::SelectLoadout) {
                let reason = state.ui_state.mp_status_error.take();
                leave_session(state, assets, crate::ui_settings::QuitTarget::Menu);
                state.ui_state.mp_status_error = reason;
                state.ui_state.show_mp_join_modal = true;
                remote_snapshot_world = None;
            } else if state.screen == ScreenState::Title {
                state.remote_client = None;
                remote_snapshot_world = None;
            }
        }
    }
    if let Some(reason) = state.remote_client.as_mut().and_then(|r| r.rejected_camp.take())
        && state.tool == ToolMode::PlaceCampBanner {
        placement::show_error(state, &reason);
    }
    blueprints::receive_confirmation(state);
    restock::receive_confirmation(state);
    placement::receive_confirmation(state);
    if let Some(mut synced_world) = remote_snapshot_world {
        state.leave_walk();
        state.renderer.sync_dirty_chunks(&mut synced_world, assets);
        let my_pid = state.remote_client.as_ref().map_or(1, |r| r.local_player_id);
        let my_camp = synced_world
            .players
            .iter()
            .find(|p| p.player_id == my_pid)
            .map(|p| Vec3::from_array(p.camp_center))
            .unwrap_or(synced_world.camp_center);
        state.audio.reset_world_audio();
        state.world = synced_world;
        dispatch_player_command(state, PlayerCommand::SetAutoRescue { enabled: state.settings.auto_rescue });
        if state.world.ace_enabled() {
            dispatch_player_command(state, PlayerCommand::SetTownPreferences { preferences: state.settings.ace });
        }
        state.ui_state.active_shop_trader_id = None;
        state.ui_state.shop = Default::default();
        state.renderer.scene = Default::default();
        state.particles.reset_world_emitters();
        state.renderer.reset_titan();
        state.motion = Default::default();
        state.camera.reset(my_camp);
        state.tool = ToolMode::Select;
        state.screen = ScreenState::InGame;
        if state.world.players.iter().any(|p| p.player_id == my_pid && !p.is_camp_placed) {
            let seed = state.world.world_seed.wrapping_add(u32::from(my_pid));
            state.embark = state.world.guest_roster(my_pid, seed);
            state.ui_state.selected_roster_idx = 0;
            state.ui_state.placement_rot_steps = 0;
            state.screen = ScreenState::SelectRoster;
        }
        state.ui_state.show_mp_join_modal = false;
        state.audio.play_ui(SfxKind::LoadingSuccess);
        state.audio.sync_world_audio(&state.world, &state.motion, assets, my_pid);
    }

    //确认落营与重新编辑可能交错到达，已落营时以房主的名册为准。
    if matches!(state.screen, ScreenState::SelectRoster | ScreenState::SelectLoadout)
        && let Some(remote) = &state.remote_client
        && state.world.players.iter().any(|p| p.player_id == remote.local_player_id && p.is_camp_placed)
    {
        state.screen = ScreenState::InGame;
        state.tool = ToolMode::Select;
        state.reset_world_input();
    }

    let is_remote_client = state.remote_client.is_some();
    //回传的姿态比当前输入晚一轮，本人始终使用这帧的漫步目标。
    if state.remote_client.as_ref().is_some_and(|r| r.state == sh_sim::ConnectionState::Disconnected) {
        state.world.walkers = Default::default();
    }
    state.world.set_walker(state.world.viewer, local_walk);
    //客机打开菜单时房主仍在推进世界，只有本地模拟停下和读档等待才冻结场景声。
    let local_game = state.screen == ScreenState::InGame && !is_remote_client;
    let mut sim_ms = 0.0;
    let menu_open = state.ui_state.show_esc_menu || state.ui_state.show_settings_panel || report_modal_open
        || state.ui_state.show_save_panel || state.ui_state.quit_request.is_some();
    //客机在线时房主打开菜单也要继续结算并同步，整局暂停仍由速度栏控制。
    if local_game && let Some(host) = state.host_server.as_mut() {
        host.poll_commands(&mut state.world);
    }
    let menu_pauses = menu_open && state.host_server.as_ref().is_none_or(|host| host.peer_count() == 0);
    if state.screen == ScreenState::Loading || (local_game && menu_pauses) {
        state.audio.suspend_world();
    }
    if local_game && !menu_pauses {
        let t_sim = Instant::now();
        state.world.service_market_history(&state.project_root);
        let sim_ticks = state.scripts.advance(&mut state.world, raw_dt, |world| state.motion.capture(world));
        state.motion.fraction = state.world.tick_fraction();
        sim_ms = t_sim.elapsed().as_secs_f32() * 1000.0;

        if let Some(host) = state.host_server.as_mut() {
            host.broadcast(&mut state.world, raw_dt);
        }

        present_world_events(state, assets);
        state.scripts.update_toasts(raw_dt);

        //ACE 使用实际游玩分钟数，暂停和菜单时不推进自动存档计时。
        let cur_day = state.world.calendar.total_day();
        let ace = state.world.ace_enabled();
        if !state.world.paused && state.settings.autosave_enabled { state.save_elapsed += raw_dt; }
        let due = if ace { state.save_elapsed >= f32::from(state.settings.auto_save_interval.clamp(1, 30)) * 60.0 }
            else { cur_day > state.last_autosave_day };
        if state.settings.autosave_enabled && due
            && state.stress_bench.phase == StressBenchPhase::Inactive
            && state.save_job.is_none()
        {
            state.last_autosave_day = cur_day;
            state.save_elapsed = 0.0;
            let mut slot = format!("autosave_v{}", sh_sim::SAVE_FORMAT_VERSION);
            if ace && state.settings.auto_save_unique_files {
                //跨启动优先选空槽，再覆盖最早一次自动存档，不清理玩家手动存档。
                let oldest = (1..=state.settings.auto_save_max_files.clamp(1, 30)).map(|i| format!("{slot}_{i}"))
                    .filter_map(|name| match state.save_slots.iter().find(|s| s.slot_id == name) {
                        None => Some((0, name)),
                        Some(s) if s.is_autosave => Some((s.saved_unix_secs, name)),
                        _ => None,
                    }).min();
                if let Some((_, name)) = oldest { slot = name; }
            }
            saves::start(state, slot, true);
        }

        if state.stress_bench.record_frame(
            frame_secs,
            sim_ticks,
            sim_ms,
            state.renderer.stats,
            &state.world.events,
            &state.world,
        ) {
            state.world.paused = true;
            state.audio.play_ui(SfxKind::LoadingSuccess);
        }
        //网络、画面和统计都读取完本帧事件后再清空，保留缓冲容量。
        state.world.events.clear();
    } else if is_remote_client && state.screen == ScreenState::InGame {
        state.motion.advance_remote(&state.world, raw_dt);
        present_world_events(state, assets);
        state.world.events.clear();
    } else if state.stress_bench.copied_feedback_timer > 0.0 {
        state.stress_bench.copied_feedback_timer =
            (state.stress_bench.copied_feedback_timer - raw_dt).max(0.0);
    }

    //保留房主结算、事件和自动存档，窗口恢复前不取显示帧或消耗界面贴图增量。
    if state.background_tick() { return false; }
    state.motion.update_ghosts(&state.world, raw_dt);
    state.motion.update_patrols(&state.world, raw_dt);
    //模拟或客机快照更新后重新取景，准星、提示和描边都跟随本帧实际绘制的位置。
    if let Some(walk) = &mut state.walk {
        walk.refresh_target(&state.world, &state.camera, &state.motion, &state.renderer.scene.doors,
            &state.models, state.egui_ctx.input(|i| i.time as f32));
    }
    if let Some(zone) = state.world.mining_zones.first() {
        state.ui_state.vision.note_mining_zone(zone.min.y,state.world.terrain.size_y());
    }
    let probe = if state.ui_state.vision.appeal_enabled && state.pointer_in_world() {
        state.hover_hit.map(|hit|hit.cell)
    } else { None };
    state.ui_state.vision.probe.update(&state.world, probe);
    let (handles, hovered_handle) = state.draft_handles(assets);
    let drag_ruler = if state.tool == ToolMode::BuildStairs { state.stair_area() }
        else { state.drag_start_cell.filter(|_| state.tool != ToolMode::Select).and_then(|_| state.active_area()) }
        .map(|area| area.ruler(state.tool));
    let zoom = if state.screen == ScreenState::InGame { state.settings.hud_zoom() } else { 1.0 };
    let previous_density = state.egui_ctx.pixels_per_point();
    state.egui_ctx.set_zoom_factor(zoom);
    let raw_input = state.egui_winit.take_egui_input(&state.window);
    let previous_workshop = state.ui_state.show_workshop_panel.then_some(state.ui_state.workshop_job);
    //重新打开设计器时接着编辑原来的草图，避免对未更新的工地直接开工或拆除。
    if state.ui_state.show_build_panel && state.tool == ToolMode::Select
        && let Some(SelectedTarget::Building(id)) = state.selected
        && state.ui_state.revising_site(id)
    {
        state.selected = None;
    }
    let mut ui_actions = Default::default();
    state.ui_state.save_busy = state.save_job.is_some();
    let stats = state.renderer.stats;
    let local_player_id = state.remote_client.as_ref().map_or(0, |r| r.local_player_id);
    if state.screen == ScreenState::InGame {
        state.sync_selected_unit();
        let placed = if local_player_id == 0 { Some(state.world.is_camp_placed) } else {
            state.world.players.iter().find(|p| p.player_id == local_player_id).map(|p| p.is_camp_placed)
        };
        match placed {
            Some(false) => {
                state.leave_walk();
                state.tool = ToolMode::PlaceCampBanner;
            }
            Some(true) if state.tool == ToolMode::PlaceCampBanner => {
                state.tool = ToolMode::Select;
                state.ui_state.placement_notice = None;
                state.audio.play_ui(SfxKind::UiConfirm);
            }
            _ => {}
        }
    }
    template_preview::update_preview(state, assets);
    let preview_tool = state.tool;
    //炉火预览和指针提示复用同一落点，避免一帧内重复搜索地表。
    let mut camp = if matches!(preview_tool, ToolMode::PlaceCampBanner | ToolMode::MoveCampProp(_)) && state.pointer_in_world()
        && !state.right_dragging && !state.middle_dragging {
        state.hover_hit.map(|hit| state.camp_target(hit))
    } else { None };
    let (mut furn_preview, placement_tip) = if let Some(result) = camp {
        let hint = match result {
            Ok(_) => {
                let action = if preview_tool == ToolMode::PlaceCampBanner { lang::tr("client.app.left_click_battalion_flag_fire") } else { lang::tr("client.app.left_confirm_movement") };
                (format!("{action}，{}", state.settings.rotation_hint()), egui::Color32::from_rgb(163, 237, 226))
            }
            Err(text) => (text.to_owned(), egui::Color32::LIGHT_RED),
        };
        (None, Some(hint))
    } else if state.screen == ScreenState::InGame {
        placement_hint::preview(state)
    } else { (None, None) };
    let host_port = state.host_server.as_ref().map(|h| h.port());
    let show_owner = state.tool == ToolMode::Select && state.pointer_in_world();
    let remote_status = state
        .remote_client
        .as_ref()
        .map(|r| (r.state, r.server_addr.as_str(), r.rtt_ms));
    let hover_cell = state.hover_hit.map(|h| h.cell);
    if state.screen != ScreenState::InGame || state.tool != ToolMode::Select {
        state.ui_state.mod_picker = None;
    }
    let ui_start = Instant::now();
    let mut full_output = state.egui_ctx.run(raw_input, |ctx| {
        if state.screen == ScreenState::InGame {
            if state.settings.show_citizen_paths {
                crate::map_marks::draw_citizen_paths(ctx, &state.world, &state.camera,
                    &state.renderer.mining_cut, state.selected);
            }
            walk::draw_names(ctx, &state.world, &state.camera, &state.motion, &state.renderer.mining_cut);
        }
        if let Some(walk) = &state.walk {
            walk.draw(ctx, &mut state.ui_textures, assets, &state.world, &state.camera, &state.motion, &state.settings);
            return;
        }
        if state.screen == ScreenState::InGame {
            if let Some(picker) = &state.ui_state.mod_picker {
                picker.draw(ctx, state.camera.view_proj(), hover_cell.map(|p| p + IVec3::Y));
            }
            state.draft_arrows.draw(ctx, assets, state.camera.view_proj(), &handles, hovered_handle);
            if let Some(hint) = state.ui_state.custom_build.wall_hint {
                let draft = &state.ui_state.active_draft;
                if state.tool == ToolMode::Select && state.ui_state.editing_draft(state.tool, state.selected)
                    && draft.selected_structure == Some(hint.owner) && draft.revision == hint.revision
                    && ctx.input(|i| i.time) < hint.until {
                    state.draft_arrows.wall_normal(ctx, assets, state.camera.view_proj(), hint);
                } else {
                    state.ui_state.custom_build.wall_hint = None;
                }
            }
            if let Some(drag) = &state.draft_drag && let Some(pos) = ctx.pointer_hover_pos() {
                let tip = if let Some(reason) = drag.error {
                    Some((reason.to_string(), egui::Color32::LIGHT_RED))
                } else {
                    state.ui_state.draft_preview.as_ref().and_then(|draft| draft.selected_heights()).map(|(lo, hi)| {
                        let label = if lo == hi { lang::trf("client.app.wall_high_blocks_2", &[format_args!("{lo}")]) } else { lang::trf("client.app.wall_high_blocks", &[format_args!("{lo}"), format_args!("{hi}")]) };
                        (label, egui::Color32::WHITE)
                    })
                };
                if let Some((text, color)) = tip {
                    placement_hint::draw(ctx, state.world_input_rect, pos, text, color);
                }
            }
            if show_owner
                && let Some(player) = state.hovered_order.and_then(|t| t.command_owner(&state.world))
                && let Some(pos) = ctx.pointer_hover_pos()
            {
                let [r, g, b] = player.color_rgb;
                placement_hint::draw(ctx, state.world_input_rect, pos,
                    format!("{} · {}", player.display_name, player.town_name),
                    egui::Color32::from_rgb(r.max(108), g.max(108), b.max(108)));
            }
            crate::world_overlays::draw_world_overlays(
                ctx,
                &mut state.ui_textures,
                assets,
                &state.models,
                &state.world,
                &state.camera,
                &state.motion,
                &state.renderer.mining_cut,
                state.selected,
            );
        }
        ui_actions = build_ui(
            ctx,
            &mut state.ui_textures,
            assets,
            &state.scripts,
            &mut state.settings,
            state.host_embark.as_mut().unwrap_or(&mut state.embark),
            &mut state.map_cache,
            &mut state.ui_state,
            &mut state.stress_bench,
            &mut state.audio,
            state.screen,
            state.shell_time,
            loading_progress,
            &loading_stage,
            &loading_title,
            loading_bg_seed,
            &mut state.world,
            &state.camera,
            &mut state.tool,
            state.selected,
            hover_cell,
            drag_ruler,
            &state.renderer.gpu_name,
            state.fps_window.fps(),
            stats,
            assets.mod_summaries(),
            &state.save_slots,
            local_player_id,
            host_port,
            remote_status,
        );
        state.profiler.draw(ctx, &mut state.ui_textures, assets, &mut state.ui_state.show_profiler);
        state.world_input_rect = if state.screen == ScreenState::InGame { ctx.available_rect() } else { egui::Rect::NOTHING };
        if preview_tool == state.tool && let Some((text, color)) = &placement_tip
            && let Some(pos) = ctx.pointer_hover_pos() {
            placement_hint::draw(ctx, state.world_input_rect, pos, text.clone(), *color);
        }
    });
    let ui_ms = ui_start.elapsed().as_secs_f32() * 1000.0;
    //缩放或跨屏后重算静止指针的位置，下一次点击就能命中新布局。
    if previous_density != full_output.pixels_per_point
        && let Some((device_id, position)) = state.last_cursor
    {
        let movement = WindowEvent::CursorMoved { device_id, position };
        let _ = state.egui_winit.on_window_event(&state.window, &movement);
    }
    let cursor_icon = full_output.platform_output.cursor_icon;
    //搜索框先绘制、物品卡后选中时，不把已失焦的输入法请求再传给窗口。
    if !state.egui_ctx.wants_keyboard_input() { full_output.platform_output.ime = None; }
    state
        .egui_winit
        .handle_platform_output(&state.window, std::mem::take(&mut full_output.platform_output));

    //直接切换职业时旧工坊立即隐藏，只有收起整个窗口才播放关窗声。
    let workshop = state.ui_state.show_workshop_panel.then_some(state.ui_state.workshop_job);
    if previous_workshop != workshop {
        if let Some(job) = previous_workshop {
            state.ui_state.workshop_pages.entry(job).or_default().cancel_sorting();
            if workshop.is_none() {
                state.audio.play_ui(SfxKind::WorkshopClose(job));
                ui_actions.closed_menu = false;
            }
        }
        if let Some(job) = workshop {
            state.audio.play_ui(SfxKind::WorkshopOpen(job));
            ui_actions.opened_menu = false;
        }
        ui_actions.clicked_ui = false;
        ui_actions.small_click = false;
    }
    if let Some(index) = ui_actions.dismiss_toast {
        state.scripts.dismiss_toast(index);
        state.audio.play_ui(SfxKind::BulletinPageUp);
    }
    for sound in ui_actions.sfx.drain(..) {
        state.audio.play_ui(sound);
    }
    if ui_actions.clicked_ui {
        state.audio.play_ui(SfxKind::UiClick);
    }
    if ui_actions.small_click {
        state.audio.play_ui(SfxKind::UiSmallClick);
    }
    if ui_actions.opened_menu {
        state.audio.play_ui(SfxKind::UiMenuOpen);
    }
    if ui_actions.closed_menu {
        state.audio.play_ui(SfxKind::UiMenuClose);
    }
    if ui_actions.submenu_select {
        state.audio.play_ui(SfxKind::UiSubmenuSelect);
    }
    if ui_actions.play_reroll {
        state.audio.play_ui(SfxKind::UiReroll);
    }
    if ui_actions.play_paper {
        state.audio.play_ui(SfxKind::UiPaperMenu);
    }
    if ui_actions.play_jobs_open {
        state.audio.play_ui(SfxKind::JobsOpen);
    }
    if ui_actions.play_jobs_close {
        state.audio.play_ui(SfxKind::JobsClose);
    }
    if ui_actions.play_prom_scroll_open {
        state.audio.play_ui(SfxKind::PromScrollOpen);
    }
    if ui_actions.play_prom_stamp {
        state.audio.play_ui(SfxKind::PromStamp);
    }
    if ui_actions.play_banner_grab {
        state.audio.play_ui(SfxKind::BannerGrab);
    }
    for sfx in ui_actions.extra_sfx {
        state.audio.play_ui(sfx);
    }
    if let Some(step) = ui_actions.play_story_writing {
        let sfx = match step {
            1 => SfxKind::StoryWriting1,
            2 => SfxKind::StoryWriting2,
            _ => SfxKind::StoryWriting3,
        };
        state.audio.play_ui(sfx);
    }
    if let Some(speed) = ui_actions.playback_speed {
        state.set_playback_speed(speed);
    }
    if ui_actions.toggle_building_grid {
        state.settings.building_grid = !state.settings.building_grid;
        state.settings.save(&state.project_root);
    }
    if ui_actions.save_settings || ui_actions.start_host_story || ui_actions.start_host_multiplayer
        || ui_actions.connect_remote_server.is_some() {
        apply_live_settings(state);
        state.settings.save(&state.project_root);
        if state.screen == ScreenState::InGame && state.world.ace_enabled()
            && state.world.town(local_player_id).preferences != state.settings.ace {
            dispatch_player_command(state, PlayerCommand::SetTownPreferences { preferences: state.settings.ace });
        }
        if state.screen == ScreenState::InGame && state.world.town(local_player_id).auto_rescue != state.settings.auto_rescue {
            dispatch_player_command(state, PlayerCommand::SetAutoRescue { enabled: state.settings.auto_rescue });
        }
    }
    if ui_actions.test_audio {
        state.audio.play_ui(SfxKind::UiConfirm);
    }
    if ui_actions.start_host_story || ui_actions.start_host_multiplayer {
        let mut room = state.embark.clone();
        room.reembark_crew = None;
        room.colony_scale = state.settings.default_colony_scale;
        state.host_embark = Some(room);
        state.ui_state.selected_roster_idx = 0;
    }
    if ui_actions.start_new_story {
        state.embark.reembark_crew = None;
        state.embark.roster_kingdom = None;
        state.embark.colony_scale = state.settings.default_colony_scale;
    }
    if ui_actions.start_new_story || ui_actions.start_host_story {
        state.ui_state.story_step = crate::ui::StoryStep::PickKingdom;
        state.ui_state.story_step_time = 0.0;
        state.ui_state.story_pic_bg_alpha = 0.0;
        state.ui_state.story_pic_cit_alpha = 0.0;
        state.ui_state.story_pic_mon_alpha = 0.0;
        state.ui_state.story_popup = None;
        state.ui_state.story_biome_warning = false;
        state.ui_state.settlement_pinned = false;
        state.screen = ScreenState::SelectStory;
        state.ui_state.show_mods_panel = false;
        state.ui_state.show_settings_panel = false;
        state.ui_state.show_about_panel = false;
        state.audio.play_ui(SfxKind::StoryWriting1);
    }
    if ui_actions.start_trial {
        //试玩的和平难度和随机队伍只用于本局，不写回开房配置。
        let mut cfg = EmbarkConfig::new(state.embark.world_seed, state.settings.default_colony_scale);
        cfg.apply_kingdom(KingdomKind::Ascendancy, assets.resources.vanilla.as_deref());
        cfg.game_mode = sh_sim::GameModeKind::Peaceful;
        begin_async_embark_loading(cfg, state, assets);
    } else if ui_actions.quick_embark {
        state.embark.reembark_crew = None;
        state.embark.colony_scale = state.settings.default_colony_scale;
        state.embark.ensure_roster_matches_kingdom(assets.resources.vanilla.as_deref());
        begin_async_embark_loading(state.embark.clone(), state, assets);
    }
    if let Some(scenario) = ui_actions.start_debug_scene {
        begin_async_debug_loading(state, assets, scenario);
    }
    if ui_actions.finish_stress_test {
        state.stress_bench.finish(&state.world);
        state.world.paused = true;
        state.audio.play_ui(SfxKind::LoadingSuccess);
    }
    if ui_actions.reopen_stress_report {
        state.stress_bench.phase = StressBenchPhase::ReportOpen;
        state.world.paused = true;
    }
    if ui_actions.resume_stress_roam {
        state.stress_bench.phase = StressBenchPhase::FreeRoam;
        state.world.paused = false;
    }
    if ui_actions.goto_story {
        state.screen = ScreenState::SelectStory;
    }
    if ui_actions.start_host_multiplayer {
        //从名册返回时直接编辑已确认的故事，避免重选同一派系时重摇队员。
        state.ui_state.story_step = crate::ui::StoryStep::Ready;
        state.ui_state.story_popup = None;
        state.ui_state.story_step_time = 6.0;
    }
    if ui_actions.goto_roster || ui_actions.start_host_multiplayer {
        //从物资页返回或客机重新编辑时保留每个槽位，包括未锁定的居民。
        if !is_remote_client && state.screen != ScreenState::SelectLoadout {
            state.host_embark.as_mut().unwrap_or(&mut state.embark)
                .ensure_roster_matches_kingdom(assets.resources.vanilla.as_deref());
        }
        if !is_remote_client {
            state.ui_state.crew_picker.crews = sh_sim::list_reembark_crews(&state.project_root, &assets.resources);
        }
        state.screen = ScreenState::SelectRoster;
    }
    if ui_actions.goto_loadout {
        state.screen = ScreenState::SelectLoadout;
    }
    if ui_actions.goto_settlement && is_remote_client {
        state.screen = ScreenState::InGame;
        state.tool = ToolMode::PlaceCampBanner;
        state.reset_world_input();
    } else if ui_actions.goto_settlement {
        state.ui_state.settlement_pinned = false;
        state.ui_state.settlement_roll_anim = 0.0;
        state.screen = ScreenState::SelectSettlement;
        state.audio.play_ui(SfxKind::UiPaperMenu);
    }
    if ui_actions.begin_embark_loading {
        let cfg = state.host_embark.as_ref().unwrap_or(&state.embark).clone();
        begin_async_embark_loading(cfg, state, assets);
    }
    if ui_actions.exit_app || ui_actions.back_to_menu {
        let target = if ui_actions.exit_app { crate::ui_settings::QuitTarget::Desktop } else { crate::ui_settings::QuitTarget::Menu };
        //回到主菜单时仍要提交本帧的界面纹理更新。
        if leave_session(state, assets, target) { return true; }
    }
    if ui_actions.reset_camera {
        state.camera.reset(state.world.camp_center);
    }
    if ui_actions.enter_walk {
        state.enter_walk();
    }
    if let Some(target_pos) = ui_actions.focus_pos {
        if state.camera.is_titan_focus(target_pos) {
            state.camera.focus_titan(target_pos, &state.world);
        } else {
            if let Some(node) = state.world.titan_root_at(target_pos) {
                state.ui_state.vision.focus_root(node.cell.y);
            }
            state.camera.focus_on(target_pos);
        }
    }
    if ui_actions.clear_selection {
        state.selected = None;
    } else if let Some(sel) = ui_actions.select_target {
        state.selected = Some(sel);
    }
    if let Some((kind, source)) = ui_actions.place_stored_item { begin_stored_placement(state, kind, source); }
    if let Some(node_id) = ui_actions.uproot_plant {
        dispatch_player_command(state, PlayerCommand::UprootPlant { node_id });
        state.audio.play_ui(SfxKind::UiConfirm);
    }
    if let Some(nid) = ui_actions.request_harvest_node {
        dispatch_player_command(state, PlayerCommand::HarvestNodeControl { node_id: nid, mark: true });
        state.audio.play_ui(SfxKind::UiConfirm);
    }
    if let Some(nid) = ui_actions.cancel_harvest_node {
        dispatch_player_command(state, PlayerCommand::HarvestNodeControl { node_id: nid, mark: false });
        state.audio.play_ui(SfxKind::UiCancel);
    }
    if let Some((zid, filter)) = ui_actions.update_stockpile_filter {

        dispatch_player_command(
            state,
            PlayerCommand::SetZoneConfig {
                zone_kind: 0,
                zone_id: zid,
                mask: filter.mask,
                sub_opt: 0,
                crop_key: None,
                delete: false,
            },
        );
    }
    if let Some(zid) = ui_actions.remove_stockpile_zone {
        dispatch_player_command(
            state,
            PlayerCommand::SetZoneConfig {
                zone_kind: 0,
                zone_id: zid,
                mask: 0,
                sub_opt: 0,
                crop_key: None,
                delete: true,
            },
        );
        if state.selected == Some(SelectedTarget::StockpileZone(zid)) {
            state.selected = None;
        }
        state.audio.play_ui(SfxKind::UiCancel);
    }
    if let Some((zid, crop)) = ui_actions.set_farm_crop {
        let crop_key = crop.map(|cid| state.world.crops.get(cid).key.clone());
        dispatch_player_command(
            state,
            PlayerCommand::SetZoneConfig {
                zone_kind: 1,
                zone_id: zid,
                mask: 0,
                sub_opt: 0,
                crop_key,
                delete: false,
            },
        );
    }
    if let Some(zid) = ui_actions.remove_farm_zone {
        dispatch_player_command(
            state,
            PlayerCommand::SetZoneConfig {
                zone_kind: 1,
                zone_id: zid,
                mask: 0,
                sub_opt: 0,
                crop_key: None,
                delete: true,
            },
        );
        if state.selected == Some(SelectedTarget::FarmZone(zid)) {
            state.selected = None;
        }
        if state.ui_state.show_crop_palette_for == Some(zid) {
            state.ui_state.show_crop_palette_for = None;
        }
    }
    if ui_actions.refresh_saved_templates {
        blueprints::reload_templates(state);
    }
    expedition::process(state, ui_actions.export_reembark, ui_actions.recover_reembark);
    if let Some(del_id) = ui_actions.delete_custom_template {
        match crate::build_editor::delete_custom_template(&state.project_root, &del_id) {
            Ok(()) => {
                let deleted = crate::ui_build_templates::custom_key(&del_id);
                state.ui_state.custom_build.recent_templates.retain(|id| id != &deleted);
                state.ui_textures.forget_template(&del_id);
                blueprints::reload_templates(state);
                state.ui_state.custom_build.notice = Some((state.egui_ctx.input(|i| i.time) + 2.5, lang::tr("client.app.removed_custom_template").into()));
                state.audio.play_ui(SfxKind::BuildButton);
            }
            Err(err) => {
                state.ui_state.custom_build.notice = Some((state.egui_ctx.input(|i| i.time) + 2.5, err));
                state.audio.play_ui(SfxKind::BuildError);
            }
        }
    }
    if let Some(brush) = ui_actions.building_brush {
        state.choose_building_brush(assets, brush);
    }
    if ui_actions.change_roof.is_some() || ui_actions.change_wall_height != 0 || ui_actions.hollow_stairs.is_some() {
        let terrain = &state.world.terrain;
        let draft = &mut state.ui_state.active_draft;
        let result = if let Some(hollow) = ui_actions.hollow_stairs {
            draft.hollow_stairs(hollow, terrain, assets, &mut state.brush_cache)
        } else if let Some(cfg) = ui_actions.change_roof {
            draft.change_roof(cfg, terrain, assets, &mut state.brush_cache)
        } else {
            draft.change_wall_height(ui_actions.change_wall_height, terrain, assets, &mut state.brush_cache)
        };
        if let Err(reason) = result {
            draft.feedback = Some(reason.into());
            state.audio.play_ui(SfxKind::BuildError);
        }
    }
    if let Some((site, name)) = ui_actions.save_building_template {
        blueprints::save_template(state, site, name);
    }
    if let Some(action) = ui_actions.site_edit { blueprints::edit_site(state, action, &assets.brushes); }
    if ui_actions.commit_build_draft { blueprints::place_draft(state, true); }
    if let Some(id) = ui_actions.start_blueprint { blueprints::start(state, id); }
    if let Some(bid) = ui_actions.remove_building {
        dispatch_player_command(
            state,
            PlayerCommand::BuildingControl { site_id: bid, op: 1 },
        );
        if state.selected == Some(SelectedTarget::Building(bid)) {
            state.selected = None;
        }
        state.audio.play_ui(SfxKind::BuildButton);
    }
    if let Some(fid) = ui_actions.remove_furniture {
        dispatch_player_command(
            state,
            PlayerCommand::FurnitureControl {
                furniture_id: fid,
                op: 0,
                cell: [0, 0, 0],
                yaw: 0.0,
                target_id: 0,
            },
        );
        if state.selected == Some(SelectedTarget::Furniture(fid)) {
            state.selected = None;
        }
        state.audio.play_ui(SfxKind::UiCancel);
    }
    if let Some((cid, request)) = ui_actions.promote_citizen {
        if state.remote_client.is_some() {
            dispatch_player_command(
                state,
                PlayerCommand::PromoteCitizen {
                    citizen_id: cid,
                    request,
                },
            );
            state.ui_state.promotion_error = None;
            if state.ui_state.promotion_stamp_anim.is_none() {
                state.ui_state.promotion_citizen_id = None;
            }
        } else {
            match state.world.request_promotion(0, cid, request) {
                Ok(()) => {
                    state.ui_state.promotion_error = None;
                    //盖章动画自然收尾时关闭窗口，撤回委任时直接关闭。
                    if state.ui_state.promotion_stamp_anim.is_none() {
                        state.ui_state.promotion_citizen_id = None;
                    }
                }
                Err(err) => {
                    state.ui_state.promotion_citizen_id = Some(cid);
                    state.ui_state.promotion_error = Some(err);
                    state.ui_state.promotion_stamp_anim = None;
                    state.audio.play_ui(SfxKind::UiCancel);
                }
            }
        }
    }
    if let Some((cid, race)) = ui_actions.set_citizen_race {
        dispatch_player_command(
            state,
            PlayerCommand::SetCitizenRace {
                citizen_id: cid,
                race_idx: race.index(),
            },
        );
    }
    if let Some((cid, outfit)) = ui_actions.set_citizen_outfit {
        dispatch_player_command(
            state,
            PlayerCommand::SetCitizenOutfit {
                citizen_id: cid,
                outfit_idx: outfit as u8,
            },
        );
    }
    if let Some((cid, flags)) = ui_actions.set_citizen_work_orders {
        dispatch_player_command(
            state,
            PlayerCommand::SetCitizenWorkOrders {
                citizen_id: cid,
                haul: flags.haul,
                mine: flags.mine,
                build: flags.build,
                job: flags.job,
            },
        );
    }
    if let Some((job, recipe_id, mode)) = ui_actions.enqueue_craft {
        let (maintain, count) = match mode {
            sh_sim::CraftOrderMode::Make(c) => (false, c),
            sh_sim::CraftOrderMode::Maintain(c) => (true, c),
        };
        dispatch_player_command(
            state,
            PlayerCommand::EnqueueCraft {
                job_idx: job.index(),
                recipe_id,
                maintain,
                count,
            },
        );
    }
    if let Some((request, confirmed)) = ui_actions.craft_plan {
        dispatch_player_command(state, PlayerCommand::ConfirmCraftPlan { request, confirmed });
    }
    if let Some((job, op)) = ui_actions.craft_queue_action {
        let job_idx = job.index();
        match op {
            CraftQueueOp::TogglePause => dispatch_player_command(
                state,
                PlayerCommand::CraftQueueOp { job_idx, op: 0, order_id: 0 },
            ),
            CraftQueueOp::PlaceAt { order, target } => dispatch_player_command(
                state,
                PlayerCommand::CraftQueuePlaceAt {
                    job_idx,
                    order_id: order,
                    target_id: target,
                },
            ),
            CraftQueueOp::SetPaused { order, paused } => dispatch_player_command(
                state,
                PlayerCommand::SetCraftOrderPaused { job_idx, order_id: order, paused },
            ),
            CraftQueueOp::Remove(id) => dispatch_player_command(
                state,
                PlayerCommand::CraftQueueOp { job_idx, op: 3, order_id: id },
            ),
        }
    }
    if ui_actions.toggle_town_alert {
        state.toggle_town_alert();
    }
    if let Some(hour) = ui_actions.set_time_of_day {
        dispatch_player_command(state, PlayerCommand::SetTimeOfDay { hour });
        let local_pid = state.remote_client.as_ref().map_or(0, |r| r.local_player_id);
        state.audio.sync_world_audio(&state.world, &state.motion, assets, local_pid);
    }
    if let Some(act_id) = ui_actions.trigger_mod_action && state.remote_client.is_none() {
        state.scripts.trigger_action(&act_id, &mut state.world);
        state.audio.play_ui(SfxKind::UiConfirm);
    }
    if let Some(season) = ui_actions.new_season {
        let sidx = sh_sim::Season::ALL.iter().position(|s| *s == season).unwrap_or(0) as u8;
        dispatch_player_command(state, PlayerCommand::SetSeason { season_idx: sidx });
        state.renderer.sync_dirty_chunks(&mut state.world, assets);
        let local_pid = state.remote_client.as_ref().map_or(0, |r| r.local_player_id);
        state.audio.sync_world_audio(&state.world, &state.motion, assets, local_pid);
    }

    // 执行全部统一权威玩家指令（若为客机则经网络上报服务端，单人/房主直接本地执行）
    if let Some(picker) = ui_actions.mod_picker && state.screen == ScreenState::InGame
        && state.tool != ToolMode::PlaceCampBanner {
        state.clear_marquee();
        state.tool = ToolMode::Select;
        state.ui_state.mod_picker = Some(picker);
    }
    for cmd in ui_actions.player_commands {
        dispatch_player_command(state, cmd);
    }

    // 联机开房、开关房间监听与连接独立服务端/好友房间
    if ui_actions.toggle_host_server {
        if let Some(mut h) = state.host_server.take() {
            h.shutdown();
            state.world.walkers = Default::default();
            state.world.mp_settings.allow_remote_connections = false;
        } else {
            state.world.mp_settings.allow_remote_connections = true;
            let port = state.world.mp_settings.server_port;
            match HostNetworkServer::bind(port) {
                Ok(srv) => {
                    state.host_server = Some(srv);
                    state.ui_state.mp_status_error = None;
                }
                Err(e) => state.ui_state.mp_status_error = Some(e),
            }
        }
    }
    if let Some((pending, pname, tname, kidx)) = ui_actions.connect_remote_server {
        let catalog = sh_net::SessionCatalog::capture(&assets.resources, &assets.crops);
        match RemoteClientSession::connect(pending, pname, tname, kidx, catalog) {
            Ok(client) => {
                state.remote_client = Some(client);
                state.ui_state.mp_status_error = None;
            }
            Err(e) => {
                log::warn!("{}", lang::trf("client.app.online_connection_failed", &[format_args!("{e}")]));
                state.ui_state.mp_status_error = Some(e);
            }
        }
    }

    //每帧处理一个明确的存档操作，失败时保留窗口和旧世界。
    let save_result = if ui_actions.save_before_quit {
        saves::before_quit(state)
    } else if ui_actions.save_new_slot {
        saves::manual(state, None)
    } else if let Some(slot) = ui_actions.save_overwrite_slot {
        saves::manual(state, Some(slot))
    } else if let Some(slot) = ui_actions.load_save_slot {
        saves::load(state, assets, slot)
    } else if let Some(slot) = ui_actions.delete_save_slot {
        saves::delete(state, slot)
    } else {
        Ok(())
    };
    if let Err(e) = save_result {
        saves::report_error(state, e);
    }

    // 模组管理器目录浏览、生成标准示例 Mod 与保存/热重载完整流程
    if ui_actions.open_mods_folder {
        let dir = state.project_root.join("mods");
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::process::Command::new("explorer").arg(&dir).spawn();
    }
    if ui_actions.open_logs_folder || ui_actions.open_player_log {
        diagnostics::open_log(ui_actions.open_player_log, &mut state.ui_state);
    }
    if ui_actions.rescan_mods || ui_actions.create_sample_mod {
        let result = mods::scan(state, assets, paths, ui_actions.create_sample_mod);
        mods::feedback(state, result);
    } else if ui_actions.change_language.is_some() || ui_actions.reload_mods.is_some() {
        state.reset_world_input();
        let language_only = ui_actions.change_language.is_some();
        let language = ui_actions.change_language.unwrap_or_else(|| state.settings.language.clone());
        let cfg = ui_actions.reload_mods.unwrap_or_else(|| assets.mod_config.clone());
        match loading::Job::start(paths, language, Some(cfg), None) {
            Ok(mut job) => {
                job.language_only = language_only;
                state.mod_job = Some(job);
            }
            Err(e) => mods::feedback(state, Err(e)),
        }
    }

    //执行开发者调试动作
    if !ui_actions.dev_actions.is_empty() {
        let mut need_chunk_sync = false;
        for act in ui_actions.dev_actions {
            //联机客机只能导出诊断，修改世界的指令由房主结算。
            if is_remote_client && !matches!(act, sh_sim::DevAction::DumpWorldDiagnostics) {
                sh_assets::logger::push_log(sh_assets::logger::LogLevel::Warn, "dev", lang::tr("client.app.please_let_owner_carry_out"));
                continue;
            }
            if matches!(act, sh_sim::DevAction::SetSeason(_)) {
                need_chunk_sync = true;
            }
            let show_result = matches!(act, sh_sim::DevAction::ForceJob(..) | sh_sim::DevAction::AdjustAttribute(..)
                | sh_sim::DevAction::AddTrait(..) | sh_sim::DevAction::RemoveTrait(..)
                | sh_sim::DevAction::KillUnit(_) | sh_sim::DevAction::Unlock(..));
            let summary = state.world.execute_dev_action(act);
            if show_result {
                state.ui_state.dev_units.result.clone_from(&summary);
            }
            sh_assets::logger::push_log(sh_assets::logger::LogLevel::Info, "dev", summary);
        }
        if need_chunk_sync {
            state.renderer.sync_dirty_chunks(&mut state.world, assets);
            let local_pid = state.remote_client.as_ref().map_or(0, |r| r.local_player_id);
            state.audio.sync_world_audio(&state.world, &state.motion, assets, local_pid);
        }
    }
    if state.screen != ScreenState::InGame || preview_tool != state.tool {
        furn_preview = None;
        camp = None;
        template_preview::update_preview(state, assets);
    }
    let mesh_start = Instant::now();
    let cuts = if state.mining_view() { state.world.mining_zones.as_slice() } else { &[] };
    state.renderer.building_cut.whole_buildings = state.world.ace_enabled() && !state.settings.graphics.terrain_slice_buildings
        && matches!(state.ui_state.vision.mode, crate::terrain_vision::TerrainMode::Slice(_));
    state.renderer.mining_cut.update(&mut state.world.terrain, cuts,state.ui_state.vision.mode);
    state.renderer.sync_dirty_chunks(&mut state.world, assets);
    let editing = state.ui_state.editing_draft(state.tool, state.selected) && state.screen == ScreenState::InGame;
    state.renderer.edited_site = state.ui_state.site_edit.as_ref().filter(|_| editing).map(|edit| edit.id);
    state.renderer.sync_dirty_buildings(&mut state.world,state.ui_state.vision.building,state.camera.eye_position());
    if editing {
        let showing = state.ui_state.draft_preview.as_mut().unwrap_or(&mut state.ui_state.active_draft);
        state.renderer.sync_draft_mesh(showing);
    }
    let mesh_ms = mesh_start.elapsed().as_secs_f32() * 1000.0;
    if state.screen == ScreenState::InGame { state.models.sync_landscape(&state.renderer.device, assets, &state.world); }
    state.renderer.scene.sync(&state.world, assets, &state.models);
    if state.screen == ScreenState::InGame {
        state.renderer.scene.doors.update(&state.world, &state.motion, &state.audio);
        state.renderer.scene.building_alerts.update(&state.world, assets, now, &state.audio);
    }
    let fixture_valid = matches!(camp, Some(Ok(_))) || furn_preview.as_ref().is_some_and(|f| f.problem.is_none());
    let (hovered, draft_hit) = state.update_cursor_shape(assets, cursor_icon, hovered_handle.is_some(), fixture_valid);
    state.hovered_order = hovered;
    //准星只控制描边，不把目标传给俯视模式的指令、属性面板和地图标记。
    let selection = if let Some(walk) = &state.walk {
        crate::renderer::EntitySelection { hovered: walk.highlight(state.world.viewer), selected: None }
    } else {
        crate::renderer::EntitySelection { hovered,
            selected: if state.screen == ScreenState::InGame { state.selected } else { None } }
    };
    let mut map_marks = state.build_map_marks(hovered, assets, furn_preview.as_ref(), draft_hit);
    if state.ui_state.vision.appeal_enabled { state.ui_state.vision.probe.draw_tiles(&mut map_marks); }
    let ladder_preview = state.hover_hit.filter(|_| state.screen == ScreenState::InGame && state.tool == ToolMode::BuildLadder).and_then(|hit| {
        let normal = IVec2::new(hit.normal.x, hit.normal.z);
        state.world.ladder_column(hit.cell, normal).map(|(base, height)| (base, normal, height))
    });
    let party_banner_preview = state.hover_hit.filter(|_| state.screen == ScreenState::InGame).and_then(|hit| {
        if state.tool == ToolMode::PartyAttack && hovered.is_some() { return None; }
        let cell = hit.cell + hit.normal;
        let marker = match state.tool {
            ToolMode::PartyDefend | ToolMode::PartyAttack | ToolMode::PartyMove => state.ui_state.selected_party_idx,
            ToolMode::Teleport(id) if hit.normal == IVec3::Y
                && state.world.teleport_target(state.world.viewer, id, cell).is_some() => 0,
            _ => return None,
        };
        Some((marker, cell.as_vec3() + Vec3::new(0.5, 0.0, 0.5)))
    });
    let overlays = build_overlays(state, camp);
    state.renderer.activity_overlays.prepare(&state.renderer.device,&state.renderer.queue,
        (state.screen == ScreenState::InGame && state.walk.is_none()).then_some(&state.world),&state.camera,&state.models,
        Vec2::new(state.renderer.config.width as f32,state.renderer.config.height as f32),&state.renderer.mining_cut, &state.renderer.scene);
    let render_start = Instant::now();
    match state.renderer.render_frame(
        &state.world,
        &state.motion,
        assets,
        &state.camera,
        &mut state.models,
        &mut state.particles,
        selection,
        furn_preview.as_ref(),
        camp.and_then(Result::ok),
        ladder_preview,
        party_banner_preview,
        state.template_preview.as_ref().and_then(template_preview::TemplatePreview::drawing),
        editing.then(|| state.ui_state.draft_preview.as_ref().unwrap_or(&state.ui_state.active_draft)),
        &overlays,
        &map_marks,
        &state.ui_state.vision,
        full_output,
        &state.egui_ctx,
    ) {
        Ok(()) => {
            let render_ms = render_start.elapsed().as_secs_f32() * 1000.0;
            //与帧率使用相同的平滑系数，避免高速下每帧模拟步数不同造成读数跳动。
            for (avg, ms) in state.renderer.stats.phase_ms.iter_mut().zip([sim_ms, ui_ms, mesh_ms, render_ms]) {
                *avg += (ms - *avg) * 0.08;
            }
        }
        Err(err @ (wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Timeout)) => {
            log::warn!("{}", lang::trf("client.app.vulkan_display_frame_available_exchange", &[format_args!("{err}")]));
            state.surface_state = SurfaceState::Refresh;
            state.window.request_redraw();
        }
        Err(err) => log::error!("{}", lang::trf("client.app.vulkan_render_frame_error", &[format_args!("{err}")])),
    }
    if let Some((name, pos)) = state.renderer.take_titan_cue() {
        state.audio.titan_action(name, pos);
    }
    false
}

//客机先显示本次输入，实际操作由房主统一结算。
fn dispatch_player_command(state: &mut RunningState, cmd: PlayerCommand) {
    if let PlayerCommand::SetMarketPreference { choice: sh_sim::shop::MarketChoice::Notice(notice) } = &cmd
        && state.world.ace_enabled() {
        state.settings.ace.merchant_notifications = *notice;
        state.settings.save(&state.project_root);
    }
    if let PlayerCommand::BuildingControl { site_id, op: op @ (2 | 3) } = cmd {
        restock::submit(state, site_id, op);
        return;
    }
    if let Some(remote) = state.remote_client.as_mut() {
        remote.submit_input(&mut state.world, cmd);
    } else {
        state.world.apply_player_command(0, cmd);
    }
}

//按当前工具绘制营地占地或单格放置光标。
fn build_overlays(state: &RunningState, camp: Option<Result<crate::renderer::CampPreview, &'static str>>) -> Vec<OverlayBox> {
    let _timing = sh_assets::profile::function(concat!(module_path!(), "::build_overlays"));
    let mut overlays = Vec::new();
    if state.screen != ScreenState::InGame {
        return overlays;
    }

    //单个实体落址保留紧贴目标面的光标，区域工具由地图标记管线绘制。
    if let Some(hit) = state.hover_hit {
        let cell = hit.cell + hit.normal;
        if let Some(result) = camp {
            state.camp_overlays(cell, result, &mut overlays);
        } else if state.tool == ToolMode::Place {
            overlays.push(OverlayBox {
                transform: Mat4::from_translation(cell.as_vec3()),
                color: [0.35, 0.88, 1.0, 0.28],
            });
        }
    }

    overlays
}

//起笔先拾取可见草图，拖动沿起笔高度展开。空白处沿用手选楼层。
fn draft_brush_cell(state: &RunningState) -> Option<IVec3> {
    use sh_assets::building_template::BuildVoxelKind as Kind;
    let draft = &state.ui_state.active_draft;
    let floor = draft.base_ground_y? + draft.floor_offset;
    let (origin, dir) = state.cursor_ray()?;
    if matches!(state.tool, ToolMode::BuildBlocks | ToolMode::BuildCustomWall | ToolMode::BuildCustomFloor | ToolMode::BuildCustomRoom)
        && let Some(hit) = draft_tools::surface_hit(draft, origin, dir, state.draft_ray_limit())
        && hit.cell.y >= floor {
        if state.tool == ToolMode::BuildBlocks {
            //方块画笔从支撑格上一格落笔，侧面点选也能向外接出挑檐。
            return Some(hit.cell + hit.normal - IVec3::Y);
        }
        if hit.normal == IVec3::Y {
            let level = matches!(draft.voxels[&hit.cell].kind, Kind::Floor | Kind::Road);
            return Some(if level || state.tool == ToolMode::BuildCustomWall { hit.cell } else { hit.cell + IVec3::Y });
        }
    }
    let y = if state.tool == ToolMode::BuildRoof {
        draft.roof_plane(floor, state.ui_state.custom_build.wall_height)
    } else { floor };
    let xz = pick_marquee_xz(&state.world, origin, dir, (y + 1) as f32)?;
    Some(IVec3::new(xz.x, y, xz.y))
}

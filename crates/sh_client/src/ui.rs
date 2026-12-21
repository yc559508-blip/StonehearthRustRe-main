use sh_assets::i18n as lang;
use egui::Context;
use glam::Vec3;
use sh_assets::AssetDatabase;
use sh_assets::manifest::ModSummary;
use sh_assets::palette::Season;
use sh_mods::ModRuntime;
use sh_sim::{
    CitizenRace, ConnectionState, CraftOrderMode, CropId, DEFAULT_SERVER_PORT, EmbarkConfig,
    GameWorld, JobId, OutfitStyle, PlayerCommand, PlayerId, SaveSlotMeta, StockpileFilter,
    StressScenario, WorkOrderFlags,
};

use crate::audio::AudioEngine;
use crate::camera::OrbitCamera;
use crate::renderer::RenderStats;
use crate::settings::GameSettings;
use crate::stress_bench::StressBenchState;
use crate::ui_assets::UiTextures;
use crate::ui_build::{
    CustomBuildConfig, draw_build_window, draw_furniture_catalog_window,
};
use crate::ui_bulletins::draw_original_bulletins_and_dialogs;
use crate::ui_character_sheet::draw_citizen_character_sheet;
use crate::ui_combat::draw_original_party_editor;
use crate::ui_dev_log::draw_dev_log_window;
use crate::ui_dev_tools::draw_dev_tools;
use crate::ui_farm::draw_crop_palette;
pub use crate::ui_commands::{ManagementPanel, StartSubMenu, ToolMode};
use crate::ui_hud::{draw_original_town_window, draw_original_unit_frame};
use crate::ui_jobs::{draw_original_citizens_window, draw_promotion_tree_modal};
use crate::ui_menu::draw_command_bar;
use crate::ui_mods::{draw_mod_toasts, draw_mods_panel};
use crate::ui_multiplayer::{
    draw_multiplayer_hud_badges, draw_original_chat_window, draw_original_multiplayer_menu,
    draw_player_trade_window, draw_title_multiplayer_modal,
};
use crate::ui_save::draw_original_save_view;
use crate::ui_status::{draw_calendar_controls, draw_status_bar};
use crate::ui_roster::{draw_loadout_screen, draw_roster_screen};
use crate::ui_settings::{QuitTarget, draw_esc_menu, draw_quit_confirm, draw_settings_window};
use crate::ui_settlement::{SettlementMapCache, draw_loading_screen, draw_settlement_screen};
use crate::ui_shell::{draw_story_screen, draw_title_screen};
use crate::ui_stress::{draw_stress_hud, draw_stress_report_modal};
use crate::ui_workshop::draw_original_workshop_window;

//完整开局与游戏主界面状态机
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenState {
    Title,
    SelectStory,
    SelectRoster,
    SelectLoadout,
    SelectSettlement,
    Loading,
    InGame,
}

//故事书渐进阶段（依次选派系 -> 选生态 -> 选难度 -> 可点击红字重选并开始故事）
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum StoryStep {
    #[default]
    PickKingdom,
    PickBiome,
    PickGameMode,
    Ready,
}

// 故事板弹窗类别
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoryPickerTab {
    Kingdom,
    Biome,
    GameMode,
}

//设置页签按顺序排列。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    Graphics,
    Audio,
    System,
    Gameplay,
    Ace,
    Controls,
}

//关于窗口的声明、制作名单和玩家反馈入口。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AboutTab {
    Version,
    Permissions,
    License,
    Original,
    Credits,
    Feedback,
}

//工坊制作队列操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CraftQueueOp {
    TogglePause,
    SetPaused { order: u32, paused: bool },
    PlaceAt { order: u32, target: u32 },
    Remove(u32),
}

pub(crate) mod ownership;

//左下角选中框对应的世界对象。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectedTarget {
    Citizen(u32),
    Mount(PlayerId),
    Hostile(u32),
    EnemyCampPiece(u32, usize),
    WildCritter(u32),
    Livestock(u32),
    Traveler(u32),
    Visitor(u32),
    StandaloneLadder(u32),
    HarvestNode(u32),
    StockpileZone(u32),
    FarmZone(u32),
    PastureZone(u32),
    TrappingZone(u32),
    MiningZone(u32),
    Ore(glam::IVec3),
    Building(u32),
    CampProp(u32),
    Furniture(u32),
    DroppedItem(u32),
    Party(u8),
    AlliedParty(PlayerId, u8),
    Signal(u32),
}

impl SelectedTarget {
    //战术栏和右键快令都只接受本城的小队、战斗职业或已编队居民。
    pub(crate) fn combat_party(self, world: &GameWorld, owner: PlayerId) -> Option<u8> {
        match self {
            Self::Party(index) if (index as usize) < sh_sim::PARTY_COUNT => Some(index),
            Self::Citizen(id) => {
                let c = world.citizens.iter().find(|c| c.id == id && c.owner == owner)?;
                c.party.or_else(|| c.job.is_combat().then_some(0))
            }
            _ => None,
        }
    }
}

// 顶部任务接取/完成/移民迎新/晋升仪式动画提示横幅
#[derive(Debug, Clone)]
pub struct QuestFeedbackBanner {
    pub title: String,
    pub subtitle: String,
    pub accent_rgb: [u8; 3],
    pub focus_pos: Option<Vec3>,
    pub age: f32,
    pub duration: f32,
}

//界面面板的持久化状态。
pub struct UiState {
    pub vision: crate::terrain_vision::TerrainVision,
    pub walk_error: Option<(f64, &'static str)>,
    pub(crate) storm_meter: crate::ui_status::titan::StormMeter,
    pub open_submenu: Option<StartSubMenu>,
    pub show_town_panel: bool,
    pub(crate) compendium: crate::ui_compendium::Compendium,
    pub town_tab: u8,
    pub journal_day: Option<u32>,
    pub town_inv_search: String,
    pub town_inv_filter: u8,
    pub bed_picker_open_for: Option<u32>,
    pub bed_search: String,
    pub show_citizens_panel: bool,
    pub show_workshop_panel: bool,
    pub workshop_job: JobId,
    pub(crate) workshop_pages: std::collections::HashMap<JobId, crate::ui_workshop::WorkshopPage>,
    pub(crate) workshop_history: Vec<crate::ui_workshop::ReturnPage>,
    pub stockpile_contents: bool,
    pub(crate) storage_links: Option<crate::ui_hud::StorageLinks>,
    pub tutorial_stats_seen: bool,
    pub tutorial_delay: Option<(sh_sim::tutorial::IntroTutorial, f64)>,
    pub promotion_citizen_id: Option<u32>,
    pub promotion_selected_job: JobId,
    pub promotion_error: Option<String>,
    //保存发令时的居民、职业和界面时钟，模拟暂停时仍可播放盖章。
    pub promotion_stamp_anim: Option<(u32, JobId, f64)>,
    pub show_clock_popup: bool,
    pub mine_custom_depth: i32,
    pub farm_layout: u8,
    pub farm_rotated: bool,
    pub show_mods_panel: bool,
    pub show_settings_panel: bool,
    pub show_esc_menu: bool,
    pub quit_request: Option<QuitTarget>,
    pub show_about_panel: bool,
    pub about_tab: AboutTab,
    pub title_splash_skipped: bool,
    pub title_fade: f32,
    pub settings_tab: SettingsTab,
    pub settings_draft: Option<GameSettings>,
    pub story_step: StoryStep,
    pub story_step_time: f32,
    pub story_pic_cit_alpha: f32,
    pub story_pic_bg_alpha: f32,
    pub story_pic_mon_alpha: f32,
    pub story_popup: Option<StoryPickerTab>,
    pub story_biome_warning: bool,
    pub selected_roster_idx: usize,
    pub settlement_pinned: bool,
    pub settlement_roll_anim: f32,
    pub show_crop_palette_for: Option<u32>,
    pub viewed_farm: Option<u32>,
    pub show_build_panel: bool,
    pub selected_template_idx: Option<usize>,
    pub blueprint_problem: Option<String>,
    //未指定地基高度时采用所选模板的下沉提示。
    pub template_sunk: Option<bool>,
    //未手动调整地基时，落到已有楼板会自动放在表面。
    pub template_on_floor: bool,
    pub template_adjusted: bool,
    pub selected_custom_template: Option<String>,
    pub build_confirmation: Option<crate::ui_build_designer::BuildConfirmation>,
    pub template_kingdom_filter: u8,
    pub template_search: String,
    pub custom_build: CustomBuildConfig,
    pub active_draft: crate::build_editor::BuildingDraft,
    pub(crate) site_edit: Option<crate::ui_build::SiteEdit>,
    pub draft_preview: Option<crate::build_editor::BuildingDraft>,
    pub saved_templates: Vec<sh_assets::building_template::CompiledBlueprint>,
    pub(crate) template_index: crate::ui_build_templates::TemplateIndex,
    pub reembark_feedback: Option<Result<String, String>>,
    pub reembark_recovery: Option<sh_sim::ReEmbarkCrew>,
    pub crew_picker: crate::ui_reembark::CrewPicker,
    pub show_furniture_panel: bool,
    pub placement_notice: Option<(f64, String)>,
    pub furniture_search: String,
    pub fence_pattern: Vec<String>,
    pub editing_fence: bool,
    pub placing_fence: bool,
    pub selected_furniture_uri: Option<String>,
    pub selected_furniture_source: Option<sh_sim::installation::StockSelection>,
    pub placement_rot_steps: i32,
    // 联机界面、聊天、玩家间交易状态
    pub show_mp_join_modal: bool,
    pub mp_modal_tab: u8,
    pub mp_join_addr: String,
    pub mp_join_port: String,
    pub mp_pending: Option<sh_net::client::PendingConnection>,
    pub mp_join_kingdom: u8,
    pub mp_status_error: Option<String>,
    pub mp_host_port: u16,
    pub mp_host_max_players: u8,
    pub mp_host_anarchy: bool,
    pub show_mp_menu: bool,
    pub show_mp_settings: bool,
    pub mp_selected_player: Option<PlayerId>,
    pub mp_reveal_selected: bool,
    pub show_chat_window: bool,
    pub chat_input: String,
    pub chat_read_count: usize,
    pub trade_target_player: Option<PlayerId>,
    pub(crate) trade: crate::ui_multiplayer::TradeUi,
    //存档窗口和保存后退出共用同一个后台写入状态。
    pub show_save_panel: bool,
    pub save_mod_review: Option<crate::ui_save::ModReview>,
    pub selected_save_slot: Option<String>,
    pub new_save_name: String,
    pub(crate) save_confirmation: Option<crate::ui_save::ConfirmSlot>,
    pub save_busy: bool,
    pub quit_saving: bool,
    pub focus_saved_slot: bool,
    pub save_feedback: Option<String>,
    pub hotkey_capturing: Option<crate::ui_settings::controls::Capture>,
    // 战斗小队编组与牧场/公告/商店/每日报告/城镇晋升弹窗状态
    pub show_party_editor: bool,
    pub selected_party_idx: u8,
    pub ordering_citizen: Option<u32>,
    pub show_immigration_dialog: bool,
    pub immigration_anim_t: f32,
    pub immigration_sfx_stage: u8,
    pub immigration_last_day: u32,
    pub active_shop_trader_id: Option<u32>,
    pub shop: crate::ui_shop::ShopUi,
    pub show_city_tier_dialog: bool,
    pub(crate) town_choice: crate::ui_quest_dialogs::TownChoice,
    pub town_tier_success_tier: Option<u8>,
    pub tier_reveal_started: Option<f64>,
    pub tier_revealed: u8,
    pub tier_jingle_played: bool,
    pub active_bulletin_id: Option<u32>,
    pub pending_visit_dialog: Option<(Option<u32>, u32)>,
    pub active_quest_id: Option<u32>,
    pub(crate) notifications: crate::ui_bulletins::Notifications,
    pub(crate) story_reveal: Option<(u32, f64)>,
    pub quest_banner: Option<QuestFeedbackBanner>,
    pub viewed_animal_zone: Option<SelectedTarget>,
    pub animal_palette: bool,
    pub(crate) animal_change: Option<crate::ui_animal_zones::Change>,
    pub(crate) pet_window: Option<crate::ui_character_sheet::pet::PetWindow>,
    pub character_sheet_citizen_id: Option<u32>,
    pub character_sheet_tab: u8,
    // 三栏模组管理器草稿、选中项、搜索与页签状态
    pub mod_draft_config: Option<sh_assets::mod_manager::ModConfig>,
    pub scanned_mods: Option<Vec<sh_assets::mod_manager::DiscoveredMod>>,
    pub mod_reload_error: Option<String>,
    pub mod_panel_open: bool,
    pub mod_windows: std::collections::HashSet<String>,
    pub(crate) mod_picker: Option<crate::ui_mods::map::Picker>,
    pub mod_selected_ns: Option<String>,
    pub mod_search: String,
    pub mod_detail_tab: u8,
    // 实时日志控制台开关、级别/分类筛选、搜索与选中项
    pub show_dev_log: bool,
    pub show_profiler: bool,
    pub log_show_error: bool,
    pub log_show_warn: bool,
    pub log_show_info: bool,
    pub log_show_debug: bool,
    pub dev_toolbar_hidden: bool,
    pub entity_info: Option<SelectedTarget>,
    pub log_auto_scroll: bool,
    pub log_search: String,
    pub log_category_filter: String,
    pub log_selected_id: Option<u64>,
    //开发者工具的窗口和筛选状态。
    pub show_dev_actions: bool,
    pub show_dev_inspector: bool,
    pub dev_god_mode: bool,
    pub dev_action_search: String,
    pub(crate) dev_units: crate::ui_dev_tools::UnitTools,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            open_submenu: None,
            vision: Default::default(),
            walk_error: None,
            storm_meter: Default::default(),
            show_town_panel: false,
            compendium: Default::default(),
            town_tab: 0,
            journal_day: None,
            town_inv_search: String::new(),
            town_inv_filter: 0,
            bed_picker_open_for: None,
            bed_search: String::new(),
            show_citizens_panel: false,
            show_workshop_panel: false,
            workshop_job: JobId::Carpenter,
            workshop_pages: Default::default(),
            workshop_history: Vec::new(),
            stockpile_contents: false,
            storage_links: None,
            tutorial_stats_seen: false,
            tutorial_delay: None,
            promotion_citizen_id: None,
            promotion_selected_job: JobId::Worker,
            promotion_error: None,
            promotion_stamp_anim: None,
            show_clock_popup: false,
            mine_custom_depth: 1,
            farm_layout: 0,
            farm_rotated: false,
            show_mods_panel: false,
            show_settings_panel: false,
            show_esc_menu: false,
            quit_request: None,
            show_about_panel: false,
            about_tab: AboutTab::Version,
            title_splash_skipped: false,
            title_fade: 0.0,
            settings_tab: SettingsTab::default(),
            settings_draft: None,
            story_step: StoryStep::default(),
            story_step_time: 0.0,
            story_pic_cit_alpha: 0.0,
            story_pic_bg_alpha: 0.0,
            story_pic_mon_alpha: 0.0,
            story_popup: None,
            story_biome_warning: false,
            selected_roster_idx: 0,
            settlement_pinned: false,
            settlement_roll_anim: 0.0,
            show_crop_palette_for: None,
            viewed_farm: None,
            show_build_panel: false,
            selected_template_idx: None,
            blueprint_problem: None,
            template_sunk: None,
            template_on_floor: false,
            template_adjusted: false,
            selected_custom_template: None,
            build_confirmation: None,
            template_kingdom_filter: 0,
            template_search: String::new(),
            custom_build: CustomBuildConfig::default(),
            active_draft: crate::build_editor::BuildingDraft::default(),
            site_edit: None,
            draft_preview: None,
            saved_templates: Vec::new(),
            template_index: Default::default(),
            reembark_feedback: None,
            reembark_recovery: None,
            crew_picker: Default::default(),
            show_furniture_panel: false,
            placement_notice: None,
            furniture_search: String::new(),
            fence_pattern: Vec::new(),
            editing_fence: false,
            placing_fence: false,
            selected_furniture_uri: None,
            selected_furniture_source: None,
            placement_rot_steps: 0,
            show_mp_join_modal: false,
            mp_modal_tab: 0,
            mp_join_addr: "127.0.0.1".into(),
            mp_join_port: DEFAULT_SERVER_PORT.to_string(),
            mp_pending: None,
            mp_join_kingdom: 0,
            mp_status_error: None,
            mp_host_port: DEFAULT_SERVER_PORT,
            mp_host_max_players: 4,
            mp_host_anarchy: false,
            show_mp_menu: false,
            show_mp_settings: false,
            mp_selected_player: None,
            mp_reveal_selected: false,
            show_chat_window: false,
            chat_input: String::new(),
            chat_read_count: 0,
            trade_target_player: None,
            trade: Default::default(),
            show_save_panel: false,
            save_mod_review: None,
            selected_save_slot: None,
            new_save_name: String::new(),
            save_confirmation: None,
            save_busy: false,
            quit_saving: false,
            focus_saved_slot: false,
            save_feedback: None,
            hotkey_capturing: None,
            show_party_editor: false,
            selected_party_idx: 0,
            ordering_citizen: None,
            show_immigration_dialog: false,
            immigration_anim_t: 0.0,
            immigration_sfx_stage: 0,
            immigration_last_day: 0,
            active_shop_trader_id: None,
            shop: Default::default(),
            show_city_tier_dialog: false,
            town_choice: Default::default(),
            town_tier_success_tier: None,
            tier_reveal_started: None,
            tier_revealed: 0,
            tier_jingle_played: false,
            active_bulletin_id: None,
            pending_visit_dialog: None,
            active_quest_id: None,
            notifications: Default::default(),
            story_reveal: None,
            quest_banner: None,
            viewed_animal_zone: None,
            animal_palette: false,
            animal_change: None,
            pet_window: None,
            character_sheet_citizen_id: None,
            character_sheet_tab: 0,
            mod_draft_config: None,
            scanned_mods: None,
            mod_reload_error: None,
            mod_panel_open: false,
            mod_windows: Default::default(),
            mod_picker: None,
            mod_selected_ns: None,
            mod_search: String::new(),
            mod_detail_tab: 0,
            show_dev_log: false,
            show_profiler: false,
            log_show_error: true,
            log_show_warn: true,
            log_show_info: true,
            log_show_debug: false,
            dev_toolbar_hidden: false,
            entity_info: None,
            log_auto_scroll: true,
            log_search: String::new(),
            log_category_filter: "all".to_string(),
            log_selected_id: None,
            show_dev_actions: false,
            show_dev_inspector: false,
            dev_god_mode: false,
            dev_action_search: String::new(),
            dev_units: Default::default(),
        }
    }
}

//建造试验由玩家自行结束，计时压测仍生成性能报告。
#[derive(Clone, Copy)]
pub enum DebugScene {
    Construction(crate::stress_bench::ConstructionTest),
    Stress(StressScenario),
}

#[derive(Default)]
pub struct UiActions {
    pub(crate) mod_picker: Option<crate::ui_mods::map::Picker>,
    pub sfx: Vec<crate::audio::SfxKind>,
    pub start_new_story: bool,
    pub start_trial: bool,
    pub quick_embark: bool,
    pub start_debug_scene: Option<DebugScene>,
    pub finish_stress_test: bool,
    pub reopen_stress_report: bool,
    pub resume_stress_roam: bool,
    pub goto_story: bool,
    pub goto_roster: bool,
    pub goto_loadout: bool,
    pub goto_settlement: bool,
    pub begin_embark_loading: bool,
    pub back_to_menu: bool,
    pub exit_app: bool,
    pub save_settings: bool,
    pub toggle_building_grid: bool,
    pub change_language: Option<String>,
    pub test_audio: bool,
    pub reset_camera: bool,
    pub enter_walk: bool,
    pub focus_pos: Option<Vec3>,
    pub select_target: Option<SelectedTarget>,
    pub clear_selection: bool,
    pub new_season: Option<Season>,
    pub set_time_of_day: Option<f32>,
    pub clicked_ui: bool,
    pub small_click: bool,
    pub opened_menu: bool,
    pub closed_menu: bool,
    pub submenu_select: bool,
    pub play_reroll: bool,
    pub play_paper: bool,
    pub play_story_writing: Option<u8>,
    pub play_jobs_open: bool,
    pub play_jobs_close: bool,
    pub play_prom_scroll_open: bool,
    pub play_prom_stamp: bool,
    pub play_banner_grab: bool,
    pub extra_sfx: Vec<crate::audio::SfxKind>,
    pub playback_speed: Option<f32>,
    pub request_harvest_node: Option<u32>,
    pub uproot_plant: Option<u32>,
    pub cancel_harvest_node: Option<u32>,
    pub update_stockpile_filter: Option<(u32, StockpileFilter)>,
    pub remove_stockpile_zone: Option<u32>,
    pub set_farm_crop: Option<(u32, Option<CropId>)>,
    pub remove_farm_zone: Option<u32>,
    pub remove_building: Option<u32>,
    pub remove_furniture: Option<u32>,
    pub place_stored_item: Option<(sh_sim::ResourceId, sh_sim::installation::StockSelection)>,
    pub promote_citizen: Option<(u32, sh_sim::PromotionRequest)>,
    pub set_citizen_race: Option<(u32, CitizenRace)>,
    pub set_citizen_outfit: Option<(u32, OutfitStyle)>,
    pub set_citizen_work_orders: Option<(u32, WorkOrderFlags)>,
    pub enqueue_craft: Option<(JobId, String, CraftOrderMode)>,
    pub craft_plan: Option<(sh_sim::CraftRequest, Vec<sh_sim::PlannedCraft>)>,
    pub craft_queue_action: Option<(JobId, CraftQueueOp)>,
    pub toggle_town_alert: bool,
    pub trigger_mod_action: Option<String>,
    pub dismiss_toast: Option<usize>,
    // 统一联机权威指令队列（单人直执，联机经网络上报服务端）
    pub player_commands: Vec<PlayerCommand>,
    pub start_host_multiplayer: bool,
    pub start_host_story: bool,
    pub toggle_host_server: bool,
    pub connect_remote_server: Option<(sh_net::client::PendingConnection, String, String, u8)>,
    pub save_before_quit: bool,
    pub save_new_slot: bool,
    pub save_overwrite_slot: Option<String>,
    pub load_save_slot: Option<String>,
    pub delete_save_slot: Option<String>,
    // 模组热重载、示例模组创建、目录打开、开发者动作
    pub reload_mods: Option<sh_assets::mod_manager::ModConfig>,
    pub rescan_mods: bool,
    pub commit_build_draft: bool,
    pub start_blueprint: Option<u32>,
    pub(crate) site_edit: Option<crate::ui_build::SiteEditAction>,
    pub change_roof: Option<crate::build_editor::roof::RoofConfig>,
    pub change_wall_height: i32,
    pub hollow_stairs: Option<bool>,
    pub building_brush: Option<String>,
    //未指定工地时保存当前草图，模板名称独立于建筑名称。
    pub save_building_template: Option<(Option<u32>, String)>,
    pub delete_custom_template: Option<String>,
    pub refresh_saved_templates: bool,
    pub export_reembark: bool,
    pub recover_reembark: bool,
    pub select_reembark: bool,
    pub open_mods_folder: bool,
    pub create_sample_mod: bool,
    pub open_logs_folder: bool,
    pub open_player_log: bool,
    pub dev_actions: Vec<sh_sim::DevAction>,
}

#[allow(clippy::too_many_arguments)]
pub fn build_ui(
    ctx: &Context,
    tex: &mut UiTextures,
    assets: &AssetDatabase,
    scripts: &ModRuntime,
    settings: &mut GameSettings,
    embark: &mut EmbarkConfig,
    map_cache: &mut SettlementMapCache,
    ui_state: &mut UiState,
    stress_bench: &mut StressBenchState,
    audio: &mut AudioEngine,
    screen: ScreenState,
    shell_time: f32,
    loading_progress: f32,
    loading_stage: &str,
    loading_title: &str,
    loading_bg_seed: usize,
    world: &mut GameWorld,
    camera: &OrbitCamera,
    tool: &mut ToolMode,
    selected: Option<SelectedTarget>,
    hover_cell: Option<glam::IVec3>,
    drag_ruler: Option<crate::map_marks::DragRuler>,
    gpu_name: &str,
    fps: f32,
    stats: RenderStats,
    mods: &[ModSummary],
    save_slots: &[SaveSlotMeta],
    local_player_id: PlayerId,
    host_listening_port: Option<u16>,
    remote_status: Option<(ConnectionState, &str, u16)>,
) -> UiActions {
    let _timing = sh_assets::profile::subsystem("client.ui.interface_layout", "sh_client::ui::build_ui");
    let mut actions = UiActions::default();
    let can_save = screen == ScreenState::InGame && remote_status.is_none()
        && stress_bench.phase == crate::stress_bench::StressBenchPhase::Inactive;
    tex.set_ui_kingdom(if screen == ScreenState::InGame {
        world.kingdom
    } else {
        sh_sim::KingdomKind::Ascendancy
    });

    match screen {
        ScreenState::Title => {
            draw_title_screen(ctx, tex, assets, scripts, audio, ui_state, embark, gpu_name, mods, save_slots, shell_time, &mut actions);
            draw_title_multiplayer_modal(ctx, tex, assets, ui_state, settings, embark, remote_status.map(|r| r.0), &mut actions);
            draw_original_save_view(ctx, tex, assets, save_slots, &mut settings.autosave_enabled, false, false, ui_state, &mut actions);
            draw_settings_window(ctx, tex, assets, audio, settings, ui_state, screen, &mut actions);
            draw_mods_panel(ctx, tex, assets, scripts, ui_state, &mut actions);
            draw_dev_tools(ctx, tex, assets, world, screen, selected, remote_status.is_some(), hover_cell, fps, stats, settings, ui_state, &mut actions);
            draw_dev_log_window(ctx, tex, assets, ui_state, &mut actions);
            draw_quit_confirm(ctx, tex, assets, ui_state, screen, &mut actions, can_save);
            return actions;
        }
        ScreenState::SelectStory => {
            draw_story_screen(ctx, tex, assets, ui_state, embark, &mut actions);
            draw_settings_window(ctx, tex, assets, audio, settings, ui_state, screen, &mut actions);
            draw_quit_confirm(ctx, tex, assets, ui_state, screen, &mut actions, can_save);
            return actions;
        }
        ScreenState::SelectRoster => {
            draw_roster_screen(ctx, tex, assets, ui_state, embark, remote_status.is_some(), &mut actions);
            draw_quit_confirm(ctx, tex, assets, ui_state, screen, &mut actions, can_save);
            return actions;
        }
        ScreenState::SelectLoadout => {
            draw_loadout_screen(ctx, tex, assets, ui_state, embark, &mut actions);
            draw_quit_confirm(ctx, tex, assets, ui_state, screen, &mut actions, can_save);
            return actions;
        }
        ScreenState::SelectSettlement => {
            draw_settlement_screen(ctx, tex, assets, ui_state, embark, map_cache, shell_time, &mut actions);
            draw_quit_confirm(ctx, tex, assets, ui_state, screen, &mut actions, can_save);
            return actions;
        }
        ScreenState::Loading => {
            draw_loading_screen(
                ctx,
                tex,
                assets,
                loading_progress,
                loading_stage,
                loading_title,
                shell_time,
                loading_bg_seed,
            );
            return actions;
        }
        ScreenState::InGame => {}
    }

    if let Some(ruler) = drag_ruler {
        crate::map_marks::draw_ruler(ctx, camera, ruler);
    }
    //落营前保留选址、聊天和系统窗口，收到确认后才切入城镇命令栏。
    if *tool == ToolMode::PlaceCampBanner {
        if !ui_state.show_esc_menu && !ui_state.show_settings_panel && !ui_state.show_save_panel
            && !ui_state.show_mp_menu && !ui_state.show_mods_panel {
            if local_player_id == 0 {
                crate::ui_tutorial::landing(ctx, assets, world, &mut ui_state.placement_rot_steps, &mut actions);
            } else {
                crate::ui_multiplayer::draw_guest_landing(ctx, tex, assets, world, local_player_id, embark,
                    &mut ui_state.placement_rot_steps, &mut actions);
            }
            draw_original_chat_window(ctx, tex, assets, world, ui_state, tool, &mut actions);
            if let Some((until, reason)) = &ui_state.placement_notice && ctx.input(|i| i.time) < *until {
                crate::ui_game_skin::tool_tip(ctx, ctx.screen_rect(), lang::tr("client.ui.cannot_pitch_camp"), reason);
            }
        }
        draw_original_multiplayer_menu(ctx, tex, assets, world, ui_state, local_player_id, host_listening_port, &mut actions);
        draw_original_save_view(ctx, tex, assets, save_slots, &mut settings.autosave_enabled, true, remote_status.is_some(), ui_state, &mut actions);
        draw_esc_menu(ctx, tex, assets, ui_state, false, &mut actions);
        draw_settings_window(ctx, tex, assets, audio, settings, ui_state, screen, &mut actions);
        draw_mods_panel(ctx, tex, assets, scripts, ui_state, &mut actions);
        draw_quit_confirm(ctx, tex, assets, ui_state, screen, &mut actions, can_save);
        return actions;
    }
    //先给常驻的联机和战况信息留位，建筑工具栏从它们的下沿开始排布。
    let dev_space = crate::ui_dev_tools::toolbar_space(settings.dev_mode && !ui_state.dev_toolbar_hidden);
    let top = draw_multiplayer_hud_badges(ctx, tex, assets, world, ui_state, host_listening_port, remote_status,
        dev_space, &mut actions);
    let top = draw_status_bar(ctx, tex, assets, world, ui_state, tool, settings.show_perf_hud.then_some((fps, stats)),
        top, &mut actions);
    draw_command_bar(ctx, tex, assets, scripts, world, local_player_id, ui_state, tool, settings, stats.phase_ms, &mut actions);
    if let Some((until, message)) = ui_state.walk_error && ctx.input(|i| i.time) < until {
        crate::ui_game_skin::tool_tip(ctx, ctx.screen_rect(), lang::tr("client.walk.title"), message);
    }
    if !ui_state.designing(*tool) && !ui_state.show_esc_menu && !ui_state.show_mods_panel {
        crate::ui_mods::draw_native_panel(ctx, tex, assets, scripts, world, local_player_id, selected, ui_state, &mut actions);
    }
    let designing = ui_state.designing(*tool);
    if designing || ui_state.open_submenu.is_some()
        || selected != ui_state.bed_picker_open_for.map(SelectedTarget::Furniture) {
        ui_state.bed_picker_open_for = None;
    }
    if !designing && !ui_state.show_esc_menu && !ui_state.show_settings_panel {
        if *tool == ToolMode::Farm && !world.crops.layouts.is_empty() {
            crate::ui_farm::layout_picker(ctx, world, ui_state, &mut actions);
        }
        let mut map = ctx.screen_rect();
        if ui_state.show_furniture_panel {
            let left = ctx.available_rect().left() + crate::ui_build::PLACEMENT_WIDTH + 20.0;
            map.min.x = left.min(map.right() - 220.0).max(map.left());
        }
        let now = ctx.input(|input| input.time);
        if let Some((until, reason)) = &ui_state.placement_notice && now < *until {
            crate::ui_game_skin::tool_tip(ctx, map, lang::tr("client.ui.unable_place_items"), reason);
        } else if let Some((title, body)) = tool.tip() {
            if matches!(*tool, ToolMode::MineTunnel | ToolMode::MineCustom)
                && let Some(p) = hover_cell
                && let Some(name) = world.ore_name(world.terrain.get(p.x, p.y, p.z))
                && let Some(pointer) = ctx.pointer_hover_pos()
            {
                //贴近实际命中格显示矿种，绘制层不参与鼠标命中。
                let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, "ore_hint".into()));
                let label = painter.layout_no_wrap(lang::trf("client.ui.i_don_t_think_so", &[format_args!("{name}"), format_args!("{}", p.y)]), egui::FontId::proportional(16.0), egui::Color32::GOLD);
                let size = label.size() + egui::vec2(16.0, 8.0);
                let mut pos = pointer + egui::vec2(20.0, 20.0);
                if pos.x + size.x > map.right() { pos.x = pointer.x - size.x - 12.0; }
                if pos.y + size.y > map.bottom() { pos.y = pointer.y - size.y - 12.0; }
                painter.rect_filled(egui::Rect::from_min_size(pos, size), 3.0, egui::Color32::from_black_alpha(215));
                painter.galley(pos + egui::vec2(8.0, 4.0), label, egui::Color32::GOLD);
            }
            use crate::settings::hotkeys::{Command, Hold, MAP};
            let key = |action| settings.shown_key(MAP, Command::Held(action));
            let text = match *tool {
                ToolMode::PlaceFurniture | ToolMode::MoveFurniture(_) | ToolMode::MovePlant(_) | ToolMode::MoveCampProp(_) =>
                    format!("{}，{body}", settings.rotation_hint()),
                ToolMode::MineCustom => lang::trf("ui.commands.shift_wheel_adjusts_width_alt", &[format_args!("{}", key(Hold::MineWidth)),
                    format_args!("{}", key(Hold::MineDepth)), format_args!("{}", key(Hold::SubtractMine))]),
                ToolMode::MineTunnel => lang::trf("ui.commands.hold_ctrl_subtract_right_click", &[format_args!("{}", key(Hold::SubtractMine)),
                    format_args!("{}", key(Hold::MineDepth))]),
                ToolMode::PartyAttack => lang::trf("ui.commands.shift_click_building_clear_entire", &[format_args!("{}", key(Hold::AttackGroup))]),
                _ => body.to_owned(),
            };
            crate::ui_game_skin::tool_tip(ctx, map, title, &text);
        }
    }
    if selected != ui_state.viewed_farm.map(SelectedTarget::FarmZone) {
        ui_state.viewed_farm = None;
        ui_state.show_crop_palette_for = None;
    }
    if selected != ui_state.viewed_animal_zone {
        ui_state.viewed_animal_zone = None;
        ui_state.animal_palette = false;
        ui_state.animal_change = None;
    }
    if ui_state.storage_links.as_ref().is_some_and(|s| selected != Some(SelectedTarget::Furniture(s.anchor))
        || *tool != ToolMode::Select || designing || ui_state.open_submenu.is_some()) {
        ui_state.storage_links = None;
    }
    if let Some(target) = selected
        && !designing && ui_state.open_submenu.is_none()
    {
        draw_original_unit_frame(ctx, tex, assets, ui_state, tool, world, local_player_id, target, settings, &mut actions);
    }
    draw_crop_palette(ctx, tex, assets, ui_state, world, local_player_id, selected, &mut actions);
    let mut notices = draw_build_window(ctx, tex, assets, world, local_player_id, selected,
        settings, top, ui_state, tool, &mut actions);
    crate::ui_build_designer::confirm_action(ctx, tex, assets, world, local_player_id, ui_state, tool, &mut actions);

    draw_furniture_catalog_window(ctx, tex, assets, world, local_player_id, ui_state, tool, &mut actions, settings);
    draw_original_town_window(ctx, tex, assets, world, ui_state, local_player_id, &mut actions);
    crate::ui_hud::tonics::choose_appearance(ctx, world, local_player_id, &mut actions);
    draw_original_citizens_window(ctx, tex, assets, world, local_player_id, selected, ui_state, &mut actions);
    draw_original_workshop_window(ctx, tex, assets, world, ui_state, local_player_id, selected, settings, tool, &mut actions);
    draw_original_multiplayer_menu(ctx, tex, assets, world, ui_state, local_player_id, host_listening_port, &mut actions);
    draw_original_chat_window(ctx, tex, assets, world, ui_state, tool, &mut actions);
    draw_player_trade_window(ctx, tex, assets, world, local_player_id, ui_state, &mut actions);
    draw_original_party_editor(ctx, tex, assets, world, ui_state, tool, &mut actions);
    if ui_state.character_sheet_citizen_id.is_some()
        && let Some(SelectedTarget::Citizen(id)) = selected
        && world.citizens.iter().any(|c| c.id == id && c.owner == local_player_id)
        && ui_state.character_sheet_citizen_id != Some(id)
        && actions.select_target.is_none()
    {
        ui_state.character_sheet_citizen_id = Some(id);
    }
    draw_citizen_character_sheet(ctx, tex, assets, world, ui_state, tool, &mut actions);
    crate::ui_character_sheet::pet::draw(ctx, tex, assets, world, selected, ui_state, &mut actions);
    if settings.reduced_notifications {
        ui_state.notifications.silence_routine(world, local_player_id, &mut actions);
    }
    draw_original_bulletins_and_dialogs(ctx, tex, assets, world, ui_state, local_player_id, tool, notices.as_mut(), &mut actions);
    if !settings.reduced_notifications {
        draw_mod_toasts(ctx, tex, assets, scripts, ui_state, tool, notices.as_mut(), &mut actions);
    }
    if actions.select_reembark && !ui_state.crew_picker.open {
        ui_state.reembark_feedback = None;
        ui_state.crew_picker.begin();
    }
    let save_error = ui_state.reembark_feedback.as_ref().and_then(|r| r.as_ref().err()).map(String::as_str);
    ui_state.crew_picker.draw(ctx, tex, assets, world, local_player_id, save_error, &mut actions);
    let construction_test = matches!(stress_bench.phase, crate::stress_bench::StressBenchPhase::Construction(..));
    draw_original_save_view(ctx, tex, assets, save_slots, &mut settings.autosave_enabled, !construction_test,
        remote_status.is_some(), ui_state, &mut actions);
    draw_stress_hud(ctx, tex, assets, stress_bench, world, &mut ui_state.custom_build, &mut actions);
    draw_promotion_tree_modal(ctx, tex, assets, world, ui_state, &mut actions);
    if local_player_id == 0 && stress_bench.phase == crate::stress_bench::StressBenchPhase::Inactive {
        crate::ui_tutorial::draw(ctx, tex, assets, world, ui_state, tool, selected, &mut actions);
    }
    if ui_state.compendium.open {
        crate::ui_compendium::draw(ctx, tex, assets, world, ui_state, tool, &mut actions);
    } else {
        draw_esc_menu(ctx, tex, assets, ui_state, true, &mut actions);
    }
    draw_settings_window(ctx, tex, assets, audio, settings, ui_state, screen, &mut actions);
    draw_mods_panel(ctx, tex, assets, scripts, ui_state, &mut actions);
    draw_dev_tools(ctx, tex, assets, world, screen, selected, remote_status.is_some(), hover_cell, fps, stats, settings, ui_state, &mut actions);
    draw_dev_log_window(ctx, tex, assets, ui_state, &mut actions);
    draw_calendar_controls(ctx, tex, assets, ui_state, world, &mut actions);
    draw_quit_confirm(ctx, tex, assets, ui_state, screen, &mut actions, can_save);
    draw_stress_report_modal(ctx, tex, assets, stress_bench, gpu_name, &mut actions);

    actions
}

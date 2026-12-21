use sh_assets::i18n::{self as lang, ExpectText as _};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use glam::{IVec2, IVec3, Vec3};
use sh_assets::building_template::CompiledBlueprint;
use sh_assets::defs::{CropCatalog, CropId, ResourceCatalog, ResourceId};
use sh_assets::event_rules::Trigger;
use sh_assets::palette::{BiomeKind, Climate, Season};

use crate::build_scheduler::update_construction_phases;
use crate::building::{ConstructionPhase, ConstructionSite, PlacedFurniture};
use crate::calendar::{FIXED_TICK_DT, GameCalendar};
use crate::campaigns::{CampaignState, EnemyCamp};
use crate::combat::{
    CombatProjectile, EquippedGear, HostileUnit, citizen_max_hp,
};
use crate::crafting::WorkshopQueue;
use crate::ecology::{
    BulletinItem, LivestockAnimal, PastureZone, TownProgression, TraderVisit, WeatherKind,
    WildCritter,
};
use crate::embark::{
    CitizenGender, EmbarkConfig, GameModeKind, KingdomKind, LoadoutKind, RosterMember, TraitId,
};
use crate::reembark::ReEmbarkCrew;
use crate::entity::{
    APPEARANCE_PRESETS, AnimState, Citizen, CitizenRace, CitizenTask, OutfitStyle, PropKind,
    WorldProp,
};
use crate::farming::{FarmPlotCell, FarmPlotState, FarmZone, GrowthIndex};
use crate::jobs::{JobId, WorkOrderFlags};
use crate::mining::{MiningZone, StandaloneLadder, TrappingZone};
use crate::multiplayer::{
    ChatMessage, ConnectedPlayer, MapSignalPing, MultiplayerSettings, PlayerTradeOffer,
};
use crate::nav::{FailureCooldowns, SpatialGrid, TopologyRegions};
use crate::pathfinder::find_path;
use crate::resources::{
    DroppedItem, HarvestNode, SimEvent, StockpileFilter, StockpileSlot,
    StockpileZone, TownInventory,
};
use crate::scheduler::{interrupt_citizen_task, spawn_drops_around, step_citizens_and_jobs};
use crate::storage::TownInventoryLedger;
use crate::town::{GrowingSapling, TownState};
use crate::voxel_world::{
    FEAT_W, FEATURE_BLOCK_SIZE, FeatureCell, VanillaWorldBlueprint, VoxelMaterial,
    VoxelWorld,
};

mod vegetation;

// 开局等待 3D 落营旗帜确认前的待部署营地配置
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PendingEmbarkData {
    pub roster: Vec<RosterMember>,
    pub loadout: LoadoutKind,
    #[serde(default)]
    pub loadout_key: String,
    pub colony_scale: usize,
    pub banner_buff_idx: u8,
    pub reembark_crew: Option<ReEmbarkCrew>,
}

// 无头模拟世界根状态（持有只读共享数据注册表，支持多派系/多生态/自定义开拓名册）
pub struct GameWorld {
    pub resources: Arc<ResourceCatalog>,
    pub recipe_book: crate::crafting::RecipeBook,
    pub(crate) job_levels: crate::job_benefits::JobLevels,
    pub crops: Arc<CropCatalog>,
    pub kingdom: KingdomKind,
    pub tutorial: crate::tutorial::IntroTutorial,
    pub biome: BiomeKind,
    pub game_mode: GameModeKind,
    pub town_name: String,
    pub world_seed: u32,
    pub map_options: sh_assets::map_options::MapSettings,
    pub gold: u32,
    pub terrain: VoxelWorld,
    pub props: Vec<WorldProp>,
    pub harvest_nodes: Vec<HarvestNode>,
    pub(crate) harvest_index: crate::harvest::HarvestIndex,
    pub dropped_items: Vec<DroppedItem>,
    pub stockpile_zones: Vec<StockpileZone>,
    pub stockpile_slots: Vec<StockpileSlot>,
    pub farm_zones: Vec<FarmZone>,
    pub farm_plots: Vec<FarmPlotCell>,
    //到期顺序由田格恢复，待派农活只由房主消费。
    pub(crate) crop_growth: GrowthIndex,
    pub(crate) farm_requests: Vec<bool>,
    pub growing_saplings: Vec<GrowingSapling>,
    pub buildings: Vec<ConstructionSite>,
    pub furniture: Vec<PlacedFurniture>,
    pub(crate) mechanical: crate::mechanical::Networks,
    pub citizens: Vec<Citizen>,
    pub events: Vec<SimEvent>,
    pub mod_counters: HashMap<String, i64>,
    pub mod_state: crate::ModState,
    pub pending_mod_events: Vec<SimEvent>,
    pub calendar: GameCalendar,
    //仅供客户端显示本地城镇，服务端归属始终取命令发送人。
    pub viewer: u8,
    pub crafted_items: HashMap<String, u32>,
    //署名只追加不覆盖，居民改名、离开或去世不会改变旧物品。
    pub(crate) maker_names: Vec<crate::storage::ItemAuthor>,
    pub workshops: Vec<WorkshopQueue>,
    pub mining_zones: Vec<MiningZone>,
    pub standalone_ladders: Vec<StandaloneLadder>,
    pub trapping_zones: Vec<TrappingZone>,
    //每座客机城镇保留最后一次派出的队伍，只随房主存档保存。
    pub(crate) remote_crews: HashMap<u8, ReEmbarkCrew>,
    //联机多城镇、聊天、地图信号与玩家间交易状态
    pub towns: Vec<TownState>,
    pub(crate) journal_deck: crate::town::journal::JournalDeck,
    pub mp_settings: MultiplayerSettings,
    pub players: Vec<ConnectedPlayer>,
    //漫步和回应只在当前会话生效，读档时居民直接接着原任务工作。
    pub walkers: crate::walk::Walkers,
    pub chat_log: Vec<ChatMessage>,
    pub signal_pings: Vec<MapSignalPing>,
    pub pending_trades: Vec<PlayerTradeOffer>,
    pub voxel_diffs: HashMap<IVec3, VoxelMaterial>,
    pub pending_net_voxel_diffs: Vec<(IVec3, VoxelMaterial)>,
    pub net_broadcast_active: bool,
    // 战斗小队、怪物波次、飞行弹丸与防御箭塔
    pub hostiles: Vec<HostileUnit>,
    pub enemy_camps: Vec<EnemyCamp>,
    pub campaigns: CampaignState,
    pub projectiles: Vec<CombatProjectile>,
    pub flight_removals: crate::world_gameplay::FlightRemovals,
    pub(crate) melee_strikes: Vec<crate::melee::MeleeStrike>,
    pub(crate) enemy_memory: crate::nav::FastIdMap<crate::combat::defense::EnemyMemory>,
    //当前天气和未来三日的预报。
    pub weather: WeatherKind,
    //每个字对覆盖横向 32 个区域，分别存当前可见与历史探索。
    pub(crate) terrain_visibility: Vec<[u32; 2]>,
    pub weather_forecast: [WeatherKind; 3],
    pub weather_events: crate::weather_events::WeatherEvents,
    pub wild_critters: Vec<WildCritter>,
    pub(crate) wildlife: crate::wildlife::Wildlife,
    pub travelers: Vec<crate::traveler::Traveler>,
    pub pasture_zones: Vec<PastureZone>,
    pub livestock: Vec<LivestockAnimal>,
    pub(crate) herd_rows: crate::animal_work::HerdRows,
    pub traders: Vec<TraderVisit>,
    pub town_progression: TownProgression,
    pub bulletins: Vec<BulletinItem>,
    pub(crate) survival_sample_timer: f32,
    pub(crate) raid_timer: f32,
    pub(crate) wave_counter: u32,
    pub(crate) water_queue: VecDeque<IVec3>,
    pub(crate) water_queued: HashSet<IVec3>,
    pub(crate) water_mass: HashMap<IVec3, u8>,
    pub(crate) water_work: crate::hydrology::WaterWork,
    pub(crate) water_tick_accum: f32,
    pub(crate) water_ticks: u64,
    pub(crate) wetting: std::collections::BTreeMap<[i32; 3], u64>,
    pub(crate) terrain_patches: Vec<crate::geomancy::TerrainPatch>,
    pub(crate) installation_site_revision: Option<u64>,
    pub season: Season,
    //只在本地炮楼压测期间生效，不写入存档或联机状态。
    pub(crate) tower_test: bool,
    pub paused: bool,
    pub time_scale: f32,
    pub sim_time: f32,
    pub tick_count: u64,
    pub(crate) tick_accum: f32,
    pub(crate) dispatch_deadline: Option<Instant>,
    pub landing_norm: [f32; 2],
    pub is_camp_placed: bool,
    pub pending_embark: Option<PendingEmbarkData>,
    pub camp_center: Vec3,
    pub ledger: TownInventoryLedger,
    pub equipment_dirty: bool,
    pub(crate) gear_requests: crate::equipment::Requests,
    pub topology: TopologyRegions,
    pub spatial: SpatialGrid,
    pub cooldowns: FailureCooldowns,
    pub(crate) failed_scratch: Vec<bool>,
    pub rev_world_state: u64,
    pub(crate) stockpile_lookup: crate::pathfinder::FastMap<IVec3, usize>,
    pub(crate) farm_lookup: crate::pathfinder::FastMap<IVec3, u32>,
    pub dispatch_cursor: usize,
    //每座城只保留一份等待重新派工的职业集合，由下一轮派工取走。
    pub(crate) job_requests: Vec<crate::jobs::JobSet>,
    //本轮额外通知的闲工人数。实际工作与预约仍由采集点、矿区和货物保存。
    pub(crate) labor_requests: Vec<crate::scheduler::LaborRequests>,
    pub(crate) next_entity_id: u32,
    pub(crate) next_order_id: u32,
    pub(crate) rng_state: u32,
}

impl GameWorld {
    //客机用房主的岩层规则重建地形，居民与营地从快照恢复。
    pub fn new_empty_for_load(
        cfg: &EmbarkConfig,
        resources: Arc<ResourceCatalog>,
        crops: Arc<CropCatalog>,
        domain: &crate::WorldDomainSnapshot,
    ) -> Result<Self, String> {
        let mut bp = VanillaWorldBlueprint::generate(cfg, &resources)?;
        bp.rock_layers = domain.rock_layers.ok_or_else(|| lang::tr("sim.voxel_world.missing_rock_layers").to_owned())?;
        let ores = bp.plan_ores(cfg, &resources);
        Ok(Self::new_from_blueprint(cfg, resources, crops, &bp, ores).0)
    }

    //读档和开局都复用蓝图重建地形，只有新局需要按标记生成地标实体。
    pub(crate) fn new_from_blueprint(
        cfg: &EmbarkConfig,
        resources: Arc<ResourceCatalog>,
        crops: Arc<CropCatalog>,
        bp: &VanillaWorldBlueprint,
        ores: Vec<Option<crate::voxel_world::ore::Deposit>>,
    ) -> (Self, crate::voxel_world::scenery::Scenery) {
        let chunks = bp.width() / crate::CHUNK_SIZE;
        let vertical = (bp.profile.peak() as usize + 33).div_ceil(crate::CHUNK_SIZE);
        let offset = crate::embark::landing_offset(cfg.landing_norm, bp.width(), bp.rows);
        let mut terrain = VoxelWorld::generate_from_blueprint(chunks, vertical, chunks, bp, offset);
        let data = resources.vanilla.as_ref().expect_text("sim.world.production_mineral_deposits_landmarks_requires");
        terrain.deposits = ores;
        //洞内只布设矿脉和洞穴生态，避免露天村落、地表森林覆盖地下河。
        let scenery = if bp.is_cavern() { Default::default() } else { terrain.place_scenery(offset, bp, &data.landmarks) };
        (Self::with_terrain(cfg, resources, crops, terrain), scenery)
    }

    //菜单只持有界面需要的小地形，新局选址后再生成完整地图。
    pub fn menu_world(cfg: &EmbarkConfig, resources: Arc<ResourceCatalog>, crops: Arc<CropCatalog>) -> Self {
        Self::with_terrain(cfg, resources, crops, VoxelWorld::generate_superflat(2, 1, 2))
    }

    //初始化与地形尺寸无关的城镇状态。
    pub(crate) fn with_terrain(cfg: &EmbarkConfig, resources: Arc<ResourceCatalog>, crops: Arc<CropCatalog>, terrain: VoxelWorld) -> Self {
        let cx = terrain.size_x() / 2;
        let cz = terrain.size_z() / 2;
        let camp_y = terrain.surface_y(cx, cz).unwrap_or(13) + 1;
        let camp_center = Vec3::new(cx as f32 + 0.5, camp_y as f32, cz as f32 + 0.5);

        let resolved_town = if cfg.town_name.trim().is_empty() {
            lang::tr("sim.world.morning_fireplace").to_string()
        } else {
            cfg.town_name.clone()
        };
        let starting_gold = resources
            .vanilla
            .as_ref()
            .and_then(|v| {
                let packs = v.loadouts(cfg.kingdom as u8, cfg.kingdom_profile);
                packs
                    .iter()
                    .find(|p| p.key == cfg.loadout_key)
                    .or_else(|| packs.iter().find(|p| p.key == cfg.loadout.key()))
                    .or_else(|| packs.first())
            })
            .map(|pack| pack.starting_gold())
            .unwrap_or_else(|| cfg.loadout.starting_gold());

        let mut host_player = ConnectedPlayer::host_default(
            resolved_town.clone(),
            cfg.kingdom,
            camp_center.to_array(),
            starting_gold,
        );

        host_player.kingdom_profile = cfg.kingdom_profile;
        let rng_state = cfg.world_seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let mut towns = vec![TownState::new(0)];
        towns[0].init_kingdom_crops(&resources, cfg.kingdom, cfg.kingdom_profile);

        let mut world = Self {
            recipe_book: crate::crafting::RecipeBook::compile(&resources),
            job_levels: crate::job_benefits::JobLevels::compile(&resources, &crops),
            resources: resources.clone(),
            crops,
            kingdom: cfg.kingdom,
            tutorial: if cfg.kingdom_profile.is_some() { crate::tutorial::IntroTutorial::Inactive }
                else { crate::tutorial::IntroTutorial::new(cfg.kingdom) },
            biome: cfg.biome,
            game_mode: cfg.game_mode,
            town_name: resolved_town,
            world_seed: cfg.world_seed,
            map_options: cfg.map_options.clone(),
            gold: starting_gold,
            terrain,
            props: Vec::new(),
            harvest_nodes: Vec::new(),
            harvest_index: Default::default(),
            dropped_items: Vec::new(),
            stockpile_zones: Vec::new(),
            stockpile_slots: Vec::new(),
            farm_zones: Vec::new(),
            farm_plots: Vec::new(),
            crop_growth: GrowthIndex::default(),
            farm_requests: vec![false],
            growing_saplings: Vec::new(),
            buildings: Vec::new(),
            furniture: Vec::new(),
            mechanical: Default::default(),
            citizens: Vec::new(),
            events: Vec::new(),
            mod_counters: HashMap::new(),
            mod_state: Default::default(),
            pending_mod_events: Vec::new(),
            calendar: resources.vanilla.as_ref().map_or_else(
                || GameCalendar::new_for_biome(cfg.biome, cfg.starting_season),
                |v| GameCalendar::starting_on(v.ecology.biome(cfg.biome).season_config(cfg.starting_season).start_day)),
            viewer: 0,
            crafted_items: HashMap::new(),
            maker_names: Vec::new(),
            workshops: vec![WorkshopQueue::default(); JobId::count(&resources)],
            mining_zones: Vec::new(),
            standalone_ladders: Vec::new(),
            trapping_zones: Vec::new(),
            towns,
            remote_crews: HashMap::new(),
            journal_deck: Default::default(),
            mp_settings: MultiplayerSettings::default(),
            players: vec![host_player],
            walkers: Default::default(),
            chat_log: Vec::new(),
            signal_pings: Vec::new(),
            pending_trades: Vec::new(),
            voxel_diffs: HashMap::new(),
            pending_net_voxel_diffs: Vec::new(),
            net_broadcast_active: false,
            hostiles: Vec::new(),
            enemy_camps: Vec::new(),
            campaigns: CampaignState::default(),
            projectiles: Vec::new(),
            flight_removals: Default::default(),
            melee_strikes: Vec::new(),
            enemy_memory: Default::default(),
            weather: WeatherKind::Sunny,
            terrain_visibility: Vec::new(),
            weather_forecast: [WeatherKind::Sunny; 3],
            weather_events: Default::default(),
            wild_critters: Vec::new(),
            wildlife: Default::default(),
            travelers: Vec::new(),
            pasture_zones: Vec::new(),
            livestock: Vec::new(),
            herd_rows: Default::default(),
            traders: Vec::new(),
            town_progression: TownProgression::default(),
            bulletins: Vec::new(),
            survival_sample_timer: 0.0,
            raid_timer: 0.0,
            wave_counter: 0,
            water_queue: VecDeque::new(),
            water_queued: HashSet::new(),
            water_mass: HashMap::new(),
            water_work: Default::default(),
            water_tick_accum: 0.0,
            water_ticks: 0,
            wetting: Default::default(),
            terrain_patches: Vec::new(),
            installation_site_revision: None,
            season: cfg.starting_season,
            tower_test: false,
            paused: false,
            time_scale: 1.0,
            sim_time: 0.0,
            tick_count: 0,
            tick_accum: 0.0,
            dispatch_deadline: None,
            landing_norm: cfg.landing_norm,
            is_camp_placed: false,
            pending_embark: None,
            camp_center,
            ledger: TownInventoryLedger::default(),
            equipment_dirty: true,
            gear_requests: Default::default(),
            topology: TopologyRegions::default(),
            spatial: SpatialGrid::default(),
            cooldowns: FailureCooldowns::default(),
            failed_scratch: Vec::new(),
            rev_world_state: 1,
            stockpile_lookup: Default::default(),
            farm_lookup: Default::default(),
            dispatch_cursor: 0,
            job_requests: vec![Default::default()],
            labor_requests: vec![Default::default()],
            next_entity_id: 1,
            next_order_id: 1,
            rng_state,
        };
        let starts = world.season_starts();
        for day in 1..=3 {
            let (kind, variant) = world.forecast_for_day(day, starts);
            world.weather_forecast[day as usize - 1] = kind;
            world.weather_events.variants[day as usize] = variant;
        }
        world
    }

    //抽取预报日所在季节的天气，跨年由日历处理。
    fn forecast_for_day(&mut self, offset: u32, starts: [u32; 4]) -> (WeatherKind, u8) {
        let day = (self.calendar.day_in_year + offset) % crate::calendar::DAYS_PER_YEAR;
        let season = crate::calendar::season_for_day_in_year(day, starts);
        let roll = self.next_rand_u32();
        let ecology = &self.resources.vanilla.as_ref().expect_text("sim.world.production_forecasts_requires_eco_catalogue").ecology;
        let config = ecology.biome(self.biome).season_config(season);
        config.forecast.choose_variant(roll, day - config.start_day)
    }

    //开局预报和每日换季使用同一份群系日历。
    pub(crate) fn season_starts(&self) -> [u32; 4] {
        self
            .resources
            .vanilla
            .as_ref()
            .map(|v| {
                let s = &v.ecology.biome(self.biome).seasons;
                [s[0].start_day, s[1].start_day, s[2].start_day, s[3].start_day]
            })
            .unwrap_or(match self.biome.climate {
                Climate::Temperate => [0, 21, 42, 63],
                Climate::Desert => [0, 14, 42, 70],
                Climate::Arctic => [0, 7, 28, 35],
            })
    }

    //生成落地区地形，等待玩家放置营地旗帜。
    pub fn new_from_embark(
        cfg: &EmbarkConfig,
        resources: Arc<ResourceCatalog>,
        crops: Arc<CropCatalog>,
        on_progress: impl Fn(f32, &'static str),
    ) -> Result<Self, String> {
        on_progress(0.08, lang::tr("sim.world.s_producing_hulls_water_systems"));
        let bp = VanillaWorldBlueprint::generate(cfg, &resources)?;
        let ores = bp.plan_ores(cfg, &resources);
        let (mut world, scenery) = Self::new_from_blueprint(cfg, resources, crops, &bp, ores);
        world.start_scenery(scenery);
        world.is_camp_placed = false;
        world.paused = true;
        world.players[0].is_camp_placed = false;
        //扩展派系的扩编居民也从同一名册生成，保留末尾老兵的顺序。
        let mut roster = cfg.roster.clone();
        if cfg.kingdom_profile.is_some() && cfg.colony_scale > roster.len() {
            let mut party = cfg.clone();
            let veterans = cfg.reembark_crew.as_ref().map_or(0, |crew| crew.citizens.len());
            let at = roster.len() - veterans;
            let count = cfg.colony_scale - roster.len();
            roster.splice(at..at, (0..count).map(|_| party.roll_member_for_gender_vanilla(
                JobId::Worker.label(), None, world.resources.vanilla.as_deref())));
        }
        world.pending_embark = Some(PendingEmbarkData {
            roster,
            loadout: cfg.loadout,
            loadout_key: cfg.loadout_key.clone(),
            colony_scale: cfg.colony_scale,
            banner_buff_idx: cfg.banner_buff_idx,
            reembark_crew: cfg.reembark_crew.clone(),
        });
        on_progress(0.55, lang::tr("sim.world.they_re_generating_wood_berries"));
        world.populate_natural_resources(&bp, crate::embark::landing_offset(cfg.landing_norm, bp.width(), bp.rows));
        if !world.terrain.is_dry_ground(world.terrain.size_x() / 2, world.terrain.size_z() / 2) {
            let cell = world.initial_camp_cell()?;
            world.camp_center = cell.as_vec3() + Vec3::new(0.5, 0.0, 0.5);
            world.players[0].camp_center = world.camp_center.to_array();
        }

        on_progress(0.90, lang::tr("sim.world.accessible_area_valley_being_built"));
        world.topology.ensure_fresh(&mut world.terrain);
        on_progress(1.0, lang::tr("sim.world.valley_ready_click_ground_select"));
        Ok(world)
    }

    pub fn alloc_entity_id(&mut self) -> u32 {
        let id = self.next_entity_id;
        self.next_entity_id += 1;
        id
    }

    //世界事件和战斗选招共用存档中的随机序列。
    pub fn next_rand_u32(&mut self) -> u32 {
        Self::draw_u32(&mut self.rng_state)
    }

    //遍历怪物时只借用随机状态，不占用世界的其他字段。
    pub(crate) fn draw_u32(state: &mut u32) -> u32 {
        *state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        *state
    }

    pub fn next_rand_f32(&mut self) -> f32 {
        (self.next_rand_u32() >> 8) as f32 / ((1u32 << 24) as f32)
    }

    //季节表在载入时按实际群系编译。一天抽取一次，不在模拟中解析天气名称。
    pub fn roll_weather_for_biome(&mut self, season: Season) -> WeatherKind {
        let roll = self.next_rand_u32();
        let ecology = &self.resources.vanilla.as_ref().expect_text("sim.world.production_forecasts_requires_eco_catalogue").ecology;
        ecology.biome(self.biome).season_config(season).forecast.choose(roll)
    }

    //使用王国基础属性和可分配点数生成居民属性。
    pub fn roll_kingdom_attributes(&mut self, kingdom: KingdomKind) -> (u8, u8, u8) {
        let dist = crate::embark::distribution(kingdom, self.resources.vanilla.as_deref());
        crate::embark::roll_attributes(dist, || self.next_rand_u32())
    }

    //按当前王国姓名池生成居民姓名
    pub fn roll_kingdom_citizen_name(&mut self, kingdom: KingdomKind, gender: CitizenGender) -> String {
        let kidx = KingdomKind::ALL.iter().position(|k| *k == kingdom).unwrap_or(0);
        let r = self.next_rand_u32() as usize;
        if let Some(vanilla) = self.resources.vanilla.as_ref() {
            let k = &vanilla.ecology.kingdoms[kidx];
            let pool = match gender {
                CitizenGender::Male => &k.male_names,
                CitizenGender::Female => &k.female_names,
            };
            if !pool.is_empty() {
                return pool[r % pool.len()].clone();
            }
        }
        const FALLBACK: [&str; 10] = ["sim.world.morning", "sim.world.zephyr", "sim.world.anvil", "sim.world.mak_ho", "sim.world.white_feather", "sim.world.oaks", "sim.world.starfire", "sim.world.forest_creek", "sim.world.amber", "sim.world.frost_leaves"];
        lang::tr(FALLBACK[r % FALLBACK.len()]).to_string()
    }
}

impl GameWorld {

    //选址提示和落营结算共用同一次地形判断，绕旗帜旋转整套搜索偏移。
    pub fn camp_hearth_cell(&self, cell: IVec3, turns: u8) -> Result<IVec3, &'static str> {
        if turns > 3 { return Err(lang::tr("sim.world.direction_valid")); }
        let rotation = sh_assets::building_template::GridTransform::new(i32::from(turns), cell);
        let (cx, cz) = (cell.x, cell.z);
        if cx < 12 || cz < 12 || cx >= self.terrain.size_x() - 12 || cz >= self.terrain.size_z() - 12 {
            return Err(lang::tr("sim.world.s_too_close_edge_map"));
        }
        if self.terrain.surface_y(cx, cz).map(|y| y + 1) != Some(cell.y) || !self.terrain.is_dry_ground(cx, cz) {
            return Err(lang::tr("sim.world.please_place_battalion_flag_dry"));
        }
        if !self.terrain.is_walkable(cx, cell.y, cz) || self.is_plot_blocked_by_obstacle(cell) {
            return Err(lang::tr("sim.world.camp_flag_position_blocked_please"));
        }
        let mut problem = lang::tr("sim.world.s_x3_level_fire_nearby");
        for radius in 0..=8i32 {
            for dz in -radius..=radius {
                for dx in -radius..=radius {
                    if dx.abs().max(dz.abs()) != radius { continue; }
                    let IVec3 { x, z, .. } = rotation.point(IVec3::new(dx, 0, 5 + dz));
                    if (x - cx).abs().max((z - cz).abs()) < 2 || x < 2 || z < 2
                        || x >= self.terrain.size_x() - 2 || z >= self.terrain.size_z() - 2 { continue; }
                    let Some(y) = self.terrain.surface_y(x, z) else { continue };
                    let hearth = IVec3::new(x, y + 1, z);
                    //炉火会占用九格，任一格悬空、积水或压住采集物都要换位置。
                    if !(z - 1..=z + 1).all(|pz| (x - 1..=x + 1).all(|px| {
                        self.terrain.surface_y(px, pz) == Some(y) && self.terrain.is_dry_ground(px, pz)
                            && self.terrain.is_walkable(px, y + 1, pz)
                            && !self.is_plot_blocked_by_obstacle(IVec3::new(px, y + 1, pz))
                    })) { continue; }
                    if self.props.iter().any(|p| {
                        let offset = (p.pos.floor().as_ivec3() - hearth).abs();
                        offset.x.max(offset.z) <= if p.kind == PropKind::Firepit { 2 } else { 1 }
                    }) { continue; }
                    if self.has_camp_entry(cell, hearth) { return Ok(hearth); }
                    problem = lang::tr("sim.world.open_areas_near_flag_where");
                }
            }
        }
        Err(problem)
    }

    //为每位玩家创建独立的旗帜和炉火，晋升时按所有者替换。
    pub(crate) fn populate_camp_props(&mut self, owner: u8, banner: IVec3, hearth: IVec3, turns: u8) {
        for (kind, cell) in [(PropKind::CampStandard, banner), (PropKind::Firepit, hearth)] {
            let id = self.alloc_entity_id();
            let (min, end) = kind.bounds(cell);
            self.terrain.add_collision_box(min, end);
            self.props.push(WorldProp {
                id, owner, kind, hearth_uri: None,
                fire: if kind == PropKind::Firepit {
                    crate::firepit::FireState::from_entity(&self.resources, "stonehearth:decoration:firepit")
                } else { crate::firepit::FireState::None },
                pos: cell.as_vec3() + Vec3::new(0.5, 0.0, 0.5),
                yaw: WorldProp::yaw_for(turns),
                scale: WorldProp::INITIAL_SCALE,
            });
        }
    }

    //落地区只遍历相交的特征格，植被和岩石沿用蓝图选定的实体与密度。
    fn populate_natural_resources(&mut self, bp: &VanillaWorldBlueprint, landing_offset: IVec2) {
        let sx = self.terrain.size_x();
        let sz = self.terrain.size_z();
        let data = self.resources.vanilla.clone().expect_text("sim.world.spreading_vegetation_requires_ecological_catalog");
        let vegetation = &data.vegetation[bp.biome.slot as usize];
        let step = FEATURE_BLOCK_SIZE as i32;
        let fx_min = landing_offset.x.div_euclid(step).clamp(0, FEAT_W as i32 - 1) as usize;
        let fx_max = (landing_offset.x + sx - 1).div_euclid(step).clamp(0, FEAT_W as i32 - 1) as usize;
        let fz_min = landing_offset.y.div_euclid(step).clamp(0, bp.rows as i32 - 1) as usize;
        let fz_max = (landing_offset.y + sz - 1).div_euclid(step).clamp(0, bp.rows as i32 - 1) as usize;

        for fz in fz_min..=fz_max {
            for fx in fx_min..=fx_max {
                let feat = bp.feature_map[fx + fz * FEAT_W];
                let base_x = fx as i32 * step - landing_offset.x;
                let base_z = fz as i32 * step - landing_offset.y;

                match feat {
                    FeatureCell::Tree(_, Some(id)) | FeatureCell::Plant(Some(id)) | FeatureCell::Boulder(id) => {
                        let site = &vegetation.sites[usize::from(id)];
                        let plant = &data.landmarks.flora[usize::from(site.species)];
                        self.place_vegetation(bp, site, plant, base_x, base_z);
                    }
                    _ => {}
                }
            }
        }
    }

    //按本城名册依次落位，方向与旗帜一致。
    pub(crate) fn spawn_member_at(&mut self, owner: u8, cell: IVec3, member: &RosterMember) {
        let baseline = self.happiness_baseline();
        let id = self.alloc_entity_id();
        let yaw = std::f32::consts::PI;
        let anim_time = self.next_rand_f32() * 4.0;
        let idle_timer = 0.2 + self.next_rand_f32() * 1.5;
        let outfit_style = if member.outfit_style == OutfitStyle::JobDefault {
            Self::default_kingdom_outfit(self.player_kingdom(owner))
        } else {
            member.outfit_style
        };
        let mut hist = vec![0u8; self.workshops.len()];
        hist[JobId::Worker.index()] = 1;
        let attributes = self.roll_attributes();
        let [mind, body, spirit] = member.initial_attributes(&self.resources);
        let max_hp = citizen_max_hp(body, &hist, attributes, 0.0) * Citizen::appetite(&member.extra_traits);
        self.add_pioneer(Citizen {
            id,
            owner,
            name: member.name.clone(),
            role: JobId::Worker.label().to_string(),
            race: member.race,
            outfit_style,
            job: JobId::Worker,
            job_level: 1,
            job_xp: 0.0,
            attributes,
            protection_ticks: vec![0; hist.len()],
            job_levels_history: hist,
            allowed_jobs: None,
            work_orders: WorkOrderFlags::default(),
            working_for: None,
            saved_work_orders: Default::default(),
            avoid_taming: false,
            avoid_training: false,
            promotion_order: None,
            gender: member.gender,
            mind, body, spirit,
            trait_effects: crate::entity::TraitEffects::collect(&self.resources, &member.traits, &member.extra_traits),
            traits: member.traits.clone(),
            work_speed: 1.0,
            appearance_id: member.appearance_id(),
            golem: None,
            home_cell: cell,
            pos: cell.as_vec3() + Vec3::new(0.5, 0.0, 0.5),
            yaw,
            anim_state: AnimState::Idle,
            anim_time,
            prev_anim_state: AnimState::Idle,
            prev_anim_time: anim_time,
            anim_blend: 1.0,
            path: Default::default(),
            move_speed: crate::embark::RosterMember::move_speed_for_body(body),
            idle_timer,
            path_fail_streak: 0,
            idle_rounds: 0,
            carrying: None,
            carrying_quality: Default::default(),
            carrying_maker: None,
            carrying_component: None,
            carrying_food: Default::default(),
            carrying_voxels: 0,
            fertilizer_bags: Vec::new(),
            carrying_reserve: None,
            backpack: Vec::new(),
            craft_pack: Vec::new(),
            haul_stops: Vec::new(),
            held_tool: None,
            task: CitizenTask::Idle,
            party: None,
            hp: max_hp,
            max_hp,
            guts_ticks: 0,
            guts: self.resources.max_guts(),
            rescue_reserved_by: None,
            rescue_requested: false,
            recuperating_on_ground: false,
            gear: EquippedGear::default(),
            attack_cd: 0.0,
            cleric: Default::default(),
            food_energy: self.resources.meal_rules().initial,
            sleepiness: self.resources.sleep_rules().initial_sleepiness(id),
            happiness: baseline,
            morale_target: baseline,
            journal: Default::default(),
            environment: Default::default(),
            teleport_day: None,
            thoughts: Vec::new(),
            bubble: None,
            extra_traits: member.extra_traits.clone(),
            social_satisfaction: self.resources.social_rules().human.initial(id),
            prayer_need: 0,
            social_timer: 0.0,
            prayer_timer: 1.0,
            preferences: crate::survival::ItemPreferences::generate(&self.resources, self.world_seed ^ id.wrapping_mul(2654435761)),
            last_appeal_pos: [0.0; 3],
            last_appeal_score: 0.0,
            conversation: None,
            buffs: Default::default(),
            melee: Default::default(),
            attack_recovery: 0.0,
            courage_pulse: None,
            tonic_cd_hours: 0.0,
        });
    }

    //扩编队员使用名册和老兵落位后剩余的站位。
    pub(crate) fn spawn_extra_colonists(&mut self, cells: &[IVec3]) {
        let baseline = self.happiness_baseline();
        const FIRST_NAMES: [&str; 16] = [
            "sim.world.aaron", "sim.world.bran", "sim.world.cedric", "sim.world.doreen", "sim.world.eric", "sim.world.finn", "sim.world.gareth", "sim.world.harold",
            "sim.world.ivan", "sim.world.jonah", "sim.world.kyle", "sim.world.leon", "sim.world.marcus", "sim.world.noah", "sim.world.oliver", "sim.world.roland",
        ];

        for (spawned, &home_cell) in cells.iter().enumerate() {
            let id = self.alloc_entity_id();
            let name = format!("{} {}", lang::tr(FIRST_NAMES[spawned % FIRST_NAMES.len()]), spawned + 1);
            let gender = if (spawned & 1) == 0 {
                CitizenGender::Male
            } else {
                CitizenGender::Female
            };
            let appearance_id = match gender {
                CitizenGender::Male => spawned % 8,
                CitizenGender::Female => 8 + (spawned % 8),
            };
            let (mind, body, spirit) = self.roll_kingdom_attributes(self.kingdom);
            let tr = TraitId::ALL[(self.next_rand_u32() as usize) % TraitId::ALL.len()];
            let yaw = std::f32::consts::PI;
            let speed = 3.2 + (body as f32 - 3.0) * 0.14;
            let work_speed = 1.0;
            let anim_time = self.next_rand_f32() * 4.0;
            let idle_timer = 0.2 + self.next_rand_f32() * 4.0;
            let race = match spawned % 10 {
                7 => CitizenRace::Rabbit,
                8 => CitizenRace::Orc,
                9 => CitizenRace::Goblin,
                _ => CitizenRace::Human,
            };
            let job = JobId::Worker;
            let outfit_style = if job == JobId::Worker {
                match spawned % 5 {
                    0 => Self::default_kingdom_outfit(self.kingdom),
                    1 => OutfitStyle::Fine,
                    2 => OutfitStyle::Winter,
                    _ => OutfitStyle::JobDefault,
                }
            } else {
                OutfitStyle::JobDefault
            };
            let mut hist = vec![0u8; self.workshops.len()];
            hist[JobId::Worker.index()] = 1;
            hist[job.index()] = 1;

            let attributes = self.roll_attributes();
            let max_hp = citizen_max_hp(body, &hist, attributes, self.benefits_at(0, job, hist[job.index()]).battle.stamina);
            self.add_pioneer(Citizen {
                id,
                owner: 0,
                name,
                role: job.label().to_string(),
                race,
                outfit_style,
                job,
                job_level: 1,
                job_xp: 0.0,
                attributes,
                protection_ticks: vec![0; hist.len()],
                job_levels_history: hist,
                allowed_jobs: None,
                work_orders: WorkOrderFlags::default(),
                working_for: None,
                saved_work_orders: Default::default(),
                avoid_taming: false,
                avoid_training: false,
                promotion_order: None,
                gender,
                mind,
                body,
                spirit,
                trait_effects: crate::entity::TraitEffects::collect(&self.resources, &[tr], &[]),
                traits: vec![tr],
                work_speed,
                appearance_id,
                golem: None,
                home_cell,
                pos: home_cell.as_vec3() + Vec3::new(0.5, 0.0, 0.5),
                yaw,
                anim_state: AnimState::Idle,
                anim_time,
                prev_anim_state: AnimState::Idle,
                prev_anim_time: anim_time,
                anim_blend: 1.0,
                path: Default::default(),
                move_speed: speed,
                idle_timer,
                path_fail_streak: 0,
                idle_rounds: 0,
                carrying: None,
                carrying_quality: Default::default(),
                carrying_maker: None,
                carrying_component: None,
                carrying_food: Default::default(),
                carrying_voxels: 0,
                fertilizer_bags: Vec::new(),
                carrying_reserve: None,
                backpack: Vec::new(),
                craft_pack: Vec::new(),
                haul_stops: Vec::new(),
                held_tool: None,
                task: CitizenTask::Idle,
                party: if job.is_combat() { Some(0) } else { None },
                hp: max_hp,
                max_hp,
                guts_ticks: 0,
                guts: self.resources.max_guts(),
                rescue_reserved_by: None,
                rescue_requested: false,
                recuperating_on_ground: false,
                gear: EquippedGear::default(),
                attack_cd: 0.0,
                cleric: Default::default(),
                food_energy: self.resources.meal_rules().initial,
                sleepiness: self.resources.sleep_rules().initial_sleepiness(id),
                happiness: baseline,
                morale_target: baseline,
                journal: Default::default(),
                environment: Default::default(),
                teleport_day: None,
                thoughts: Vec::new(),
                bubble: None,
                extra_traits: Vec::new(),
                social_satisfaction: self.resources.social_rules().human.initial(id),
                prayer_need: 0,
                social_timer: 0.0,
                prayer_timer: 1.0,
                preferences: crate::survival::ItemPreferences::generate(&self.resources, self.world_seed ^ id.wrapping_mul(2654435761)),
                last_appeal_pos: [0.0; 3],
                last_appeal_score: 0.0,
                conversation: None,
                buffs: Default::default(),
                melee: Default::default(),
                attack_recovery: 0.0,
                courage_pulse: None,
                tonic_cd_hours: 0.0,
            });
        }
    }

    //给指定的可用采集点派发任务。
    pub fn request_harvest_node(&mut self, owner: u8, node_id: u32) -> bool {
        let Some(i) = self.harvest_index.ids.get(node_id) else { return false; };
        let node = &mut self.harvest_nodes[i];
        if !node.can_harvest(&self.resources) || node.harvest_owner.is_some() { return false; }
        self.harvest_index.set_marked(node, Some(owner));
        self.labor_requests[owner as usize].harvest += 1;
        true
    }

    //撤销指定采集点的标记和预约。
    pub fn cancel_harvest_node(&mut self, owner: u8, node_id: u32) -> bool {
        let Some(i) = self.harvest_index.ids.get(node_id) else { return false; };
        let node = &mut self.harvest_nodes[i];
        if node.harvest_owner != Some(owner) { return false; }
        if node.clear_permanently { self.installation_site_revision = None; }
        let target = node.transplant_target();
        let kind = node.kind;
        self.harvest_index.set_marked(node, None);
        if self.is_foraging_spot(kind) { self.finish_harvest_removals(&[node_id].into()); }
        if let Some(id) = target { self.remove_furniture(id); }
        true
    }

    //框选采集标记可收获的植株、矿石和本城已部署的资源堆。
    pub fn mark_harvest_rect(&mut self, owner: u8, a: IVec2, b: IVec2) -> usize {
        let min_x = a.x.min(b.x);
        let max_x = a.x.max(b.x);
        let min_z = a.y.min(b.y);
        let max_z = a.y.max(b.y);
        let mut marked = 0usize;
        for node in &mut self.harvest_nodes {
            if node.can_harvest(&self.resources)
                && node.harvest_owner.is_none()
                && node.cell.x >= min_x
                && node.cell.x <= max_x
                && node.cell.z >= min_z
                && node.cell.z <= max_z
            {
                self.harvest_index.set_marked(node, Some(owner));
                marked += 1;
            }
        }
        self.labor_requests[owner as usize].harvest += marked;
        marked + self.order_piles_in_rect(Some(owner), a, b, true)
    }

    //按客户端提交的可见节点标记采集，避免框选把悬崖另一侧的资源一起选中。
    pub fn mark_harvest_nodes(&mut self, owner: u8, node_ids: &[u32]) -> usize {
        let mut seen = std::collections::HashSet::new();
        let mut marked = 0usize;
        for &id in node_ids {
            if !seen.insert(id) { continue; }
            let Some(i) = self.harvest_index.ids.get(id) else { continue };
            let node = &mut self.harvest_nodes[i];
            if node.can_harvest(&self.resources) && node.harvest_owner.is_none() {
                self.harvest_index.set_marked(node, Some(owner));
                marked += 1;
            }
        }
        self.labor_requests[owner as usize].harvest += marked;
        marked
    }

    //只标记客户端确认可见的采集点，同时保留同框资源堆的整堆开封。
    pub fn mark_harvest_selection(&mut self, owner: u8, a: IVec2, b: IVec2, node_ids: &[u32]) -> usize {
        let marked = self.mark_harvest_nodes(owner, node_ids);
        marked + self.order_piles_in_rect(Some(owner), a, b, true)
    }

    // 框选取消采集指令
    pub fn cancel_orders_rect(&mut self, owner: Option<u8>, a: IVec2, b: IVec2) -> usize {
        let min_x = a.x.min(b.x);
        let max_x = a.x.max(b.x);
        let min_z = a.y.min(b.y);
        let max_z = a.y.max(b.y);
        let orders: Vec<_> = self.marked_harvest_nodes().filter_map(|node| {
            let town = node.harvest_owner?;
            (owner.is_none_or(|id| id == town) && (min_x..=max_x).contains(&node.cell.x)
                && (min_z..=max_z).contains(&node.cell.z)).then_some((town, node.id))
        }).collect();
        for &(town, id) in &orders { self.cancel_harvest_node(town, id); }
        orders.len() + self.order_piles_in_rect(owner, a, b, false)
    }

    //地面分区按地表楼层互斥，地下和楼上的仓位不占用这块地。
    pub(crate) fn surface_stockpile_at(&self, x: i32, z: i32) -> bool {
        !self.stockpile_lookup.is_empty() && self.terrain.surface_y(x, z)
            .is_some_and(|y| self.stockpile_lookup.contains_key(&IVec3::new(x, y + 1, z)))
    }

    //按收货规则释放已入库物资，以及正在前往本仓库的失效预约。
    pub fn update_stockpile_filter(&mut self, zone_id: u32, filter: StockpileFilter) {
        let Some(zone) = self.stockpile_zones.iter_mut().find(|z| z.id == zone_id) else { return };
        let owner = zone.owner;
        let previous = std::mem::replace(&mut zone.filter, filter);
        if previous == filter { return; }
        if filter.mask & !previous.mask != 0 { self.stockpile_opened(owner, filter); }
        else { self.request_hauling(owner); }
        self.spatial.cargo.take();
        for item in &mut self.dropped_items {
            if filter.accepts(item.kind, &self.resources) {
                continue;
            }
            if let Some(idx) = item.stored_slot
                && self.stockpile_slots[idx].zone_id == zone_id
            {
                self.stockpile_slots[idx].occupied_by = None;
                item.harvest_owner = Some(owner);
                item.haul_retry_at = 0.0;
                item.stored_slot = None;
            }
        }
        for i in 0..self.citizens.len() {
            let citizen = &mut self.citizens[i];
            if let Some(&mut idx) = citizen.task.haul_slot_mut()
                && !crate::hauling::is_container_slot(idx)
                && self.stockpile_slots[idx].zone_id == zone_id
            {
                if let CitizenTask::CraftDelivery(dest) = citizen.task {
                    dest.recheck(self, i);
                } else {
                    crate::hauling::recheck(self, i, idx);
                }
            }
        }
        self.restock_ground_in_zone(zone_id);
        self.ledger.mark_dirty();
        self.rev_world_state = self.rev_world_state.wrapping_add(1);
    }

    //箱柜和堆场被移除时，工匠重选货源或目的地。普通搬运还需解除沿途的取货预约。
    fn storage_removed(&mut self, i: usize) {
        match self.citizens[i].task {
            CitizenTask::CraftDelivery(dest) => dest.reroute(self, i),
            CitizenTask::WorkSupply(trip) => trip.reroute(self, i),
            CitizenTask::HaulPickup { slot_idx, .. } | CitizenTask::PickingUp { slot_idx, .. }
            | CitizenTask::HaulDeliver { slot_idx } | CitizenTask::PuttingDown { slot_idx, .. } => {
                crate::hauling::reroute(self, i, slot_idx);
            }
            _ => interrupt_citizen_task(self, i, false),
        }
    }

    //主动撤销时整区放开，物资留在原地并保留所属城镇。
    pub fn remove_stockpile_zone(&mut self, zone_id: u32) {
        if !self.stockpile_zones.iter().any(|z| z.id == zone_id) { return; }
        self.remove_stockpile_slots(|_, slot| slot.zone_id == zone_id);
    }

    //先用旧下标退还整趟预约，再一起重排货位、居民行程和存货下标。
    pub(crate) fn remove_stockpile_slots(&mut self, remove: impl Fn(usize, &StockpileSlot) -> bool) {
        let mut next = 0;
        let mut remaining = HashSet::new();
        let remap: Vec<_> = self.stockpile_slots.iter().enumerate().map(|(i, slot)| {
            if remove(i, slot) { return None; }
            remaining.insert(slot.zone_id);
            let index = next;
            next += 1;
            Some(index)
        }).collect();
        for i in 0..self.citizens.len() {
            let c = &mut self.citizens[i];
            let Some(slot) = c.task.haul_slot_mut() else { continue };
            if crate::hauling::is_container_slot(*slot) { continue; }
            if let Some(new_idx) = remap[*slot] && c.haul_stops.iter().all(|s| remap[s.slot_idx].is_some()) {
                *slot = new_idx;
                for stop in &mut c.haul_stops {
                    stop.slot_idx = remap[stop.slot_idx].expect_text("sim.world.all_traffic_lines_still_place");
                }
            } else {
                self.storage_removed(i);
            }
        }
        for i in 0..self.dropped_items.len() {
            let item = &mut self.dropped_items[i];
            let Some(idx) = item.stored_slot else { continue };
            item.stored_slot = remap[idx];
            if item.stored_slot.is_none() {
                let zone = self.stockpile_slots[idx].zone_id;
                let owner = self.stockpile_zones.iter().find(|z| z.id == zone).expect_text("sim.world.dump_cargo").owner;
                item.harvest_owner = Some(owner);
                item.haul_retry_at = 0.0;
                self.request_hauling(owner);
            }
        }
        self.stockpile_zones.retain(|zone| remaining.contains(&zone.id));
        let mut i = 0;
        self.stockpile_slots.retain(|_| {
            let keep = remap[i].is_some();
            i += 1;
            keep
        });
        self.rebuild_stockpile_lookup();
        self.ledger.mark_dirty();
        self.rev_world_state = self.rev_world_state.wrapping_add(1);
    }

    //货位使用物品所在格，楼下或楼上的同一列属于另一块分区。
    pub fn stockpile_zone_at(&self, cell: IVec3) -> Option<u32> {
        self.stockpile_lookup.get(&cell).map(|&i| self.stockpile_slots[i].zone_id)
    }

    //牧场与猎场只占用划区时的平面，避免开挖后占用下层空地。
    pub(crate) fn animal_zone_at(&self, cell: IVec3) -> bool {
        self.pasture_zones.iter().any(|p| p.contains(cell))
            || self.trapping_zones.iter().any(|p| p.contains(cell))
    }

    //猎场可以覆盖岩地，牧场仍限草地和泥土。树木和动物不妨碍划区。
    pub fn animal_zone_floor(&self, x: i32, z: i32, trapping: bool) -> Option<i32> {
        let y = self.terrain.surface_y(x, z)?;
        let ground = self.terrain.get(x, y, z);
        (self.terrain.is_dry_ground(x, z) && (is_farmable_terrain(ground) || trapping && is_rock_material(ground))
            && !self.surface_stockpile_at(x, z) && !self.farm_lookup.contains_key(&IVec3::new(x, y + 1, z))
            && !self.animal_zone_at(IVec3::new(x, y + 1, z))).then_some(y + 1)
    }

    //预览和服务器创建共用整块检查，禁止把高低不同的地表拼成一个围栏。
    pub fn animal_zone_center(&self, a: IVec2, b: IVec2, trapping: bool) -> Option<IVec3> {
        if !(9..=49).contains(&a.x.abs_diff(b.x)) || !(9..=49).contains(&a.y.abs_diff(b.y)) {
            return None;
        }
        let (lo, hi) = (a.min(b), a.max(b));
        let y = self.animal_zone_floor(lo.x, lo.y, trapping)?;
        for z in lo.y..=hi.y {
            for x in lo.x..=hi.x {
                if self.animal_zone_floor(x, z, trapping) != Some(y) { return None; }
            }
        }
        let center = lo + (hi - lo) / 2;
        Some(IVec3::new(center.x, y, center.y))
    }

    //依次统计岩、草、土，占地相同时保留先达到最高数的地表。
    pub(crate) fn rocky_trapping_ground(&self, lo: IVec2, hi: IVec2, y: i32) -> bool {
        let mut counts = [0; 3];
        let (mut max, mut rocky) = (0, false);
        for x in lo.x..=hi.x {
            for z in lo.y..=hi.y {
                let ground = self.terrain.get(x, y, z);
                let kind = if is_rock_material(ground) { 0 } else if is_grass_material(ground) { 1 } else { 2 };
                counts[kind] += 1;
                if counts[kind] > max { max = counts[kind]; rocky = kind == 0; }
            }
        }
        rocky
    }

    //地表沿用草地和泥土。矿洞地面须由作物表显式开放。
    pub(crate) fn farm_soil_at(&self, cell: IVec3) -> bool {
        let IVec3 { x, y, z } = cell;
        let ground = self.terrain.get(x, y - 1, z);
        if self.terrain.surface_y(x, z) == Some(y - 1) { return is_farmable_terrain(ground); }
        self.crops.underfarm.as_ref().is_some_and(|u| {
            u.rock && is_rock_material(ground) || u.dirt && is_farmable_terrain(ground) && !is_grass_material(ground)
        })
    }

    //返回可用地块是否在地下，选框不得横跨地面和洞穴。
    pub fn farm_cell(&self, cell: IVec3) -> Option<bool> {
        let IVec3 { x, y, z } = cell;
        if y <= 1 || !self.terrain.in_bounds(x, y, z) || !self.farm_soil_at(cell)
            || !self.terrain.get(x, y, z).is_air() || self.terrain.is_blocked(x, y, z)
            || self.stockpile_lookup.contains_key(&cell) || self.farm_lookup.contains_key(&cell)
            || self.animal_zone_at(cell) { return None; }
        let underground = self.terrain.surface_y(x, z)? > y - 1;
        if underground {
            return (self.terrain.is_walkable(x, y, z) && !self.terrain.is_ladder(x, y, z)
                && !self.terrain.is_portal(x, y, z) && !self.construction_at(cell)).then_some(true);
        }
        let blocked = self.props.iter().any(|p| {
            let px = p.pos.x.floor() as i32;
            let pz = p.pos.z.floor() as i32;
            match p.kind {
                PropKind::Firepit => (x-px).abs() <= 1 && (z-pz).abs() <= 1,
                PropKind::CampStandard => x == px && z == pz,
            }
        });
        (!blocked).then_some(false)
    }

    //为本城登记一块完整的矩形农田。
    pub fn create_farm_rect(&mut self, a: IVec2, b: IVec2) -> Option<u32> {
        let y = self.terrain.surface_y(a.x, a.y)? + 1;
        self.create_farm_rect_owned(0, a, b, y)
    }

    //默认田型由作物目录确定。
    pub fn create_farm_rect_owned(&mut self, owner: u8, a: IVec2, b: IVec2, y: i32) -> Option<u32> {
        self.create_farm_layout(owner, a, b, y, 0, false)
    }

    //服务器重新检查整块矩形，防止另一名玩家先占用了其中一格。
    pub fn create_farm_layout(&mut self, owner: u8, a: IVec2, b: IVec2, y: i32, layout: u8, rotated: bool) -> Option<u32> {
        let start = IVec3::new(a.x, y, a.y);
        if self.farm_layout_endpoint(start, b, layout, rotated)? != b { return None; }
        let underground = self.farm_cell(start)?;
        let min_x = a.x.min(b.x);
        let max_x = a.x.max(b.x);
        let min_z = a.y.min(b.y);
        let max_z = a.y.max(b.y);

        let zone_id = self.prepare_farm_clearance(owner, IVec3::new(min_x, y, min_z), IVec3::new(max_x, y, max_z))?;
        let zone_num = self.farm_zones.len() + 1;
        let shape = self.crops.layouts.get(layout as usize).filter(|_| !underground);
        let name = if underground { lang::tr("sim.world.underground_agricultural_land") } else { shape.map_or(lang::tr("sim.world.farm"), |s| s.name.as_str()) };
        let size_xz = IVec2::new(max_x - min_x + 1, max_z - min_z + 1);
        self.farm_zones.push(FarmZone {
            owner,
            id: zone_id,
            name: format!("{name} {zone_num}"),
            y,
            underground,
            layout,
            harvest_disabled: shape.is_some_and(|s| s.default_disable_harvest),
            fertilizer: if shape.is_some_and(|s| !s.allow_fertilizing) { crate::farming::FertilizerChoice::Off }
                else { match self.town(owner).preferences.default_fertilizer {
                    0 => crate::farming::FertilizerChoice::Off,
                    -1 => crate::farming::FertilizerChoice::Lowest,
                    _ => crate::farming::FertilizerChoice::Best,
                } },
            water: Default::default(),
            crop: None,
            has_set_crop: false,
            origin_xz: IVec2::new(min_x, min_z),
            size_xz,
        });

        self.spatial.layout.plots += 1;
        for z in min_z..=max_z {
            for x in min_x..=max_x {
                self.farm_lookup.insert(IVec3::new(x, y, z), zone_id);
                let is_furrow = if let Some(s) = shape {
                    match s.slot(x - min_x, z - min_z, size_xz.x, size_xz.y, rotated) {
                        0 => continue,
                        1 => true,
                        _ => false,
                    }
                } else { !underground && (x - min_x) % 2 == 1 };
                self.farm_plots.push(FarmPlotCell {
                    owner,
                    zone_id,
                    cell: IVec3::new(x, y, z),
                    is_furrow,
                    state: FarmPlotState::Untilled,
                    pollinated: false, quality: crate::storage::ItemQuality::Normal, mature_model: 0, giant_scale: 1.0,
                    fertilizer: None, giant_roll: None,
                    reserved_by: None,
                });
            }
        }
        self.farm_requests[owner as usize] = true;
        Some(zone_id)
    }

    //挥锄翻土时将表层草皮体素清理转为裸露泥土，并记录地形差分
    pub fn clear_surface_grass_to_dirt(&mut self, plot_cell: IVec3) {
        let ground = IVec3::new(plot_cell.x, plot_cell.y - 1, plot_cell.z);
        if is_grass_material(self.terrain.get(ground.x, ground.y, ground.z)) {
            self.set_terrain_voxel(ground, VoxelMaterial::Dirt);
        }
    }

    //移民也只抽一至两项特质，允许移民专属条目且不占用开拓者的首选特质。
    pub(crate) fn immigrant_traits(&mut self, gender: CitizenGender) -> (Vec<crate::embark::TraitId>, Vec<String>) {
        let vanilla = self.resources.vanilla.clone();
        crate::embark::roll_traits(gender, vanilla.as_deref(), None, || self.next_rand_u32())
    }

    //记录地形差分，挖开的承重格留到本步结束后统一处理。
    pub fn set_terrain_voxel(&mut self, cell: IVec3, mat: VoxelMaterial) -> bool {
        let prior = crate::hydrology::stored_mass(self, cell);
        let old = self.terrain.get(cell.x, cell.y, cell.z);
        if self.terrain.set_voxel(cell, mat) {
            if old.is_solid() && !mat.is_solid() { self.spatial.opened_floors.insert(cell + IVec3::Y); }
            //水位、覆色和普通的同类地层替换不改变可挖面。
            if old.is_solid() != mat.is_solid() || old == VoxelMaterial::Bedrock || mat == VoxelMaterial::Bedrock {
                for zone in &mut self.mining_zones {
                    if cell.cmpge(zone.min - IVec3::ONE).all() && cell.cmple(zone.max + IVec3::ONE).all() {
                        zone.terrain_changed(&self.terrain, cell, mat);
                    }
                }
            }
            self.record_voxel_diff(cell, mat);
            crate::hydrology::terrain_changed(self, cell, mat, prior);
            true
        } else {
            false
        }
    }

    //按农田编号设置作物，直接创建城镇时也要检查解锁条件。
    pub fn set_farm_crop(&mut self, zone_id: u32, crop: Option<CropId>) -> bool {
        self.farm_zones.iter().position(|z| z.id == zone_id)
            .is_some_and(|idx| self.set_field_choice(idx, crop).is_ok())
    }

    //换种和休耕撤回播种预约，清除未结果的多年生植株，保留已成熟的最后一茬。
    pub(crate) fn set_field_choice(&mut self, idx: usize, crop: Option<CropId>) -> Result<(), crate::farming::FarmChangeError> {
        let zone_id = self.farm_zones[idx].id;
        if let Some(cid) = crop {
            if !self.farm_zones[idx].allows(self, cid) { return Err(crate::farming::FarmChangeError::WrongField); }
            self.check_crop(self.farm_zones[idx].owner, cid)?;
        }
        if self.farm_zones[idx].crop != crop {
            for i in 0..self.citizens.len() {
                if let CitizenTask::FarmWork { plot_idx, kind: crate::FarmWorkKind::Plant, .. }
                    | CitizenTask::Fertilize(crate::farming::FertilizeWork { plot_idx, .. }) = self.citizens[i].task
                    && self.farm_plots[plot_idx].zone_id == zone_id {
                    crate::scheduler::interrupt_citizen_task(self, i, false);
                }
            }
            self.clear_unripe_perennials(zone_id);
            self.farm_zones[idx].crop = crop;
            self.farm_requests[self.farm_zones[idx].owner as usize] = true;
        }
        self.farm_zones[idx].has_set_crop = true;
        Ok(())
    }

    //拆田前放下已采的货物，随后重排其余田地的预约下标。
    pub fn remove_farm_zone(&mut self, zone_id: u32) {
        self.release_farm_clearance(zone_id);
        for i in 0..self.citizens.len() {
            if let CitizenTask::FarmWork { plot_idx, .. } | CitizenTask::Fertilize(crate::farming::FertilizeWork { plot_idx, .. }) = self.citizens[i].task
                && self.farm_plots[plot_idx].zone_id == zone_id {
                crate::scheduler::interrupt_citizen_task(self, i, false);
            }
        }
        self.farm_zones.retain(|z| z.id != zone_id);
        self.farm_lookup.retain(|_, id| *id != zone_id);
        let mut old_to_new: Vec<Option<usize>> = Vec::with_capacity(self.farm_plots.len());
        let mut kept = Vec::with_capacity(self.farm_plots.len());
        for plot in self.farm_plots.drain(..) {
            if plot.zone_id == zone_id {
                old_to_new.push(None);
            } else {
                old_to_new.push(Some(kept.len()));
                kept.push(plot);
            }
        }
        self.farm_plots = kept;
        self.crop_growth.rebuild(&self.farm_plots);
        self.spatial.layout.plots += 1;

        for c in &mut self.citizens {
            if let CitizenTask::FarmWork { plot_idx, .. } | CitizenTask::Fertilize(crate::farming::FertilizeWork { plot_idx, .. }) = &mut c.task {
                *plot_idx = old_to_new[*plot_idx].expect_text("sim.world.mission_cancelled_agricultural_land_should");
            }
        }
    }

    //按作物所在高度查询农田，地面和地下允许使用相同的平面坐标。
    pub fn farm_zone_at(&self, cell: IVec3) -> Option<u32> {
        self.farm_lookup.get(&cell).copied()
    }

    //按地表中心确定模板基准高度，供预置城镇建造使用。
    pub fn place_building_blueprint(&mut self, bp: &CompiledBlueprint, origin_xz: IVec2) -> Option<u32> {
        let y = self.terrain.surface_y(origin_xz.x + bp.size.x / 2, origin_xz.y + bp.size.z / 2)?;
        let origin = IVec3::new(origin_xz.x, y + i32::from(!bp.sunk_floor), origin_xz.y);
        self.plan_blueprint(0, bp, origin).ok()
    }


    //清障期间暂停后重新核对地形与植株，只恢复现场作业，不重复提交工坊订单。
    pub fn toggle_building_pause(&mut self, owner: u8, site_id: u32) -> bool {
        let Some(index) = self.building_index(site_id).filter(|&i| self.buildings[i].owner == owner) else {
            return false;
        };
        let site = &mut self.buildings[index];
        match site.phase {
            ConstructionPhase::Paused => {
                site.phase = site.paused_resume_phase.take().unwrap_or(ConstructionPhase::Building);
                site.plan.request_workers = true;
                site.missing_reason = None;
                site.unreachable_cells.clear();
                if site.phase == ConstructionPhase::Clearing {
                    self.prepare_blueprint_ground(index);
                }
                self.rev_world_state = self.rev_world_state.wrapping_add(1);
                true
            }
            ConstructionPhase::Clearing
            | ConstructionPhase::Building
            | ConstructionPhase::PlacingFixtures
            | ConstructionPhase::TeardownScaffolding => {
                site.paused_resume_phase = Some(site.phase);
                site.phase = ConstructionPhase::Paused;
                //工人归还预约后，原来的缺料和断路位置不再代表现场。
                site.missing_reason = None;
                site.unreachable_cells.clear();
                crate::build_scheduler::cancel_site_jobs(self, site_id);
                self.rev_world_state = self.rev_world_state.wrapping_add(1);
                true
            }
            _ => false,
        }
    }

    //登记待安装的实体，并标记落点上的植株供工人清理。
    pub fn place_furniture_blueprint(
        &mut self,
        owner: u8,
        uri: String,
        cell: IVec3,
        yaw: f32,
        blocks_walk: bool,
    ) -> u32 {
        let id = self.alloc_entity_id();
        let mut furn = PlacedFurniture::new(id, uri, cell, yaw, false, blocks_walk, None);
        furn.owner = owner;
        self.clear_installation_plants(&furn);
        furn.init_storage(&self.resources);
        self.furniture.push(furn);
        self.labor_requests[owner as usize].install += 1;
        self.spatial.layout.furniture += 1;
        self.rev_world_state = self.rev_world_state.wrapping_add(1);
        id
    }

    //安全移除指定下标的家具并同步重映射所有箱柜搬运槽位下标，避免移除后越界崩溃
    pub(crate) fn remove_furniture_raw(&mut self, idx: usize) -> PlacedFurniture {
        let id = self.furniture[idx].id;
        let owner = self.furniture[idx].owner;
        let gm = &mut self.town_mut(owner).story.gm;
        gm.alterations.remove(&id);
        if gm.instrument.is_some_and(|(source, _, _)| source == id) { gm.instrument = None; }
        self.remove_patrol_flag(self.furniture[idx].owner, id);
        crate::work_supplies::release_workbench(self, id);
        let mut to_interrupt = Vec::new();
        let mut changed_sources = Vec::new();
        for (ci, c) in self.citizens.iter_mut().enumerate() {
            //取货前移走箱柜时直接换货源，已经领到的材料继续送往工地。
            if let CitizenTask::WorkSupply(trip) = c.task && c.carrying.is_none()
                && trip.box_pickup().is_some_and(|(source, _, _)| source == id) {
                to_interrupt.push(ci);
                continue;
            }
            if let CitizenTask::ModWork { activity, .. } = c.task
                && (activity.station == Some(id) || activity.box_pickup().is_some_and(|(source, _, _)| source == id)) {
                to_interrupt.push(ci);
                continue;
            }
            if let CitizenTask::ConsumeNeed(work) = c.task
                && work.box_pickup().is_some_and(|(source, _, _)| source == id) {
                to_interrupt.push(ci);
                continue;
            }
            //防御设施被摧毁时，立即取消在途和已经开工的维修。
            if matches!(c.task, CitizenTask::RepairSiege { furniture_id, .. } if furniture_id == id)
                || matches!(c.task, CitizenTask::Activity(work) if work.id == id)
                || matches!(c.task, CitizenTask::Alter(work) if work.id == id || work.box_pickup().is_some_and(|(k, _, _)| k == id)) {
                to_interrupt.push(ci);
                continue;
            }
            //取消安装时同步停止取件和回程，避免居民继续走向已删除的蓝图。
            if self.furniture[idx].reserved_by == Some(c.id) && matches!(c.task, crate::CitizenTask::BuildWork {
                kind: crate::building::BuildWorkKind::BuildStandaloneFurniture { furn_id }, ..
            } if furn_id == id) {
                to_interrupt.push(ci);
                continue;
            }
            if c.haul_sources().any(|s| match s {
                crate::entity::HaulSource::Box { id: from, .. } => from == id,
                //正常收起时已交接预约，只有外部移除才会丢失货源。
                crate::entity::HaulSource::Deployed { id: from, .. } =>
                    from == id && self.furniture[idx].reserved_by == Some(c.id),
                _ => false,
            }) {
                changed_sources.push(ci);
            }
            if let Some(slot_idx) = c.task.haul_slot_mut()
                && crate::hauling::is_container_slot(*slot_idx)
            {
                let fidx = crate::hauling::decode_container_idx(*slot_idx);
                if fidx == idx {
                    to_interrupt.push(ci);
                } else if fidx > idx {
                    *slot_idx = crate::hauling::CONTAINER_DEST_FLAG | (fidx - 1);
                    for stop in &mut c.haul_stops { stop.slot_idx = *slot_idx; }
                }
            }
        }
        for ci in to_interrupt {
            self.storage_removed(ci);
        }
        //原预约释放后再删除箱柜，防止占用数误扣到后一只箱子。
        let mut removed = self.furniture.remove(idx);
        //尚未拔起的目标只需撤回预约，不能凭空退回一株实物。
        if let crate::installation::Delivery::AwaitingPlant(node) = removed.delivery
            && let Some(i) = self.harvest_index.ids.get(node)
            && self.harvest_nodes[i].transplant_target() == Some(removed.id) {
            self.harvest_index.set_marked(&mut self.harvest_nodes[i], None);
        }
        self.remove_fixture_occupant(idx);
        removed.sync_occupancy(&mut self.terrain, &self.resources, false);
        if removed.water_device.stored > 0 { self.empty_pump(&mut removed); }
        if let Some(state) = &mut removed.planter && !state.stored.is_empty() {
            let cell = self.fixture_drop_cell(removed.cell);
            self.drop_gathered_items(removed.owner, cell, std::mem::take(&mut state.stored));
        }
        //新下标生效后再剔除消失的取货点，避免释放相邻箱柜的容量。
        for ci in changed_sources {
            if let Some(&mut slot) = self.citizens[ci].task.haul_slot_mut() {
                crate::hauling::recheck(self, ci, slot);
            }
        }
        //突发移除没有搬迁预告，在实体离开列表后再挑选替代床位或货源。
        if removed.built && (removed.is_bed || removed.storage.is_some()) {
            crate::survival_tasks::redirect_furniture_users(self, |target| target == removed.id);
        }
        //床位腾空后再检查落脚点，避免伤员被留在半空或床的占地内。
        if removed.is_bed && let Some(id) = removed.occupant_citizen
            && let Some(i) = self.citizens.iter().position(|c| c.id == id && c.is_incapacitated()) {
            crate::survival_tasks::evacuate_patient(self, i, &removed);
        }
        if removed.built {
            //原件在取货前被收起或损毁时一并取消搬迁，不能凭空再掉落一个成品。
            if let Some(to) = self.furniture.iter().position(|f|
                f.delivery == crate::installation::Delivery::Relocating(removed.id)) {
                self.remove_furniture_raw(to);
            }
        }
        self.spatial.layout.furniture += 1;
        removed
    }

    //取消蓝图归还预约，拆除已交付的家具则在现场留下对应成品。
    pub fn remove_furniture(&mut self, furn_id: u32) {
        if self.summoner_locked(furn_id) { return; }
        if let Some(idx) = self.furniture.iter().position(|f| f.id == furn_id) {
            if self.furniture[idx].treasure.is_some() { return; }
            if let crate::installation::Delivery::Carrying(who) = self.furniture[idx].delivery {
                self.return_installation(furn_id, who);
            }
            let mut f = self.remove_furniture_raw(idx);
            if matches!(f.delivery, crate::installation::Delivery::Construct | crate::installation::Delivery::AwaitingReplacement | crate::installation::Delivery::AwaitingPlant(_)
                | crate::installation::Delivery::Relocating(_) | crate::installation::Delivery::Carrying(_)) {
                self.ledger.mark_dirty();
                self.rev_world_state = self.rev_world_state.wrapping_add(1);
                return;
            }
            if let crate::installation::Delivery::Waiting(source) = f.delivery {
                //搬迁中途取消时，原件已落在工人脚边，箱中物品仍和原件在一起。
                if f.storage.is_some() && let Some(cell) = self.delivery_cell(source) { f.cell = cell; }
                self.cancel_installation(f.id, source);
            } else if let Some(id) = self.resources.find(&f.uri) {
                let cell = self.fixture_drop_cell(f.cell);
                let at = crate::scheduler::place_owned_resource(self, id, cell, None, Some(f.owner));
                let item = &mut self.dropped_items[at];
                item.quality = f.quality;
                item.maker = f.maker;
                item.component_id = f.component_id.or(item.component_id);
            } else {
                *self.reserve_entry(f.owner, &f.uri) += 1;
            }
            self.empty_removed_storage(f);
            self.ledger.mark_dirty();
            self.rev_world_state = self.rev_world_state.wrapping_add(1);
        }
    }

    // 供外部命令或 Lua 脚本在指定坐标周围投放资源掉落物
    pub fn spawn_resource_drops(&mut self, center_xz: IVec2, kind: ResourceId, count: usize) {
        let y = self.terrain.surface_y(center_xz.x, center_xz.y).unwrap_or(13) + 1;
        spawn_drops_around(self, IVec3::new(center_xz.x, y, center_xz.y), kind, count);
    }

    //开发指令和模组剧情在目标城镇招募新居民。
    pub fn spawn_single_citizen(&mut self, owner: u8, name: String, role: String) -> Option<u32> {
        let baseline = self.happiness_baseline();
        let home = self.player_camp(owner);
        let cx = home.x.floor() as i32;
        let cz = home.z.floor() as i32;
        for r in 2..=12i32 {
            for dz in -r..=r {
                for dx in -r..=r {
                    if dx.abs() != r && dz.abs() != r {
                        continue;
                    }
                    let x = cx + dx;
                    let z = cz + dz;
                    if let Some(sy) = self.terrain.surface_y(x, z)
                        && self.terrain.is_walkable(x, sy + 1, z)
                    {
                        let id = self.alloc_entity_id();
                        let appearance_id = (self.next_rand_u32() as usize) % APPEARANCE_PRESETS.len();
                        let gender = if APPEARANCE_PRESETS[appearance_id].is_female {
                            CitizenGender::Female
                        } else {
                            CitizenGender::Male
                        };
                        let tr = TraitId::ALL[(self.next_rand_u32() as usize) % TraitId::ALL.len()];
                        let yaw = self.next_rand_f32() * std::f32::consts::TAU;
                        let mut hist = vec![0u8; self.workshops.len()];
                        hist[JobId::Worker.index()] = 1;
                        let attributes = self.roll_attributes();
                        let max_hp = citizen_max_hp(4, &hist, attributes, 0.0);
                        self.add_pioneer(Citizen {
                            id,
                            owner,
                            name,
                            role,
                            race: CitizenRace::Human,
                            outfit_style: Self::default_kingdom_outfit(self.player_kingdom(owner)),
                            job: JobId::Worker,
                            job_level: 1,
                            job_xp: 0.0,
                            attributes,
                            protection_ticks: vec![0; hist.len()],
                            job_levels_history: hist,
                            allowed_jobs: None,
                            work_orders: WorkOrderFlags::default(),
                            working_for: None,
                            saved_work_orders: Default::default(),
                            avoid_taming: false,
                            avoid_training: false,
                            promotion_order: None,
                            gender,
                            mind: 4,
                            body: 4,
                            spirit: 4,
                            trait_effects: crate::entity::TraitEffects::collect(&self.resources, &[tr], &[]),
                            traits: vec![tr],
                            work_speed: 1.0,
                            appearance_id,
                            golem: None,
                            home_cell: IVec3::new(cx, sy + 1, cz),
                            pos: Vec3::new(x as f32 + 0.5, (sy + 1) as f32, z as f32 + 0.5),
                            yaw,
                            anim_state: AnimState::Idle,
                            anim_time: 0.0,
                            prev_anim_state: AnimState::Idle,
                            prev_anim_time: 0.0,
                            anim_blend: 1.0,
                            path: Default::default(),
                            move_speed: 3.3,
                            idle_timer: 0.2,
                            path_fail_streak: 0,
                            idle_rounds: 0,
                            carrying: None,
                            carrying_quality: Default::default(),
                            carrying_maker: None,
                            carrying_component: None,
                            carrying_food: Default::default(),
                            carrying_voxels: 0,
                            fertilizer_bags: Vec::new(),
                            carrying_reserve: None,
                            backpack: Vec::new(),
                            craft_pack: Vec::new(),
                            haul_stops: Vec::new(),
                            held_tool: None,
                            task: CitizenTask::Idle,
                            party: None,
                            hp: max_hp,
                            max_hp,
                            guts_ticks: 0,
                            guts: self.resources.max_guts(),
                            rescue_reserved_by: None,
                            rescue_requested: false,
                            recuperating_on_ground: false,
                            gear: EquippedGear::default(),
                            attack_cd: 0.0,
                            cleric: Default::default(),
                            food_energy: self.resources.meal_rules().initial,
                            sleepiness: self.resources.sleep_rules().initial_sleepiness(id),
                            happiness: baseline,
                            morale_target: baseline,
                            journal: Default::default(),
                            environment: Default::default(),
                            teleport_day: None,
                            thoughts: Vec::new(),
                            bubble: None,
                            extra_traits: Vec::new(),
                            social_satisfaction: self.resources.social_rules().human.initial(id),
                            prayer_need: 0,
                            social_timer: 0.0,
                            prayer_timer: 1.0,
                            preferences: crate::survival::ItemPreferences::generate(&self.resources, self.world_seed ^ id.wrapping_mul(2654435761)),
                            last_appeal_pos: [0.0; 3],
                            last_appeal_score: 0.0,
                            conversation: None,
                            buffs: Default::default(),
                            melee: Default::default(),
                            attack_recovery: 0.0,
                            courage_pulse: None,
                            tonic_cd_hours: 0.0,
                        });
                        return Some(id);
                    }
                }
            }
        }
        None
    }

    //季节切换时调整结果时间，落果同时撤回失效的采收任务。
    pub fn set_season(&mut self, season: Season) {
        if self.season != season {
            let old = std::mem::replace(&mut self.season, season);
            self.change_fruiting_season(old);
            self.events.push(SimEvent::SeasonChanged { season });
        }
    }

    //确认目标可达后释放旧工作的预约，再执行玩家的移动指令。
    pub fn command_move_citizen(&mut self, citizen_id: u32, target_cell: IVec3) -> bool {
        let Some(idx) = self.citizens.iter().position(|c| c.id == citizen_id) else {
            return false;
        };
        let Some(start) = self.departure_cell(idx) else { return false };
        if let Some(path) = find_path(&self.terrain, start, target_cell) {
            interrupt_citizen_task(self, idx, false);
            self.citizens[idx].path = path.into();
            self.citizens[idx].task = CitizenTask::MoveTo;
            return true;
        }
        false
    }

    //统计已入库且未过期的资源。
    pub fn town_inventory(&self) -> TownInventory {
        let mut inv = TownInventory::default();
        self.refresh_inventory(&mut inv);
        inv
    }

    //脚本连续读取库存时复用上一批计数数组。
    pub fn refresh_inventory(&self, inv: &mut TownInventory) {
        let mut counts = std::mem::take(&mut inv.counts);
        counts.clear();
        counts.resize(self.resources.len(), 0);
        *inv = TownInventory { counts, ..Default::default() };
        for item in &self.dropped_items {
            if item.build_voxels == 0 && item.stored_slot.is_some() && !item.food.expired(self.tick_count) {
                inv.add(item.kind, &self.resources, 1, item.food.portions as usize);
            }
        }
        for storage in self.furniture.iter().filter(|f| f.built).filter_map(|f| f.storage.as_ref()) {
            for item in &storage.items {
                if item.build_voxels == 0 && !item.food.expired(self.tick_count) {
                    let count = item.stacks_left as usize;
                    inv.add(item.resource_id(), &self.resources, count, count * item.food.portions as usize);
                }
            }
        }
    }

    //直接读取采集标记数量。
    pub fn marked_harvest_count(&self) -> usize {
        self.marked_harvest_nodes().len()
    }

    //无外部脚本时按固定步长推进模拟。
    pub fn tick(&mut self, raw_dt: f32) -> usize {
        self.tick_observed(raw_dt, |_| {}, |_| {})
    }

    //每步开始前采样显示姿态，结束后结算模组，让下一步能看到已经提交的结果。
    pub fn tick_observed(
        &mut self, raw_dt: f32, mut before_tick: impl FnMut(&Self), mut after_tick: impl FnMut(&mut Self),
    ) -> usize {
        let _timing = sh_assets::profile::function(concat!(module_path!(), "::tick_observed"));
        if self.paused || !self.is_camp_placed {
            return 0;
        }
        let added = (raw_dt * self.time_scale).clamp(0.0, 4.0);
        self.tick_accum = (self.tick_accum + added).min(FIXED_TICK_DT * 24.0);
        if self.tick_accum < FIXED_TICK_DT { return 0; }
        const FRAME_BUDGET: Duration = Duration::from_millis(8);
        let frame_start = Instant::now();
        //普通派工提前让出最后两毫秒，留给本批寻路、预约提交和模组回调。
        self.dispatch_deadline = Some(frame_start + FRAME_BUDGET - Duration::from_millis(2));
        let mut ticks = 0usize;
        let mut elapsed = 0;
        let mut peak = 0;
        while self.tick_accum >= FIXED_TICK_DT {
            self.tick_accum -= FIXED_TICK_DT;
            before_tick(self);
            self.step_one_tick();
            after_tick(self);
            ticks += 1;
            //按本帧最慢的一步预留时间，避免轻步拉低估算后连续执行重步。
            if self.tick_accum < FIXED_TICK_DT { break; }
            let now = frame_start.elapsed().as_micros();
            peak = peak.max(now - elapsed);
            elapsed = now;
            if ticks >= 24 || elapsed + peak > FRAME_BUDGET.as_micros() { break; }
        }
        self.dispatch_deadline = None;
        ticks
    }

    //已到期而尚未执行的完整模拟步。
    pub fn pending_ticks(&self) -> u32 { (self.tick_accum / FIXED_TICK_DT) as u32 }

    //当前显示帧位于最近两个固定步之间的比例。
    pub fn tick_fraction(&self) -> f32 {
        (self.tick_accum / FIXED_TICK_DT).clamp(0.0, 1.0)
    }

    //直接单步推进时没有显示帧时限。
    pub fn step_one_tick(&mut self) {
        let _timing = sh_assets::profile::subsystem("sim.world.fixed_simulation_step", concat!(module_path!(), "::step_one_tick"));
        let dt = FIXED_TICK_DT;
        self.tick_count += 1;
        self.sim_time += dt;
        self.flight_removals.clear();

        let first_event = self.events.len();
        //增量刷新连通域与城镇库存总账。
        self.topology.ensure_fresh(&mut self.terrain);
        if self.tick_count % 20 == 1 {
            self.recheck_installation_sites();
            self.supply_fixture_replacements();
        }
        self.settle_inventory();
        if self.tick_count.is_multiple_of(200) {
            self.prune_mod_components();
            self.mod_state.work_cooldowns.retain(|_, timers| {
                timers.retain(|_, until| *until > self.tick_count);
                !timers.is_empty()
            });
        }
        if self.tick_count % 60 == 0 {
            self.cooldowns.prune(self.tick_count);
        }

        //推进日历并按预报队列切换天气。
        let season_starts = self.season_starts();
        if self.calendar.hour + dt / crate::calendar::SIM_SECONDS_PER_HOUR >= 24.0 {
            self.close_journal_day();
        }
        let (day_phase, nat_season, crossed_weather_hour) = self.calendar.advance_with_biome(dt, season_starts);
        if let Some(is_night) = day_phase {
            self.events.push(SimEvent::DayPhaseChanged { is_night });
        }
        if let Some(next_season) = nat_season && !self.festival_weather_locked() {
            self.set_season(next_season);
        }
        if crossed_weather_hour && !self.tower_test {
            let today_weather = self.weather_forecast[0];
            let today_variant = self.weather_events.variants[1];
            let (next_roll, variant) = self.forecast_for_day(3, season_starts);
            self.weather_events.variants[1..].rotate_left(1);
            self.weather_events.variants[3] = variant;
            self.weather_forecast[0] = self.weather_forecast[1];
            self.weather_forecast[1] = self.weather_forecast[2];
            self.weather_forecast[2] = next_roll;
            if self.campaigns.titan.owner.is_none() && !self.defer_titan_sunshine(today_weather) {
                self.set_weather_variant(today_weather, today_variant);
            }
        }

        //农田面板和实际生长共用天气、节日和群系倍率。
        let growth_rate = self.crop_clock_rate();
        self.step_crop_growth(growth_rate);
        self.step_growing_saplings(growth_rate);
        self.step_vines(growth_rate);
        self.harvest_index.step_regrow(&mut self.harvest_nodes, dt, &mut self.labor_requests);
        update_construction_phases(self);
        if self.mining_zones.iter().any(|z| z.remaining_count() == 0) { self.finish_mining_ladders(); }
        self.mining_zones.retain(|z| z.remaining_count() > 0);
        self.step_weather_effects(dt);
        self.step_extended_gameplay(dt);
        self.step_mechanical();

        //刷新连通域和矿区前沿后派工。
        self.topology.ensure_fresh(&mut self.terrain);
        self.step_workshop_handoffs();
        self.step_planters();
        self.step_fish_traps();
        self.step_refits();
        self.step_servings();
        self.step_title_durations();
        self.step_pollination();
        let large_colony = self.citizens.len() >= 200;
        let mut pathfind_budget: usize = if large_colony { 24 } else { 16 };
        self.resume_promotions(&mut pathfind_budget);
        self.failed_scratch.clear();
        self.failed_scratch.resize(self.citizens.len(), false);
        let mut failed = std::mem::take(&mut self.failed_scratch);
        let mut fallen = Vec::new();
        step_citizens_and_jobs(self, dt, &mut pathfind_budget, &mut failed, &mut fallen);
        if !fallen.is_empty() {
            crate::survival_tasks::settle_deaths(self, &fallen, crate::survival_tasks::DeathCause::Void);
        }
        self.failed_scratch = failed;
        if !self.resources.event_rules.is_empty() && self.events.len() > first_event {
            self.apply_event_rules(first_event);
        }
        if self.tick_count % 5 == 0 { self.advance_tutorial(); }
        if self.tick_count % 20 == 0 && self.events.len() > first_event {
            self.rev_world_state = self.rev_world_state.wrapping_add(1);
        }
    }

    //每个固定步只处理本步产生的事件，渲染帧数和事件队列的排空频率不影响奖励。
    fn apply_event_rules(&mut self, first: usize) {
        for i in first..self.events.len() {
            let (owner, event, pos, crop) = match self.events[i] {
                SimEvent::HarvestComplete { owner, pos, .. } => (owner, Trigger::HarvestComplete, pos, None),
                SimEvent::FarmCropHarvested { owner, pos, crop, .. } => (owner, Trigger::CropHarvested, pos, Some(crop)),
                SimEvent::FarmCropGrown { owner, pos, crop, mature: true } => (owner, Trigger::CropGrown, pos, Some(crop)),
                SimEvent::BuildingCompleted { owner, pos, .. } => (owner, Trigger::BuildingCompleted, pos, None),
                SimEvent::FurnitureBuilt { owner, pos, .. } => (owner, Trigger::FurnitureBuilt, pos, None),
                SimEvent::ItemCrafted { owner, pos, .. } => (owner, Trigger::ItemCrafted, pos, None),
                _ => continue,
            };
            self.grant_event_drops(owner, event, pos, crop);
        }
    }

    //指令结算可能发生在模拟步之间。业务事件在成功时直接发放，避免从动画或通知反推奖励。
    pub(crate) fn grant_event_drops(&mut self, owner: u8, event: Trigger, pos: Vec3, crop: Option<CropId>) {
        if self.resources.event_rules.is_empty() { return; }
        let resources = Arc::clone(&self.resources);
        let Some(rules) = resources.event_rules.get(&event) else { return; };
        for rule in rules {
            if rule.crop.is_some() && crop != rule.crop { continue; }
            if rule.every > 1 {
                let counts = &mut self.town_mut(owner).story.rule_progress;
                let progress = match counts.get_mut(&rule.key) {
                    Some(n) => n,
                    None => counts.entry(rule.key.clone()).or_insert(0),
                };
                *progress = progress.saturating_add(1);
                if *progress < rule.every { continue; }
                *progress = 0;
            }
            //奖励随触发者归属，跨城作战时仍在事件发生处落地。
            let cells = crate::scheduler::drop_cells(self, pos.floor().as_ivec3(), rule.count as usize, None);
            if cells.len() < rule.count as usize {
                log::warn!("{}", lang::trf("sim.world.awards_s_only_one_around", &[format_args!("{}", rule.key), format_args!("{}", cells.len()), format_args!("{}", rule.count)]));
            }
            for cell in cells {
                crate::scheduler::place_owned_resource(self, rule.resource, cell, None, Some(owner));
            }
        }
    }
}

//六种岩层在猎场计数时属于同一种地表。
fn is_rock_material(mat: VoxelMaterial) -> bool {
    (VoxelMaterial::Rock1 as u8..=VoxelMaterial::Rock6 as u8).contains(&(mat as u8))
}

//不同高度和边缘颜色的草皮共用一种地表分类。
pub(crate) fn is_grass_material(mat: VoxelMaterial) -> bool {
    matches!(
        mat,
        VoxelMaterial::Grass
            | VoxelMaterial::GrassHills
            | VoxelMaterial::GrassEdge1
            | VoxelMaterial::GrassEdge2
            | VoxelMaterial::GrassHillsEdge1
            | VoxelMaterial::GrassHillsEdge2
    )
}

//草皮和不同边缘样式的泥土均可支持农田。
pub(crate) fn is_farmable_terrain(mat: VoxelMaterial) -> bool {
    is_grass_material(mat)
        || matches!(
            mat,
            VoxelMaterial::Dirt
                | VoxelMaterial::DirtEdge
                | VoxelMaterial::SoilLight
                | VoxelMaterial::SoilDark
        )
}

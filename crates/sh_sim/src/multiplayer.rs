use sh_assets::i18n as lang;
use glam::IVec3;
use serde::{Deserialize, Serialize};
use sh_assets::building_template::{
    BlueprintFixture, BlueprintVoxel, BuildMaterial, BuildVoxelKind, CompiledBlueprint, WallView,
};

use crate::embark::KingdomKind;

mod player_set;
pub use player_set::PlayerSet;

//房主或单人城镇使用编号 0，客机使用其余编号。
pub type PlayerId = u8;

//客户端建房人数包含房主，独立服务端另按在线真人计数。
pub const MAX_MULTIPLAYER_PLAYERS: u8 = 16;
pub const MAX_CHAT_HISTORY_SIZE: usize = 128;
pub const MAX_CHAT_MESSAGE_SIZE: usize = 1024;
pub const MAX_SIGNAL_EFFECT_SECS: f32 = 5.0;
pub const DEFAULT_SERVER_PORT: u16 = 27550;

//按玩家编号分配的旗帜颜色。
pub const PLAYER_COLORS: [[u8; 3]; MAX_MULTIPLAYER_PLAYERS as usize] = [
    [66, 152, 238],  // 1: 晴空蓝
    [224, 78, 72],   // 2: 朱砂红
    [82, 198, 96],   // 3: 翡翠绿
    [244, 198, 62],  // 4: 琥珀金
    [176, 104, 232], // 5: 紫罗兰
    [242, 134, 56],  // 6: 暖阳橙
    [54, 206, 214],  // 7: 碧水青
    [234, 114, 178], // 8: 樱花粉
    [156, 218, 56],  // 9: 青柠绿
    [93, 90, 212],   // 10: 靛蓝
    [172, 106, 68],  // 11: 栗棕
    [236, 228, 198], // 12: 象牙白
    [27, 151, 124],  // 13: 松石绿
    [188, 52, 112],  // 14: 玫红
    [134, 169, 188], // 15: 雾蓝
    [255, 168, 136], // 16: 桃橙
];

//联机连接状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ConnectionState {
    #[default]
    Disconnected = 0,
    Connecting = 1,
    Connected = 2,
}

//房主可以调整的房间选项。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MultiplayerSettings {
    pub allow_remote_connections: bool,
    #[serde(default)]
    pub dedicated: bool,
    pub max_players: u8,
    pub game_speed_anarchy: bool,
    pub server_port: u16,
    pub room_name: String,
}

impl Default for MultiplayerSettings {
    fn default() -> Self {
        Self {
            allow_remote_connections: false,
            dedicated: false,
            max_players: 4,
            game_speed_anarchy: false,
            server_port: DEFAULT_SERVER_PORT,
            room_name: lang::tr("sim.multiplayer.stonehearth_opens_room").to_string(),
        }
    }
}

impl MultiplayerSettings {
    //独立服用 0 表示不额外限制在线人数。
    pub fn player_limit(&self) -> Option<u8> {
        if self.dedicated {
            (self.max_players != 0).then_some(self.max_players)
        } else {
            Some(self.max_players.clamp(2, MAX_MULTIPLAYER_PLAYERS))
        }
    }

    //房间面板和服务端日志使用同一个人数上限说明。
    pub fn player_limit_label(&self) -> String {
        self.player_limit().map_or_else(|| lang::tr("ui.multiplayer.no_limit").to_string(), |n| n.to_string())
    }
}

//房间成员及其城镇摘要。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectedPlayer {
    pub player_id: PlayerId,
    pub display_name: String,
    pub town_name: String,
    pub kingdom_idx: u8,
    #[serde(default)] pub kingdom_profile: Option<u8>,
    pub color_rgb: [u8; 3],
    pub online: bool,
    pub is_host: bool,
    pub is_camp_placed: bool,
    pub camp_center: [f32; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perch: Option<crate::walk::mount::Perch>,
    pub gold: u32,
    pub citizen_count: u32,
    pub net_worth: u32,
    pub town_tier: u8,
    #[serde(default)]
    pub reserve_items: std::collections::BTreeMap<String, u32>,
    pub rtt_ms: u16,
}

impl ConnectedPlayer {
    pub fn kingdom(&self) -> KingdomKind {
        KingdomKind::ALL
            .get(self.kingdom_idx as usize)
            .copied()
            .unwrap_or(KingdomKind::Ascendancy)
    }

    pub fn host_default(town_name: String, kingdom: KingdomKind, camp_center: [f32; 3], gold: u32) -> Self {
        let kidx = KingdomKind::ALL.iter().position(|k| *k == kingdom).unwrap_or(0) as u8;
        Self {
            player_id: 0,
            display_name: lang::tr("sim.multiplayer.host").to_string(),
            town_name,
            kingdom_idx: kidx,
            kingdom_profile: None,
            color_rgb: PLAYER_COLORS[0],
            online: true,
            is_host: true,
            is_camp_placed: true,
            camp_center,
            perch: None,
            gold,
            citizen_count: 0,
            net_worth: 0,
            town_tier: 1,
            reserve_items: Default::default(),
            rtt_ms: 0,
        }
    }
}

//房间内的聊天记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: u32,
    pub timestamp: String,
    pub sender_id: PlayerId,
    pub sender_name: String,
    pub color_rgb: [u8; 3],
    pub text: String,
}

//带过期时间的地图信号。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MapSignalPing {
    pub id: u32,
    pub sender_id: PlayerId,
    pub sender_name: String,
    pub color_rgb: [u8; 3],
    pub pos: [f32; 3],
    pub ttl: f32,
}

//记录交易双方各自的报价。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayerTradeOffer {
    pub id: u32,
    pub from_player: PlayerId,
    pub to_player: PlayerId,
    pub offered_items: Vec<(String, u32)>,
    pub offered_gold: u32,
    pub requested_items: Vec<(String, u32)>,
    pub requested_gold: u32,
    // None=待对方回应，Some(true)=已成交，Some(false)=已拒绝
    pub accepted: Option<bool>,
}

// 房主玩家管理指令
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostPlayerAction {
    Disconnect = 0,
    EraseTown = 1,
    TransferCitizens = 2,
}

//放置模板、直接开工和开发模式瞬建互斥，开工时采用提交者当时的补单偏好。
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum BlueprintMode {
    Plan,
    Start { auto_queue: bool },
    Instant,
    //只允许改建打开编辑器时的那一版房屋。
    Remodel { revision: u32, auto_queue: bool },
}

//只传原始设计数据，造价和有效性由房主根据当前资源表计算。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlueprintPayload {
    pub design: Option<sh_assets::building_template::design::Design>,
    pub id: String,
    pub display_name: String,
    pub preview_png: Option<String>,
    pub size: [i32; 3],
    pub sunk_floor: bool,
    pub voxels: Vec<([i32; 3], [f32; 3], BuildVoxelKind, BuildMaterial, WallView, u32)>,
    pub fixtures: Vec<(String, [i32; 3], i32, Option<u8>, bool)>,
}

impl BlueprintPayload {
    //发送时保留本地设计，等待房主确认。
    pub fn from_compiled(bp: &CompiledBlueprint) -> Self {
        Self {
            design: bp.design.clone(),
            id: bp.id.clone(),
            display_name: bp.display_name.clone(),
            preview_png: bp.preview_png.clone(),
            size: bp.size.to_array(),
            sunk_floor: bp.sunk_floor,
            voxels: bp
                .voxels
                .iter()
                .map(|v| (v.local.to_array(), v.color, v.kind, v.mat, v.wall, v.structure))
                .collect(),
            fixtures: bp
                .fixtures
                .iter()
                .map(|f| (f.uri.clone(), f.local_pos.to_array(), f.rotation_deg, f.quality, f.wall_mounted))
                .collect(),
        }
    }

    //接收端直接接管设计和家具标识，在转换体素时统计各类用料。
    pub fn into_compiled(self) -> CompiledBlueprint {
        let material_voxels = BuildMaterial::counts(self.voxels.iter().map(|v| v.3));
        let voxels = self.voxels.into_iter().map(|(local, color, kind, mat, wall, structure)| {
            BlueprintVoxel { local: IVec3::from_array(local), color, kind, mat, wall, structure }
        }).collect();
        let fixtures = self.fixtures.into_iter().map(|(uri, pos, rotation_deg, quality, wall_mounted)| {
            BlueprintFixture { uri, local_pos: IVec3::from_array(pos), rotation_deg, quality, wall_mounted }
        }).collect();
        CompiledBlueprint {
            design: self.design,
            id: self.id,
            display_name: self.display_name,
            preview_png: self.preview_png,
            size: IVec3::from_array(self.size),
            sunk_floor: self.sunk_floor,
            voxels,
            fixtures,
            material_voxels,
            meta: Default::default(),
        }
    }
}

// 全游戏统一权威玩家操作指令（单人、房主直开、独立服务端共用同一套指令流）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PlayerCommand {
    //由服务端按发送玩家和 Def 授权处理，不接收函数地址。
    ModAction { id: String, text: String, value: i64 },
    MarkHarvestRect {
        a: [i32; 2],
        b: [i32; 2],
    },
    //客户端只提交框内可见的采集点；服务端仍复核归属，并继续处理同框资源堆。
    MarkHarvestSelection {
        a: [i32; 2],
        b: [i32; 2],
        node_ids: Vec<u32>,
    },
    CreateStockpileRect {
        a: [i32; 2],
        b: [i32; 2],
        floor_y: i32,
    },
    CreateFarmRect {
        a: [i32; 2],
        b: [i32; 2],
        floor_y: i32,
        layout: u8,
        rotated: bool,
    },
    SetFarmFertilizer { zone_id: u32, choice: crate::farming::FertilizerChoice },
    SetFarmHarvest {
        zone_id: u32,
        enabled: bool,
    },
    CreateMiningRect {
        a: [i32; 2],
        b: [i32; 2],
        top_y: i32,
        depth: i32,
        is_tunnel: bool,
    },
    CreateTrappingRect {
        a: [i32; 2],
        b: [i32; 2],
    },
    CreatePastureRect {
        a: [i32; 2],
        b: [i32; 2],
    },
    PlaceStandaloneLadder {
        hit_cell: [i32; 3],
        normal_xz: [i32; 2],
    },
    LootItemsRect {
        a: [i32; 2],
        b: [i32; 2],
    },
    ClearItemsRect {
        a: [i32; 2],
        b: [i32; 2],
        floor_y: i32,
        targets: Vec<u32>,
    },
    CancelAllTasksRect {
        a: [i32; 2],
        b: [i32; 2],
    },
    PlaceStoneVoxel {
        cell: [i32; 3],
    },
    PlaceFurniture {
        uri: String,
        cell: [i32; 3],
        yaw: f32,
        blocks_walk: bool,
    },
    PromoteCitizen {
        citizen_id: u32,
        request: crate::PromotionRequest,
    },
    SetCitizenRace {
        citizen_id: u32,
        race_idx: u8,
    },
    //客户端提交所见选项，下一项由房主按装备序号决定。
    CycleArrows {
        citizen_id: u32,
        accessory: crate::ResourceId,
        from: sh_assets::vanilla::jobs::ArrowMode,
    },
    RenameCitizen { citizen_id: u32, name: String },
    //收起当前城镇部署的魔像，返还原有种类的实物。
    UndeployGolem { citizen_id: u32 },
    RenameBuilding { site_id: u32, name: String },
    TeleportCitizen { citizen_id: u32, cell: [i32; 3] },
    SetEquipmentRole { citizen_id: u32, role: u8 },
    DeployPavise { citizen_id: u32, deploy: bool },
    //只提交款式，货源、品质和穿戴资格由房主决定。空值恢复自动换装。
    SelectGear { citizen_id: u32, slot: crate::GearSlot, kind: Option<crate::ResourceId> },
    SetCitizenOutfit {
        citizen_id: u32,
        outfit_idx: u8,
    },
    OpenLoot { id: u32 },
    SetTownWorkEnabled {
        flags: crate::WorkOrderFlags,
    },
    SetWorkingFor {
        citizen_id: Option<u32>,
        employer: PlayerId,
    },
    SetCitizenWorkOrders {
        citizen_id: u32,
        haul: bool,
        mine: bool,
        build: bool,
        job: bool,
    },
    EnqueueCraft {
        job_idx: usize,
        recipe_id: String,
        maintain: bool,
        count: u32,
    },
    //设置单张工单的暂停状态，不影响同城其他订单或已接手的批次。
    SetCraftOrderPaused {
        job_idx: usize,
        order_id: u32,
        paused: bool,
    },
    CraftQueueOp {
        job_idx: usize,
        op: u8,
        order_id: u32,
    },
    ToggleTownAlert,
    SetGameSpeed {
        paused: bool,
        time_scale: f32,
    },
    SetTimeOfDay {
        hour: f32,
    },
    SetSeason {
        season_idx: u8,
    },
    SetWeather {
        weather_idx: u8,
    },
    SendChat {
        text: String,
    },
    SendSignalPing {
        pos: [f32; 3],
    },
    SendTradeOffer {
        to_player: PlayerId,
        offered_items: Vec<(String, u32)>,
        offered_gold: u32,
        requested_items: Vec<(String, u32)>,
        requested_gold: u32,
    },
    RespondTradeOffer {
        trade_id: u32,
        accept: bool,
    },
    HostManagePlayer {
        target_player: PlayerId,
        action: HostPlayerAction,
    },
    UpdateMpSettings(MultiplayerSettings),
    AssignPartyMember {
        citizen_id: u32,
        party_idx: Option<u8>,
    },
    SetPartyOrder {
        party_idx: u8,
        citizen_id: Option<u32>,
        target_id: Option<u32>,
        order_kind: u8,
        target_pos: [f32; 3],
    },
    //目标位置由房主按营地及构件编号解析。
    AttackCamp {
        party_idx: u8,
        citizen_id: Option<u32>,
        camp_id: u32,
        part: Option<usize>,
    },
    AcceptImmigration {
        day: u32,
        accept: bool,
    },
    //房主按发送方所属城镇检查偏好额度和商人标识。
    SetMarketPreference { choice: crate::shop::MarketChoice },
    SetShopOpen {
        trader_id: u32,
        open: bool,
    },
    ShopTransaction {
        trader_id: u32,
        is_buy: bool,
        item_key: String,
        count: u32,
    },
    UpgradeTownTier,
    FoundTown { name: String, path_id: u8 },
    ChooseTownUpgradePath {
        target_tier: u8,
        path_id: u8,
    },
    GloryChallenge { abandon: bool },
    SummonAllies { workers: bool },
    Incubate { furniture_id: u32, cancel: bool },
    OpenExpedition { furniture_id: u32 },
    DispatchAmberstone { quest_id: u32, citizen_ids: Vec<u32> },
    SetTownPreferences { preferences: crate::quests::TownPreferences },
    QuestStorage { quest_id: u32, enabled: bool, empty: bool },
    CompleteQuest {
        quest_id: u32,
    },
    AbandonQuest {
        quest_id: u32,
    },
    MarkBulletinShown { bulletin_id: u32 },
    HandleBulletin { bulletin_id: u32 },
    ResolveBulletin {
        bulletin_id: u32,
        choice_idx: u8,
    },
    SummonRaidWave,
    SummonTrader { stall_id: u32 },
    BuyFromShelf { id: u32, kind: crate::ResourceId, quality: crate::storage::ItemQuality, quantity: u16 },
    SummonTitan { furniture_id: u32 },
    FireTitanSlayer,
    StartBuildingConstruction {
        site_id: u32,
        auto_queue: bool,
    },
    SubtractMiningVolume {
        min: [i32; 3],
        max: [i32; 3],
    },
    PlaceBlueprint {
        replace: Option<u32>,
        bp: Box<BlueprintPayload>,
        origin: [i32; 3],
        mode: BlueprintMode,
    },
    PlaceStandaloneFurniture {
        source: Option<crate::installation::StockSelection>,
        uri: String,
        cell: [i32; 3],
        end: [i32; 3],
        yaw: f32,
        instant: bool,
    },
    CancelPlacement {
        furniture_id: u32,
    },
    PlaceGuestCamp {
        cell: [i32; 3],
        loadout_key: String,
        members: Vec<crate::embark::GuestMember>,
        turns: u8,
    },
    PlaceCampBanner {
        cell: [i32; 3],
        banner_style: u8,
        turns: u8,
    },
    MoveCampProp {
        id: u32,
        cell: [i32; 3],
        turns: u8,
    },
    RotateCampProp {
        id: u32,
        left: bool,
    },
    //操作 1 拆除，2 补当前工地，3 合并本城在建工程补单。数量由房主计算。
    BuildingControl {
        site_id: u32,
        op: u8,
    },
    FurnitureControl {
        furniture_id: u32,
        op: u8,
        cell: [i32; 3],
        yaw: f32,
        target_id: u32,
    },
    HarvestNodeControl {
        node_id: u32,
        mark: bool,
    },
    UprootPlant { node_id: u32 },
    ClearHarvestNode { node_id: u32 },
    MovePlant { node_id: u32, cell: [i32; 3], yaw: f32 },
    ReleasePet { animal_id: u32 },
    AllowTaming { citizen_id: u32, enabled: bool },
    AllowTraining { citizen_id: u32, enabled: bool },
    ChooseTitle { citizen_id: u32, choice: crate::titles::Choice },
    Activity { furniture_id: u32, order: crate::activities::Order },
    ExtendFixture { furniture_id: u32, axis: u8, length: u8 },
    Planter { furniture_id: u32, order: crate::planters::PlanterOrder },
    RenamePet { animal_id: u32, name: String },
    SetZoneConfig {
        zone_kind: u8,
        zone_id: u32,
        mask: u64,
        sub_opt: u16,
        crop_key: Option<String>,
        delete: bool,
    },
    CraftQueuePlaceAt {
        job_idx: usize,
        order_id: u32,
        target_id: u32,
    },
    //按明确的目标状态提交，网络重复送达时不会反向切换。
    SetRescue {
        citizen_id: u32,
        requested: bool,
    },
    SetAutoRescue {
        enabled: bool,
    },
    UseCropSeed {
        item_key: String,
        source: crate::installation::StockSelection,
    },
    UseRecipeScroll {
        item_key: String,
        source: crate::installation::StockSelection,
    },
    SearchFind { id: u32, reveal: bool },
    Alter { id: u32, order: Option<u16> },
    Recycle { id: u32, item: sh_assets::defs::ResourceId },
    //外观药水只允许发令玩家选择本城的一名居民，放弃时清除待选状态。
    ChangeAppearance { citizen_id: Option<u32> },
    //城镇概览按库存取一瓶，地图和箱柜必须精确匹配所选货物。
    UseTownTonic {
        item_key: String,
        source: crate::TonicSource,
    },
    //只在房主重新计算后与玩家确认的工单一致时才整组入队。
    ConfirmCraftPlan {
        request: crate::CraftRequest,
        confirmed: Vec<crate::PlannedCraft>,
    },
    ForageRect { a: [i32; 2], b: [i32; 2], floor_y: i32 },
    //提交包含当前箱的完整名单，空名单只让当前箱退出。
    LinkStorage { anchor: u32, members: Vec<u32> },
}

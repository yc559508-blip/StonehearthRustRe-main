use sh_assets::i18n::{self as lang, ExpectText as _};
use glam::{IVec3, Vec3};
use sh_assets::defs::{CropId, ResourceCatalog, ResourceCategory, ResourceId};

use crate::storage::ItemQuality;
use sh_assets::palette::Season;

use crate::jobs::JobId;

//采集点保留原生种类，群系实体按编号读取产物，并保存转向后的占地。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum HarvestKind {
    OakTree(u8),
    BerryBush,
    Boulder { species: u16, collision: Option<[i16; 6]> },
    Silkweed,
    GiftBerry,
    Sugarbell,
    EvilRoot,
    Bramble(u8),
    Flora { species: u16, tree: bool, collision: Option<[i16; 6]> },
}

impl HarvestKind {
    //自然资源和地标都按落地方向旋转占地。
    pub(crate) fn flora(species: u16, flora: &sh_assets::vanilla::landmarks::LandmarkFlora, yaw: f32) -> Self {
        let angle = (yaw / std::f32::consts::FRAC_PI_2).round() as i32;
        let collision = flora.collision[angle.rem_euclid(4) as usize];
        if flora.pickaxe { return Self::Boulder { species, collision }; }
        Self::Flora { species, tree: flora.tree, collision }
    }

    //砍伐、风暴、成就和伐木音效共用树木分类。
    pub fn is_tree(self) -> bool {
        matches!(self, Self::OakTree(_) | Self::Flora { tree: true, .. })
    }

    //低矮植株沿地块四向生长，保留模型底面与世界网格的对齐。
    pub fn map_yaw(self, yaw: f32) -> f32 {
        if matches!(self, Self::BerryBush | Self::GiftBerry | Self::Sugarbell | Self::Silkweed) {
            let quarter = std::f32::consts::FRAC_PI_2;
            ((yaw / quarter).round() as i32).rem_euclid(4) as f32 * quarter
        } else { yaw }
    }

    //同一资源族的变体同时决定场景模型和采集产物。
    pub fn landscape_index(self) -> usize { match self {
        Self::OakTree(i) => usize::from(i % 3), Self::BerryBush => 3, Self::Silkweed => 4,
        Self::Sugarbell => 5, Self::GiftBerry => 6,
        Self::EvilRoot => 7, Self::Bramble(i) => 8 + i as usize,
        Self::Flora { species, .. } | Self::Boulder { species, .. } => usize::from(species),
    } }

    //查找当前群系中该采集点对应的实体。
    pub fn landscape(self, resources: &ResourceCatalog, biome: sh_assets::palette::BiomeKind) -> Option<&sh_assets::vanilla::landscape_entities::LandscapeEntity> {
        let data = resources.vanilla.as_ref()?;
        if let Self::Flora { species, .. } | Self::Boulder { species, .. } = self {
            return data.landmarks.flora.get(usize::from(species)).map(|f| &f.node);
        }
        data.landscape_entities[biome.slot as usize].get(self.landscape_index())?.as_ref()
    }

    //没有名称定义时按采集类型显示。
    pub fn label(self) -> &'static str {
        match self {
            HarvestKind::OakTree(_) => lang::tr("sim.resources.oaks"),
            HarvestKind::BerryBush | HarvestKind::GiftBerry => lang::tr("sim.resources.berries"),
            HarvestKind::Sugarbell => lang::tr("sim.resources.sugar_bell_bushes"),
            Self::EvilRoot => lang::tr("sim.resources.root_evil"),
            Self::Bramble(0) => lang::tr("sim.resources.rotating_thorns"),
            Self::Bramble(1 | 2) => lang::tr("sim.resources.corrupted_thorns"),
            Self::Bramble(_) => lang::tr("sim.resources.corrupt_thorns"),
            HarvestKind::Boulder { .. } => lang::tr("sim.resources.rock_pile"),
            HarvestKind::Silkweed => lang::tr("sim.resources.silk_grass"),
            Self::Flora { tree, .. } => if tree { lang::tr("sim.resources.trees") } else { lang::tr("sim.resources.plant") },
        }
    }

    //脚本查询用的采集分类键。
    pub fn key(self) -> &'static str {
        match self {
            HarvestKind::OakTree(_) => "oak_tree",
            HarvestKind::BerryBush | HarvestKind::GiftBerry => "berry_bush",
            HarvestKind::Sugarbell => "sugarbell",
            Self::EvilRoot => "root_of_evil",
            Self::Bramble(_) => "bramble",
            HarvestKind::Boulder { .. } => "boulder",
            HarvestKind::Silkweed => "silkweed",
            Self::Flora { tree, .. } => if tree { "tree" } else { "plant" },
        }
    }

    //邪根和荆棘只产生清除想法，没有物资掉落。
    pub fn drop_resource(self, catalog: &ResourceCatalog, biome: sh_assets::palette::BiomeKind) -> Option<ResourceId> {
        if let Some(id) = self.landscape(catalog, biome).and_then(|p| p.harvest) { return Some(id); }
        Some(match self {
            Self::OakTree(_) => catalog.wood,
            Self::BerryBush | Self::GiftBerry => catalog.berry,
            Self::Sugarbell => catalog.find("stonehearth:food:sugar:sugarbell_basket").expect_text("sim.resources.unregistered_sugar_bell_collection"),
            Self::Silkweed => catalog.fiber,
            Self::EvilRoot | Self::Bramble(_) | Self::Flora { .. } | Self::Boulder { .. } => return None,
        })
    }

    //工坊定位和派工同时考虑固定产物及掉落表保证发放的物品。
    pub fn harvest_products(self, catalog: &ResourceCatalog, biome: sh_assets::palette::BiomeKind)
        -> impl Iterator<Item = ResourceId> + '_ {
        let products = self.landscape(catalog, biome).map_or(&[][..], |p| p.guaranteed.as_slice());
        let single = if products.is_empty() { self.drop_resource(catalog, biome) } else { None };
        products.iter().copied().chain(single)
    }

    //每次完整动作消耗一次耐久，场景实体的耐久由群系定义。
    pub fn durability_in(self, catalog: &ResourceCatalog, biome: sh_assets::palette::BiomeKind) -> f32 {
        if let Some(ent) = self.landscape(catalog, biome) {
            return ent.durability as f32;
        }
        self.base_durability() as f32
    }

    //剧情植物和未挂载群系数据时使用的基础耐久。
    pub(crate) fn base_durability(self) -> usize {
        match self {
            HarvestKind::OakTree(0) => 15,
            HarvestKind::OakTree(1) => 9,
            HarvestKind::OakTree(_) => 12,
            HarvestKind::BerryBush | HarvestKind::GiftBerry | HarvestKind::Sugarbell => 1,
            HarvestKind::Silkweed => 1,
            Self::EvilRoot => 3,
            Self::Bramble(i) => if i >= 3 { 2 } else { 1 },
            Self::Flora { .. } | Self::Boulder { .. } => 1,
        }
    }

    //读取群系的基础再生时间，浮动时长在植株生成时单独抽取。
    pub fn regrow_duration_in(self, catalog: &ResourceCatalog, biome: sh_assets::palette::BiomeKind) -> Option<f32> {
        if let Some(hours) = self.landscape(catalog, biome).and_then(|e| e.renewal_hours) {
            return Some(hours * crate::calendar::SIM_SECONDS_PER_HOUR);
        }
        self.regrow_duration()
    }

    //未挂载群系数据时，普通可再生植株的基础周期为二十二小时。
    pub fn regrow_duration(self) -> Option<f32> {
        match self {
            HarvestKind::BerryBush | HarvestKind::GiftBerry | HarvestKind::Sugarbell | HarvestKind::Silkweed => Some(22.0 * crate::calendar::SIM_SECONDS_PER_HOUR),
            _ => None,
        }
    }

    //碰撞范围使用半开区间，低矮草本不阻挡行走。
    pub fn collision_offsets(self) -> Option<(IVec3, IVec3)> {
        match self {
            //树干和通行只占三格宽，树冠悬空部分不再扩大整棵树的碰撞体。
            HarvestKind::OakTree(_) => Some((IVec3::new(-1, 0, -1), IVec3::new(2, 8, 2))),
            HarvestKind::BerryBush | HarvestKind::GiftBerry => Some((IVec3::new(-1, 0, -1), IVec3::new(1, 2, 1))),
            HarvestKind::Sugarbell | HarvestKind::Silkweed | Self::EvilRoot | Self::Bramble(_) => None,
            Self::Flora { collision, .. } | Self::Boulder { collision, .. } => collision.map(|b| {
                let [x, y, z, u, v, w] = b.map(i32::from);
                (IVec3::new(x, y, z), IVec3::new(u, v, w))
            }),
        }
    }

    //林木、邪根和荆棘使用挥斧动作。
    pub fn uses_chop_anim(self) -> bool {
        self.is_tree() || matches!(self, Self::EvilRoot | Self::Bramble(_))
    }

    //开采石堆使用矿镐。
    pub fn uses_pickaxe(self) -> bool {
        matches!(self, HarvestKind::Boulder { .. })
    }
}

//农田撤销时恢复原采摘指令，移栽则把整株定向交付到指定蓝图。
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) enum HarvestPlan {
    Farm { zone: u32, resume: bool },
    Transplant(u32),
}

//世界中的天然采集点及人工栽种的植株。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HarvestNode {
    pub id: u32,
    pub kind: HarvestKind,
    pub cell: IVec3,
    pub pos: Vec3,
    pub yaw: f32,
    pub scale: f32,
    pub durability: f32,
    pub renewal_period: Option<f32>,
    pub quality: ItemQuality,
    pub pollinated_until: u64,
    pub depleted: bool,
    pub regrow_timer: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) spread: Option<crate::vines::Spread>,
    pub planted_by: Option<u8>,
    pub harvest_owner: Option<u8>,
    pub uproot: bool,
    pub clear_permanently: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) plan: Option<HarvestPlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved_by: Option<u32>,
}

impl HarvestNode {
    //有指定去处的整株在离地前就已预约，不能算进工坊预计收货。
    pub fn transplant_target(&self) -> Option<u32> {
        if let Some(HarvestPlan::Transplant(id)) = self.plan { Some(id) } else { None }
    }

    //永久清除和收起整株不能越过其他城镇的种植归属或工作标记。
    pub fn can_clear(&self, owner: u8) -> bool {
        self.planted_by.is_none_or(|id| id == owner) && self.harvest_owner.is_none_or(|id| id == owner)
    }

    //野生植株可由任意城镇收起，人工栽种的植株只允许栽种者整株取走。
    pub fn transplant_item(&self, resources: &ResourceCatalog, biome: sh_assets::palette::BiomeKind, owner: u8) -> Option<ResourceId> {
        if !self.can_clear(owner) { return None; }
        self.kind.landscape(resources, biome)?.transplant
    }

    //采空的植株可以预订移栽，等再生后才收起，避免重放刷新果实。
    pub(crate) fn ready_for_work(&self) -> bool {
        !self.depleted || self.clear_permanently
    }

    //种子和幼芽占地但尚无产物，与等待再生的成熟植株分开判断。
    pub fn can_harvest(&self, resources: &ResourceCatalog) -> bool {
        if self.depleted { return false; }
        match self.kind {
            HarvestKind::Flora { species, .. } | HarvestKind::Boulder { species, .. } => resources.vanilla.as_ref()
                .is_some_and(|v| v.landmarks.flora[usize::from(species)].harvestable),
            _ => true,
        }
    }

    //计算该节点在世界网格中的碰撞半开区间
    pub fn collision_bounds(&self) -> Option<(IVec3, IVec3)> {
        self.kind
            .collision_offsets()
            .map(|(mn, mx)| (self.cell + mn, self.cell + mx))
    }
}

// 掉落在地或摆放在仓库里的资源实体
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DroppedItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component_id: Option<std::num::NonZeroU32>,
    pub id: u32,
    pub kind: ResourceId,
    pub quality: ItemQuality,
    pub maker: Option<u32>,
    pub food: crate::storage::FoodState,
    //拆除产生的建材余料按可砌格数保存，零表示整件。
    pub build_voxels: u16,
    pub cell: IVec3,
    pub pos: Vec3,
    pub stored_slot: Option<usize>,
    //野外采收的物资先归下达指令的城镇，入库后由仓区管理。
    pub harvest_owner: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved_by: Option<u32>,
    //拾取优先级标记归下令玩家，货物本身的归属不变。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loot_requested_by: Option<u8>,
    //待清除时用实物自身的实体编号锁定库存，接单后由工人持有预约。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clear_requested_by: Option<u8>,
    // 寻路失败后暂缓派发这件散货，给居民处理其他物资的机会
    pub(crate) haul_retry_at: f32,
}

impl DroppedItem {
    //离开地面货位时保留原件的全部属性。
    pub(crate) fn as_carried(&self) -> crate::storage::CarriedItem {
        crate::storage::CarriedItem {
            component_id: self.component_id, maker: self.maker, food: self.food, build_voxels: self.build_voxels,
            ..crate::storage::CarriedItem::new(self.kind, self.quality, 1)
        }
    }

    //散货只有在无人预约且重试间隔已到时才参与派工。
    pub(crate) fn ready_for_haul(&self, now: f32) -> bool {
        self.stored_slot.is_none() && self.reserved_by.is_none() && self.haul_retry_at <= now
    }
}

//堆场和箱柜使用同一组互斥的物资分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StockpileFilter {
    pub mask: u64,
}

impl Default for StockpileFilter {
    fn default() -> Self { Self { mask: u64::MAX } }
}

impl StockpileFilter {
    pub const LABELS: [&'static str; 15] = [
        "sim.resources.log", "sim.resources.stone", "sim.resources.food", "sim.resources.fiber", "sim.resources.clay", "sim.resources.ores_coal", "sim.resources.metal_inn", "sim.resources.fabric_leather",
        "sim.resources.herbal_pharmaceutical_products", "sim.resources.seeds_feed", "sim.resources.furniture_cabinets", "sim.resources.decorations", "sim.resources.equipment_tools", "sim.resources.precious", "sim.resources.other_products",
    ];

    //有仓储目录时直接使用编译好的分类位，未加载目录时按资源大类归组。
    pub fn class(kind: ResourceId, catalog: &ResourceCatalog) -> sh_assets::vanilla::MaterialMask {
        use sh_assets::vanilla::MaterialMask as M;
        let def = catalog.get(kind);
        if def.meta.stockpile_mask != 0 { return M(def.meta.stockpile_mask); }
        let tag = def.meta.material_mask.0;
        let groups = [
            (13, M::WEALTH | M::TROPHY), (12, M::TOOL | M::TALISMAN | M::WEAPON | M::ARMOR | M::SHIELD),
            (11, M::DECORATION), (10, M::FURNITURE | M::STORAGE | M::PORTAL), (9, M::SEED | M::ANIMAL_FEED),
            (8, M::HERB | M::HEALING_ITEM), (7, M::CLOTH | M::THREAD | M::LEATHER | M::PELT),
            (6, M::INGOT), (5, M::ORE | M::COAL), (4, M::CLAY | M::CLAY_BRICK),
            (2, M::FOOD | M::FOOD_CONTAINER | M::RAW_FOOD | M::PREPARED_FOOD),
            (3, M::FIBER), (0, M::WOOD), (1, M::STONE), (14, M::REFINED | M::GIZMO),
        ];
        let group = groups.iter().find(|(_, bits)| tag & bits != 0).map(|(i, _)| *i)
            .unwrap_or(match def.category {
                ResourceCategory::Wood => 0, ResourceCategory::Stone => 1,
                ResourceCategory::Food => 2, ResourceCategory::Fiber => 3, ResourceCategory::Other => 14,
            });
        M(1u64 << group)
    }

    //判断该分类是否允许入库。
    pub fn accepts(self, kind: ResourceId, catalog: &ResourceCatalog) -> bool {
        self.mask == u64::MAX || self.mask & Self::class(kind, catalog).0 != 0
    }
}
// 独立的仓储堆场区域实体（每块区域拥有独立名称、过滤规则与占地格）
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StockpileZone {
    pub owner: u8,
    pub id: u32,
    pub name: String,
    pub filter: StockpileFilter,
}

// 仓储堆场的单个可堆放格子
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StockpileSlot {
    pub zone_id: u32,
    pub cell: IVec3,
    pub occupied_by: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved_by: Option<u32>,
}

impl StockpileSlot {
    #[inline]
    pub fn is_available(&self) -> bool {
        self.occupied_by.is_none() && self.reserved_by.is_none()
    }
}

//按资源编号统计城镇库存。
#[derive(Debug, Clone, Default)]
pub struct TownInventory {
    pub counts: Vec<usize>,
    pub wood: usize,
    pub stone: usize,
    pub fiber: usize,
    pub total_food: usize,
}

impl TownInventory {
    pub fn new(resource_count: usize) -> Self {
        Self {
            counts: vec![0; resource_count],
            wood: 0,
            stone: 0,
            fiber: 0,
            total_food: 0,
        }
    }

    //按实体件数统计材料，食物总量按可食用份数统计。
    pub fn add(&mut self, id: ResourceId, catalog: &ResourceCatalog, count: usize, portions: usize) {
        let idx = id.0 as usize;
        if idx < self.counts.len() {
            self.counts[idx] += count;
        }
        match catalog.get(id).category {
            ResourceCategory::Wood => self.wood += count,
            ResourceCategory::Stone => self.stone += count,
            ResourceCategory::Fiber => self.fiber += count,
            ResourceCategory::Food => self.total_food += portions,
            ResourceCategory::Other => {}
        }
    }

    pub fn count(&self, id: ResourceId) -> usize {
        self.counts.get(id.0 as usize).copied().unwrap_or(0)
    }

    pub fn total_food(&self) -> usize {
        self.total_food
    }
}

//模拟结算时产生一次，房主及客机用相同的世界坐标播放。
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub enum CombatEffect {
    Attack { from: Vec3, to: Vec3, ranged: bool },
    MonsterAttack { from: Vec3, to: Vec3, kind: crate::combat::MonsterKind },
    Cast { from: Vec3, to: Vec3 },
    Impact { pos: Vec3 },
    Block { pos: Vec3, citizen: bool },
    Parry { pos: Vec3, citizen: bool },
    Dodge { pos: Vec3, citizen: bool },
    Cleave { pos: Vec3 },
    TauntShout { pos: Vec3, radius: f32 },
    FireHit { pos: Vec3 },
    SlowHit { pos: Vec3 },
    Heal { pos: Vec3 },
    TurretFire { from: Vec3, to: Vec3 },
    TrapTrigger { pos: Vec3 },
    Defeat { pos: Vec3, actor: Option<u32> },
    //地形和建筑传递表面接触点，角色受击传递实体原点。
    SurfaceImpact { pos: Vec3 },
}

impl CombatEffect {
    //角色坐标位于脚底，火花相对躯干的偏移由客户端效果轨道指定。
    pub fn body_impact(feet: Vec3) -> Self {
        Self::Impact { pos: feet }
    }

    //取效果所在位置，用于联机视野过滤。
    pub fn origin(self) -> Vec3 {
        match self {
            Self::Attack { from, .. }
            | Self::MonsterAttack { from, .. }
            | Self::Cast { from, .. }
            | Self::TurretFire { from, .. } => from,
            Self::Impact { pos }
            | Self::SurfaceImpact { pos }
            | Self::Block { pos, .. }
            | Self::Parry { pos, .. }
            | Self::Dodge { pos, .. }
            | Self::Cleave { pos }
            | Self::TauntShout { pos, .. }
            | Self::FireHit { pos }
            | Self::SlowHit { pos }
            | Self::Heal { pos }
            | Self::TrapTrigger { pos }
            | Self::Defeat { pos, .. } => pos,
        }
    }
}

//模拟层向客户端与模组发出的语义事件。
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub enum SimEvent {
    HarvestHit { pos: Vec3, yaw: f32, citizen_id: u32, pickaxe: bool },
    HarvestComplete { owner: u8, pos: Vec3, kind: HarvestKind, berry_sound: bool },
    ItemPickedUp { pos: Vec3 },
    ItemDelivered { pos: Vec3, kind: ResourceId, animated: bool },
    TerrainDug { pos: Vec3 },
    Waterfall { pos: Vec3, drop: f32, mass: u8 },
    StockpileCreated { owner: u8, zone_id: Option<u32> },
    FarmCreated { owner: u8, zone_id: Option<u32> },
    AnimalZoneCreated { owner: u8, zone_id: Option<u32>, pasture: bool },
    FarmHoeSwing { pos: Vec3, yaw: f32, race: crate::CitizenRace, same_cell: bool },
    FarmSoilTilled { pos: Vec3 },
    FarmCropPlanted { pos: Vec3, crop: CropId },
    FarmCropGrown { owner: u8, pos: Vec3, crop: CropId, mature: bool },
    FarmWaterChanged { owner: u8, zone: u32, pos: Vec3, volume: u32, flooded: u32 },
    FarmCropHarvested { pos: Vec3, crop: CropId, owner: u8, citizen_id: u32 },
    //记录落锤时的朝向和轨道起点，消息到达时居民可能已转身或离开。
    BuildHammerHit { pos: Vec3, yaw: f32, at: f32, is_stone: bool },
    GoblinWork { pos: Vec3, yaw: f32 },
    GoblinDeparted { pos: Vec3 },
    ScaffoldChanged { pos: Vec3 },
    FurnitureBuilt { pos: Vec3, owner: u8, furniture_id: u32 },
    BuildingPlaced { site_id: u32, pos: Vec3, owner: u8 },
    BuildingCompleted { pos: Vec3, owner: u8, site_id: u32 },
    BuildingCelebration { pos: Vec3 },
    BuildingDemolished { pos: Vec3 },
    //同一分区共用中心，偏移以半格为单位。各段一起按中心位置裁剪和发送。
    BuildingDebris { pos: Vec3, first: bool, offset: [i16; 3], size: [u8; 3], color: [f32; 3] },
    SupportRemoved { pos: Vec3 },
    ObjectDestroyed { pos: Vec3 },
    ShelfSale { pos: Vec3 },
    TravelerDeparted { pos: Vec3 },
    CitizenEmote { pos: Vec3, citizen_id: u32, action: crate::AnimState },
    Teleported { citizen_id: u32, from: Vec3, to: Vec3 },
    SeasonChanged { season: Season },
    DayPhaseChanged { is_night: bool },
    CitizenPromoted { pos: Vec3, job: JobId, owner: u8, citizen_id: u32, level: u8 },
    ModWorkFinished { slot: usize, pos: Vec3, job: JobId, owner: u8, citizen_id: u32, level: u8 },
    CitizenDispatch { pos: Vec3 },
    GolemUndeployed { pos: Vec3 },
    DragonDeparture { pos: Vec3 },
    CryptGuards { pos: Vec3 },
    UndeadDissolve { pos: Vec3 },
    StoryArrival { pos: Vec3 },
    JackoTransformed { pos: Vec3 },
    JackoSwipe { pos: Vec3, sound: u64 },
    CitizenLevelUp { citizen_id: u32, pos: Vec3, level: u8, owner: u8, job: JobId },
    GearEquipped { owner: u8, citizen_id: u32, kind: sh_assets::defs::ResourceId, pos: Vec3 },
    ItemCrafted { pos: Vec3, job: JobId, owner: u8, citizen_id: u32, level: u8, product: Option<(u32, ResourceId)> },
    TerrainPatchSpawn { pos: Vec3 },
    TonicUsed { pos: Vec3, kind: u8 },
    ConditionEffect { pos: Vec3, effect: usize },
    TownAlertToggled { owner: u8, active: bool },
    Combat(CombatEffect),
    //从动作第一帧播放机关自己的声音与粒子。
    GizmoAction { kind: sh_assets::defs::ResourceId, pos: Vec3, yaw: f32 },
    //每次出手单独记录起点，客户端可能一次收到多步模拟结果。
    FlightStart { id: u32, pos: Vec3, at: f32 },
    //只记录方向变化的端点，倍速和联机都能沿实际飞过的折线采样。
    FlightTurn { id: u32, pos: Vec3, at: f32 },
    //快照不再包含已到达的实体，保留末段位置与步内结束时间供画面插值。
    FlightEnd { id: u32, kind: crate::ProjectileKind, contact: bool, launched_at: f32, from: Vec3, from_at: f32, pos: Vec3, at: f32 },
    //火花、格挡与受击声在显示时间抵达接触点时一起播放。
    FlightImpact { at: f32, effect: CombatEffect },
    SignalPing { pos: Vec3, color_rgb: [u8; 3] },
    WeatherChanged { weather_idx: u8 },
    LightningStrike { pos: Vec3, corrupted: bool, ground: bool, alternate: bool },
    VictoryFireworks { pos: Vec3 },
    TownUpgradeEffect { pos: Vec3, effect: usize },
    MarketStall { pos: Vec3, effect: u8 },
    AlterEffect { pos: Vec3, effect: u16 },
    TitanDissolved { pos: Vec3 },
    TentacleClose { pos: Vec3 },
    TentacleDeath { pos: Vec3, vanished: bool },
    TitanRelic { pos: Vec3, slayer: bool },
    TitanWardPulse { pos: Vec3, kind: ResourceId, hit: bool },
    TownTierUp { pos: Vec3, owner: u8, tier: u8 },
    HearthBlessed { pos: Vec3 },
    BannerPlaced { pos: Vec3, owner: u8 },
    QuestAccepted { quest_id: u32, pos: Vec3, owner: u8 },
    QuestCompleted { quest_id: u32, pos: Vec3, is_epic: bool, owner: u8 },
    QuestFailed { quest_id: u32, owner: u8 },
    ShopTraded { owner: u8, bought: bool, success: bool, trader: u32, item: Option<ResourceId>, units: u32, gold: u32 },
    TitanSummoned { pos: Vec3, slayer: bool },
    ChatReceived,
    AnimalRenewed { pos: Vec3 },
    TrapperWork { pos: Vec3, armed: bool },
    CropSeedUsed { owner: u8, crop: CropId, success: bool },
    TownTonicResult { owner: u8, item: ResourceId, success: bool },
    FarmChangeRejected { owner: u8, zone_id: u32, reason: crate::farming::FarmChangeError },
    ClericHealed { owner: u8, citizen_id: u32, pos: Vec3, aura: bool, amount: f32 },
    EnemyHealed { id: u32, pos: Vec3, amount: f32 },
    ClericPulse { pos: Vec3 },
    SummonStonePlaced { pos: Vec3 },
    MedicineUsed { pos: Vec3, downed: bool, amount: f32 },
    UndeadInfection { citizen_id: u32, pos: Vec3 },
    TrapHarvest { pos: Vec3 },
}

impl SimEvent {
    //本地活动按摄像机范围转发，全城通知由各客户端处理一次。
    pub fn position(self) -> Option<Vec3> {
        match self {
            Self::Combat(effect) | Self::FlightImpact { effect, .. } => Some(effect.origin()),
            Self::HarvestHit { pos, .. } | Self::HarvestComplete { pos, .. }
            | Self::ItemPickedUp { pos } | Self::ItemDelivered { pos, .. } | Self::TerrainDug { pos }
            | Self::GearEquipped { pos, .. } | Self::GizmoAction { pos, .. } | Self::Waterfall { pos, .. }
            | Self::FlightStart { pos, .. } | Self::FlightTurn { pos, .. } | Self::FlightEnd { pos, .. }
            | Self::FarmHoeSwing { pos, .. } | Self::FarmSoilTilled { pos } | Self::FarmCropPlanted { pos, .. }
            | Self::FarmCropGrown { pos, .. } | Self::FarmCropHarvested { pos, .. } | Self::BuildHammerHit { pos, .. }
            | Self::GoblinWork { pos, .. } | Self::GoblinDeparted { pos }
            | Self::ScaffoldChanged { pos } | Self::FurnitureBuilt { pos, .. } | Self::BuildingPlaced { pos, .. }
            | Self::BuildingCelebration { pos } | Self::BuildingDemolished { pos } | Self::BuildingDebris { pos, .. }
            | Self::CitizenEmote { pos, .. } | Self::Teleported { to: pos, .. } | Self::SupportRemoved { pos }
            | Self::ObjectDestroyed { pos }
            | Self::ShelfSale { pos } | Self::TravelerDeparted { pos }
            | Self::JackoTransformed { pos } | Self::JackoSwipe { pos, .. }
            | Self::CryptGuards { pos } | Self::UndeadDissolve { pos }
            | Self::DragonDeparture { pos } | Self::StoryArrival { pos }
            | Self::CitizenDispatch { pos } | Self::BuildingCompleted { pos, .. } | Self::CitizenPromoted { pos, .. } | Self::CitizenLevelUp { pos, .. }
            | Self::ClericHealed { pos, .. } | Self::EnemyHealed { pos, .. } | Self::UndeadInfection { pos, .. }
            | Self::ClericPulse { pos } | Self::SummonStonePlaced { pos }
            | Self::ModWorkFinished { pos, .. } | Self::ItemCrafted { pos, .. } | Self::MedicineUsed { pos, .. }
            | Self::TerrainPatchSpawn { pos }
            | Self::AnimalRenewed { pos } | Self::TrapperWork { pos, .. } | Self::TrapHarvest { pos } | Self::GolemUndeployed { pos }
            | Self::TonicUsed { pos, .. }
            | Self::ConditionEffect { pos, .. }
            | Self::TownTierUp { pos, .. } | Self::HearthBlessed { pos }
            | Self::TownUpgradeEffect { pos, .. } | Self::VictoryFireworks { pos } | Self::MarketStall { pos, .. }
            | Self::AlterEffect { pos, .. }
            | Self::BannerPlaced { pos, .. } | Self::TitanRelic { pos, .. } => Some(pos),
            _ => None,
        }
    }
}

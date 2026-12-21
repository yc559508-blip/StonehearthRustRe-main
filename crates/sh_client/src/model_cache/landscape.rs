use std::sync::Arc;
use sh_assets::{AssetDatabase, palette::{BiomeKind, Season}};
use sh_sim::{GameWorld, HarvestKind, HarvestNode};

use super::{GpuMesh, ModelCache, harvest_bucket};

//固定批次放当季外观，过渡期间只有模型不同的植株才会用到上一季批次。
pub(super) struct Landscape {
    key: Option<(BiomeKind, Season)>,
    meshes: Vec<Option<Arc<GpuMesh>>>,
    //与 meshes 同索引的源模型路径，拾取必须跟随当前实际显示的季节批次。
    paths: Vec<Option<String>>,
    previous: Vec<usize>,
    revision: u64,
    threshold: u32,
    seed: u32,
    progress: f32,
    colors: [[f32; 4]; 6],
}

impl Landscape {
    //切换地图前也保留各基础批次，供鼠标命中查询。
    pub(super) fn new(count: usize) -> Self {
        Self { key: None, meshes: vec![None; count], paths: vec![None; count], previous: (0..count).collect(),
            revision: 0, threshold: u32::MAX, seed: 0, progress: 0.0, colors: [[0.0; 4]; 6] }
    }

    //相同地图和实体在所有客户端使用同一切换时点，不消耗模拟随机数。
    fn batch(&self, node: &HarvestNode) -> usize {
        let base = harvest_bucket(node.kind, node.depleted);
        if self.threshold == u32::MAX || self.previous[base] == base { return base; }
        let mut x = (node.id ^ self.seed).wrapping_mul(0x9e37_79b9);
        x = (x ^ (x >> 16)).wrapping_mul(0x85eb_ca6b);
        if (x ^ (x >> 13)) <= self.threshold { base } else { self.previous[base] }
    }
}

//地形随刷新逐渐变色，树木只在夜间换叶，过渡结束时全部完成。
fn transition(world: &GameWorld, assets: &AssetDatabase) -> (f32, u32) {
    let c = &assets.vanilla.constants;
    let rules = c.season_transition;
    let start = assets.vanilla.ecology.biome(world.biome).season_config(world.season).start_day;
    let date = &world.calendar;
    let age = (date.day_in_year as f32 - start as f32) * 24.0 + date.hour;
    if age < 0.0 || age >= rules.duration { return (1.0, u32::MAX); }
    let elapsed = date.elapsed_days as f32 * 24.0 + date.hour - c.start_hour;
    let mut since = elapsed.rem_euclid(rules.interval);
    let progress = (age - since).max(0.0) / rules.duration;
    let hour = (date.hour - since).rem_euclid(24.0);
    if (c.sunrise_hour..c.sunset_hour).contains(&hour) {
        since += (((hour - c.sunrise_hour) / rules.interval).floor() + 1.0) * rules.interval;
    }
    (progress, ((age - since).max(0.0) / rules.duration * u32::MAX as f32) as u32)
}

impl ModelCache {
    //缓存两季模型的共享引用，普通帧只更新全图换季比例。
    pub fn sync_landscape(&mut self, device: &wgpu::Device, assets: &AssetDatabase, world: &GameWorld) {
        let (biome, season) = (world.biome, world.season);
        self.landscape.seed = world.world_seed;
        let (progress, threshold) = transition(world, assets);
        self.landscape.threshold = threshold;
        let last = Season::ALL[(season as usize + 3) % 4];
        if self.landscape.key != Some((biome, season)) || progress != self.landscape.progress {
            self.landscape.progress = progress;
            let from = assets.palette(biome, last);
            let to = assets.palette(biome, season);
            self.landscape.colors = sh_sim::VoxelMaterial::GRASSES.map(|mat| {
                let prev = mat.color_srgb(from);
                let next = mat.color_srgb(to);
                let rgb = std::array::from_fn(|i| {
                    (prev[i] as f32 * (1.0 - progress) + next[i] as f32 * progress).round() as u8
                });
                let [r, g, b] = sh_assets::color_map::srgb_to_linear(rgb);
                [r, g, b, 1.0]
            });
        }
        if self.landscape.key == Some((biome, season)) { return; }
        self.landscape.key = Some((biome, season));
        self.landscape.revision = self.landscape.revision.wrapping_add(1);
        self.landscape.meshes.truncate(self.harvest_models.len());
        self.landscape.paths.truncate(self.harvest_models.len());
        for i in 0..self.harvest_models.len() {
            let (kind, depleted) = self.harvest_models[i];
            let entity = kind.landscape(&assets.resources, biome);
            let path = |season| match kind {
                HarvestKind::EvilRoot => Some("stonehearth/entities/corruption/root_of_evil/root_of_evil.qb"),
                HarvestKind::Bramble(0) => Some("stonehearth/entities/corruption/bramble/sprout/bramble_sprout.qb"),
                HarvestKind::Bramble(1) => Some("stonehearth/entities/corruption/bramble/stem/bramble_stem_1.qb"),
                HarvestKind::Bramble(2) => Some("stonehearth/entities/corruption/bramble/stem/bramble_stem_2.qb"),
                HarvestKind::Bramble(3) => Some("stonehearth/entities/corruption/bramble/bramble_1.qb"),
                HarvestKind::Bramble(4) => Some("stonehearth/entities/corruption/bramble/bramble_2.qb"),
                _ => entity.and_then(|e| e.appearance(biome, season, depleted)),
            };
            let current = path(season);
            let previous = path(last);
            self.landscape.meshes[i] = current.and_then(|p| self.landscape_mesh(device, assets, p));
            self.landscape.paths[i] = current.map(str::to_owned);
            self.landscape.previous[i] = i;
            if previous != current && let Some(mesh) = previous.and_then(|p| self.landscape_mesh(device, assets, p)) {
                self.landscape.previous[i] = self.landscape.meshes.len();
                self.landscape.meshes.push(Some(mesh));
                self.landscape.paths.push(previous.map(str::to_owned));
            }
        }
    }

    //直接持有已上传网格，批次绘制无需再次按模型路径查表。
    fn landscape_mesh(&mut self, device: &wgpu::Device, assets: &AssetDatabase, path: &str) -> Option<Arc<GpuMesh>> {
        if !self.ensure_qb_mesh(device, assets, path) { return None; }
        self.entity_meshes[path].clone()
    }

    //只有群系或季节改变时才需要重算植株的空间边界。
    pub fn landscape_revision(&self) -> u64 { self.landscape.revision }

    //顶点按地层取色，无需在换季时重新生成地形网格。
    pub fn grass_colors(&self) -> [[f32; 4]; 6] { self.landscape.colors }

    //上一季和本季取并集，分批换叶时不重建空间索引。
    pub fn harvest_radius(&self, node: &HarvestNode) -> f32 {
        let index = harvest_bucket(node.kind, node.depleted);
        let radius = |i| {
            let mesh = self.harvest_batch_mesh(i);
            mesh.model_min.abs().max(mesh.model_max.abs()).length()
        };
        let previous = self.landscape.previous[index];
        let mut r = radius(index);
        if previous != index { r = r.max(radius(previous)); }
        r * node.scale
    }

    //选取与绘制使用同一棵树的换季进度。
    pub fn harvest_mesh(&self, node: &HarvestNode) -> &GpuMesh {
        self.harvest_batch_mesh(self.landscape.batch(node))
    }

    //返回绘制批次对应的源模型，拾取和可见模型共用同一季节过渡选择。
    pub fn harvest_path(&self, node: &HarvestNode) -> Option<&str> {
        self.landscape.paths.get(self.landscape.batch(node)).and_then(|path| path.as_deref())
    }

    //批次包含所有有可见差异的上季模型。
    pub fn harvest_batch_count(&self) -> usize { self.landscape.meshes.len() }

    //可见植株每帧只做整数索引与切换时点比较。
    pub fn harvest_batch(&self, node: &HarvestNode) -> usize { self.landscape.batch(node) }

    //当前批次可能是满株、采空或上季外观。
    pub fn harvest_batch_mesh(&self, index: usize) -> &GpuMesh {
        if let Some(mesh) = &self.landscape.meshes[index] { return mesh; }
        let (kind, depleted) = self.harvest_models[index];
        let season = self.landscape.key.map_or(Season::Summer, |(_, season)| season);
        self.base_harvest_mesh(kind, depleted, season)
    }
}

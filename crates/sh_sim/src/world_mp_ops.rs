use sh_assets::i18n as lang;
use glam::{IVec2, IVec3, Vec3};

use crate::crafting::CraftOrderMode;
use crate::ecology::{BulletinKind, CritterKind, LivestockKind, WeatherKind};
use crate::embark::{EmbarkConfig, KingdomKind};
use crate::entity::{CitizenRace, CitizenTask, OutfitStyle};
use crate::jobs::{JobId, WorkOrderFlags};
use crate::multiplayer::{
    ChatMessage, ConnectedPlayer, HostPlayerAction, MAX_CHAT_HISTORY_SIZE, MAX_CHAT_MESSAGE_SIZE,
    MAX_SIGNAL_EFFECT_SECS, MapSignalPing, PLAYER_COLORS, PlayerCommand, PlayerId,
};
use crate::resources::SimEvent;
use crate::voxel_world::VoxelMaterial;
use crate::world::GameWorld;

impl GameWorld {
    //刷新在线玩家的城镇人口、净值与等级，同步结清本步材料消耗。
    pub fn refresh_player_summaries(&mut self) {
        let scores = self.town_scores();
        self.ledger.reconciled();
        let mut notices = Vec::new();
        let mut population = [0u32; 256];
        for c in &self.citizens { if c.race != CitizenRace::Construct { population[c.owner as usize] += 1; } }
        let tier = self.town_progression.tier;
        for p in &mut self.players {
            let pid = p.player_id;
            let town = &mut self.towns[pid as usize];
            let was_full = town.inventory_full();
            town.scores = scores[pid as usize];
            p.net_worth = town.scores.net_worth();
            p.citizen_count = population[pid as usize];
            town.peak_population = town.peak_population.max(p.citizen_count);
            if was_full && !town.inventory_full() {
                self.farm_requests[pid as usize] = true;
                self.job_requests[pid as usize].insert(JobId::Trapper);
            }
            //只有从未满转为已满时弹窗，反复腾挪货物时一天内不重复打扰。
            if p.is_camp_placed && !was_full && town.inventory_full()
                && town.last_full_notice.is_none_or(|t| self.sim_time - t > 24.0 * crate::calendar::SIM_SECONDS_PER_HOUR)
            {
                town.last_full_notice = Some(self.sim_time);
                notices.push((pid, town.inventory_capacity()));
            }
            if pid == 0 {
                p.town_name = self.town_name.clone();
                p.gold = self.gold;
                p.town_tier = tier;
                p.camp_center = self.camp_center.to_array();
            }
        }
        for (owner, cap) in notices {
            self.push_bulletin(
                BulletinKind::Info, "i18n(sim.world_mp_ops.town_stock_full)".to_owned(),
                lang::message("sim.world_mp_ops.inventory_achieved_resident_stop_collecting", &[format_args!("{cap}")]),
                None, Vec::new(),
            );
            self.bulletins[0].recipient = Some(owner);
            self.bulletins[0].expires_at = Some(self.sim_time + 2.0 * crate::calendar::SIM_SECONDS_PER_HOUR);
        }
    }

    //独立服保留零号城镇参与模拟，房间成员只列出真人。
    pub fn room_players(&self) -> impl Iterator<Item = &ConnectedPlayer> {
        self.players.iter().filter(|p| !self.mp_settings.dedicated || !p.is_host)
    }

    //离线城镇保留编号，不计入在线人数。
    pub fn online_player_count(&self) -> usize {
        self.room_players().filter(|p| p.online).count()
    }

    //重连沿用原城镇，首次加入只为选址镜头推荐一块陆地。
    pub fn add_remote_player(
        &mut self,
        display_name: String,
        town_name: String,
        kingdom: KingdomKind,
        kingdom_profile: Option<u8>,
    ) -> Option<PlayerId> {
        if self.mp_settings.player_limit().is_some_and(|n| self.online_player_count() >= n as usize) {
            return None;
        }
        if let Some(existing) = self
            .players
            .iter_mut()
            .find(|p| !p.is_host && !p.online && p.display_name == display_name)
        {
            existing.online = true;
            existing.rtt_ms = 0;
            let pid = existing.player_id;
            let town = existing.town_name.clone();
            self.push_chat(0, lang::trf("sim.world_mp_ops.reconnected", &[format_args!("{display_name}"), format_args!("{town}")]));
            self.refresh_player_summaries();
            return Some(pid);
        }

        let mut used = crate::PlayerSet::default();
        for p in &self.players { used.insert(p.player_id); }
        let last = if self.mp_settings.dedicated { PlayerId::MAX } else { crate::MAX_MULTIPLAYER_PLAYERS - 1 };
        let pid = (1..=last).find(|&id| !used.contains(id))?;

        let angle = (pid as f32) * 0.92 + 0.4;
        let radius = 38.0 + (pid as f32) * 5.0;
        let base_cx = (self.camp_center.x + angle.cos() * radius)
            .clamp(28.0, (self.terrain.size_x() - 28) as f32) as i32;
        let base_cz = (self.camp_center.z + angle.sin() * radius)
            .clamp(28.0, (self.terrain.size_z() - 28) as f32) as i32;
        //沿螺旋向外寻找干燥且可行走的陆地。
        let (mut cx, mut cz, mut cy) = (
            base_cx,
            base_cz,
            self.terrain.surface_y(base_cx, base_cz).unwrap_or(self.terrain.water_level + 2) + 1,
        );
        'find_land: for r in 0..=28i32 {
            for dz in -r..=r {
                for dx in -r..=r {
                    if dx.abs().max(dz.abs()) != r { continue; }
                    let tx = (base_cx + dx).clamp(24, self.terrain.size_x() - 25);
                    let tz = (base_cz + dz).clamp(24, self.terrain.size_z() - 25);
                    if let Some(sy) = self.terrain.surface_y(tx, tz)
                        && sy > self.terrain.water_level + 1
                        && self.terrain.is_walkable(tx, sy + 1, tz)
                    {
                        cx = tx;
                        cz = tz;
                        cy = sy + 1;
                        break 'find_land;
                    }
                }
            }
        }
        let camp = Vec3::new(cx as f32 + 0.5, cy as f32, cz as f32 + 0.5);
        let kidx = KingdomKind::ALL.iter().position(|k| *k == kingdom).unwrap_or(0) as u8;
        let color = PLAYER_COLORS[(pid as usize) % PLAYER_COLORS.len()];

        self.players.push(ConnectedPlayer {
            player_id: pid,
            display_name: display_name.clone(),
            town_name: town_name.clone(),
            kingdom_idx: kidx,
            kingdom_profile,
            color_rgb: color,
            online: true,
            is_host: false,
            is_camp_placed: false,
            camp_center: camp.to_array(),
            perch: None,
            gold: 0,
            citizen_count: 0,
            net_worth: 0,
            town_tier: 1,
            reserve_items: Default::default(),
            rtt_ms: 0,
        });

        self.remote_crews.remove(&pid);
        if let Some(town) = self.towns.get_mut(pid as usize) {
            *town = crate::TownState::new(pid);
        } else {
            self.ensure_town(pid);
        }
        self.push_chat(0, lang::trf("sim.world_mp_ops.yes_i_m_choose_location", &[format_args!("{display_name}"), format_args!("{town_name}")]));
        self.refresh_player_summaries();
        Some(pid)
    }

    //首次入房时按玩家自己的派系生成名册。
    pub fn guest_roster(&self, owner: u8, seed: u32) -> EmbarkConfig {
        let profile = self.players.iter().find(|p| p.player_id == owner).and_then(|p| p.kingdom_profile);
        let mut party = EmbarkConfig::guest(seed, self.player_kingdom(owner), profile, self.resources.vanilla.as_deref());
        party.biome = self.biome;
        party.game_mode = self.game_mode;
        party
    }

    //只准在本人未落营时从本王国可用的物资包中选择一次。
    pub fn place_guest_camp(&mut self, owner: u8, cell: IVec3, key: &str, members: Vec<crate::embark::GuestMember>,
        turns: u8) -> Result<(), &'static str> {
        let player = self.players.iter().find(|p| p.player_id == owner && owner != 0 && !p.is_camp_placed)
            .ok_or(lang::tr("sim.world_mp_ops.camps_place_current_player"))?;
        let kingdom = player.kingdom();
        let hearth = self.camp_hearth_cell(cell, turns)?;
        let data = self.resources.vanilla.as_deref().ok_or(lang::tr("sim.world_mp_ops.lack_definition_starting_material"))?;
        if !data.loadouts(player.kingdom_idx, player.kingdom_profile).iter().any(|p| p.key == key) {
            return Err(lang::tr("sim.world_mp_ops.selection_starters_does_belong_current"));
        }
        let mut party = EmbarkConfig::new(self.world_seed, 5);
        party.kingdom = kingdom;
        party.kingdom_profile = player.kingdom_profile;
        party.replay_guest(members, data)?;
        let camp = cell.as_vec3() + Vec3::new(0.5, 0.0, 0.5);
        if let Some(p) = self.players.iter_mut().find(|p| p.player_id == owner) {
            p.is_camp_placed = true;
            p.camp_center = camp.to_array();
        }
        let resources = self.resources.clone();
        self.town_mut(owner).init_kingdom_crops(&resources, kingdom, party.kingdom_profile);
        self.town_mut(owner).last_daily_report_day = self.calendar.total_day();
        self.exclude_camp_scenery(cell);
        self.populate_camp_props(owner, cell, hearth, turns);
        let first = self.citizens.len();
        let positions = self.embark_positions(cell, party.roster.len());
        for (member, pos) in party.roster.iter().zip(positions) {
            self.spawn_member_at(owner, pos, member);
        }
        self.seed_starting_pack_for_town(owner, kingdom, key, first);
        self.refresh_terrain_visibility();
        self.discover_scenery();
        self.start_town_story(owner);
        self.events.push(crate::SimEvent::BannerPlaced { owner, pos: camp });
        self.journal_embark(first);
        self.spawn_animal_companions(first);
        self.push_chat(owner, lang::tr("sim.world_mp_ops.building_flag_erected_map").into());
        self.refresh_player_summaries();
        Ok(())
    }

    //追加聊天消息并按历史上限裁剪。
    pub fn push_chat(&mut self, sender_id: PlayerId, raw_text: String) {
        let text: String = raw_text.trim().chars().take(MAX_CHAT_MESSAGE_SIZE).collect();
        if text.is_empty() {
            return;
        }
        let (sender_name, color_rgb) = self
            .players
            .iter()
            .find(|p| p.player_id == sender_id)
            .map(|p| (p.display_name.clone(), p.color_rgb))
            .unwrap_or_else(|| (lang::tr("sim.world_mp_ops.system").to_string(), [245, 224, 142]));
        let id = self.alloc_entity_id();
        self.chat_log.push(ChatMessage {
            id,
            timestamp: self.calendar.clock_text(),
            sender_id,
            sender_name,
            color_rgb,
            text,
        });
        if self.chat_log.len() > MAX_CHAT_HISTORY_SIZE {
            self.chat_log.remove(0);
        }
        self.events.push(SimEvent::ChatReceived);
    }

    //发送世界信号光柱（ 5 秒倒计时）
    pub fn push_signal_ping(&mut self, sender_id: PlayerId, pos: Vec3) {
        let (sender_name, color_rgb) = self
            .players
            .iter()
            .find(|p| p.player_id == sender_id)
            .map(|p| (p.display_name.clone(), p.color_rgb))
            .unwrap_or_else(|| (lang::tr("sim.world_mp_ops.host").to_string(), PLAYER_COLORS[0]));
        let id = self.alloc_entity_id();
        self.signal_pings.push(MapSignalPing {
            id,
            sender_id,
            sender_name,
            color_rgb,
            pos: pos.to_array(),
            ttl: MAX_SIGNAL_EFFECT_SECS,
        });
        self.events.push(SimEvent::SignalPing { pos, color_rgb });
    }

    // 房主执行玩家管理（踢出断开 / 清除城镇 / 接收流民）
    pub fn host_manage_player(&mut self, target: PlayerId, action: HostPlayerAction) {
        if target == 0 || !self.players.iter().any(|p| p.player_id == target) { return; }
        if matches!(action, HostPlayerAction::EraseTown | HostPlayerAction::TransferCitizens) {
            self.retire_town_story(target, matches!(action, HostPlayerAction::TransferCitizens));
            //城镇注销之前先结清交易，接收流民时实物仍在原营地。
            if let Some(t) = self.traders.iter().find(|t| t.owner == target && t.opened) {
                self.set_shop_open(target, t.id, false);
            }
            self.cancel_return_trades(target);
            self.traders.retain(|t| t.owner != target);
            self.bulletins.retain(|b| b.recipient != Some(target));
            self.remove_working_town(target);
            //先以原城的身份归还信物，避免解散城镇后遗留预约或沿用前任领主的指令。
            for i in 0..self.citizens.len() {
                let c = &self.citizens[i];
                if c.owner != target { continue; }
                //移交或清除城镇前按原归属释放工位和消耗品预约。
                if matches!(c.task, crate::CitizenTask::ModWork { .. } | crate::CitizenTask::ConsumeNeed(_)) {
                    self.stop_work(i);
                }
                if matches!(action, HostPlayerAction::EraseTown) {
                    let c = &self.citizens[i];
                    self.wildlife.searches.remove(&c.id);
                    if matches!(c.task, crate::CitizenTask::AnimalWork(_) | crate::CitizenTask::TendPasture { .. }) {
                        self.stop_work(i);
                    }
                }
                if self.citizens[i].pending_promotion().is_some() { self.withdraw_promotion(i); }
            }
        }
        match action {
            HostPlayerAction::Disconnect => {
                if let Some(p) = self.players.iter_mut().find(|p| p.player_id == target) {
                    p.online = false;
                }
            }
            HostPlayerAction::EraseTown => {
                //先在原城镇结清所有批次，退料需要工匠的位置，地面物品还要解除预约。
                for job in crate::JobId::crafters(&self.resources) {
                    let orders: Vec<_> = self.workshops[job.index()].visible_orders(target).map(|o| o.id).collect();
                    for id in orders { crate::work_supplies::cancel_order(self, job, id); }
                }
                //清除城镇时一并移走本城的受精蛋、孵育动物和放归畜种。
                self.wild_critters.retain(|w| match w.kind {
                    CritterKind::OstrichEgg(owner) | CritterKind::TownOstrich(owner) => owner != target,
                    _ => w.pasture_visit.is_none_or(|v| v.owner != target),
                });
                self.citizens.retain(|c| c.owner != target);
                self.props.retain(|prop| {
                    if prop.owner != target { return true; }
                    let cell = prop.pos.floor().as_ivec3();
                    let (min, end) = prop.kind.bounds(cell);
                    self.terrain.remove_collision_box(min, end);
                    false
                });
                let b_ids: Vec<u32> = self.buildings.iter().filter(|b| b.owner == target).map(|b| b.id).collect();
                for bid in b_ids {
                    self.remove_building(bid);
                }
                let f_ids: Vec<u32> = self.furniture.iter().filter(|f| f.owner == target).map(|f| f.id).collect();
                for fid in f_ids {
                    self.remove_furniture(fid);
                }
                let z_ids: Vec<u32> = self.stockpile_zones.iter().filter(|z| z.owner == target).map(|z| z.id).collect();
                for zid in z_ids {
                    self.remove_stockpile_zone(zid);
                }
                let fz_ids: Vec<u32> = self.farm_zones.iter().filter(|z| z.owner == target).map(|z| z.id).collect();
                for fzid in fz_ids {
                    self.remove_farm_zone(fzid);
                }
                self.mining_zones.retain(|z| z.owner != target);
                for i in (0..self.trapping_zones.len()).rev() {
                    if self.trapping_zones[i].owner == target { self.remove_trapping_zone(i); }
                }
                self.clear_growing_saplings(target);
                self.travelers.retain(|t| t.owner != target);
                let mut dead_ladders = Vec::new();
                self.standalone_ladders.retain(|lad| {
                    if lad.owner == target {
                        dead_ladders.push((lad.base, lad.built.clone()));
                        false
                    } else {
                        true
                    }
                });
                for (base, segs) in dead_ladders {
                    for (dy, built) in segs.into_iter().enumerate() {
                        if built {
                            self.terrain.remove_built_ladder(base + IVec3::Y * dy as i32);
                        }
                    }
                }
                if let Some(t) = self.towns.get_mut(target as usize) {
                    *t = crate::town::TownState::new(target);
                }
                let p_ids: Vec<u32> = self.pasture_zones.iter().filter(|z| z.owner == target).map(|z| z.id).collect();
                self.pasture_zones.retain(|z| z.owner != target);
                self.livestock.retain(|a| !p_ids.contains(&a.pasture_id));
                for node in &mut self.harvest_nodes {
                    if node.harvest_owner == Some(target) {
                        if node.clear_permanently { self.installation_site_revision = None; }
                        self.harvest_index.set_marked(node, None);
                    }
                }
                self.cancel_item_clearing(Some(target), |_| true);
                for item in &mut self.dropped_items {
                    if item.harvest_owner == Some(target) { item.harvest_owner = None; }
                }
                self.clear_player_trades(target);
                self.remote_crews.remove(&target);
                self.players.retain(|p| p.player_id != target);
            }
            HostPlayerAction::TransferCitizens => {
                //先登记随人手转入的地术师，接收工坊时才能识别原有的组件订单。
                if self.citizens.iter().any(|c| c.owner == target && c.job == JobId::Geomancer) {
                    self.unlock_geomancer_helper_recipes(0);
                }
                self.inherit_workshops(target);
                let blessing = self.shrine_blessing(0);
                let mut known_crafters = Vec::new();
                for i in 0..self.citizens.len() {
                    let c = &self.citizens[i];
                    if c.owner == target {
                        let stamina = self.benefits_at(0, c.job, c.job_level).battle.stamina;
                        let c = &mut self.citizens[i];
                        for job in JobId::crafters(&self.resources) {
                            if c.highest_level_for(job) > 0 { known_crafters.push(job); }
                        }
                        c.owner = 0;
                        c.sync_shrine(blessing, &self.resources, stamina);
                    }
                }
                self.remember_workshops(0, known_crafters);
                self.refresh_recipe_preferences(0);
                for node in &mut self.harvest_nodes {
                    if node.harvest_owner == Some(target) { node.harvest_owner = Some(0); }
                }
                for item in &mut self.dropped_items {
                    if item.harvest_owner == Some(target) { item.harvest_owner = Some(0); }
                    if item.loot_requested_by == Some(target) { item.loot_requested_by = Some(0); }
                    if item.clear_requested_by == Some(target) { item.clear_requested_by = Some(0); }
                }
                for b in &mut self.buildings {
                    if b.owner == target { b.owner = 0; }
                }
                self.spatial.buildings.worth[0] += std::mem::take(&mut self.spatial.buildings.worth[target as usize]);
                for f in &mut self.furniture {
                    if f.owner == target { f.owner = 0; }
                }
                for z in &mut self.stockpile_zones {
                    if z.owner == target { z.owner = 0; }
                }
                for p in &mut self.farm_plots {
                    if p.owner == target {
                        p.owner = 0;
                        self.farm_requests[0] = true;
                        self.crop_growth.invalidate_rates();
                    }
                }
                for p in &mut self.props {
                    if p.owner == target { p.owner = 0; }
                }
                for z in &mut self.farm_zones {
                    if z.owner == target { z.owner = 0; }
                }
                for z in &mut self.mining_zones {
                    if z.owner == target { z.owner = 0; }
                }
                for z in &mut self.trapping_zones {
                    if z.owner == target { z.owner = 0; }
                }
                for s in &mut self.growing_saplings {
                    if s.owner == target { s.owner = 0; }
                }
                for z in &mut self.pasture_zones {
                    if z.owner == target { z.owner = 0; }
                }
                for visit in self.wild_critters.iter_mut().filter_map(|w| w.pasture_visit.as_mut()) {
                    if visit.owner == target { visit.owner = 0; }
                }
                self.request_job(0, JobId::Shepherd);
                for lad in &mut self.standalone_ladders {
                    if lad.owner == target { lad.owner = 0; }
                }
                for tr in &mut self.travelers {
                    if tr.owner == target { tr.owner = 0; }
                }
                if let Some(t) = self.towns.get_mut(target as usize) {
                    *t = crate::town::TownState::new(target);
                }
                self.clear_player_trades(target);
                self.remote_crews.remove(&target);
                self.players.retain(|p| p.player_id != target);
                self.reconsider_workshops(0);
            }
        }
        if matches!(action, HostPlayerAction::EraseTown | HostPlayerAction::TransferCitizens) {
            for queue in &mut self.workshops { queue.paused_owners.retain(|&owner| owner != target); }
            self.ledger.mark_dirty();
            self.rev_world_state = self.rev_world_state.wrapping_add(1);
        }
        self.refresh_player_summaries();
    }

    //本机和远端城镇的购买力都取自各自的实时余额。
    pub fn player_gold(&self, pid: PlayerId) -> u32 {
        if pid == 0 {
            self.gold
        } else {
            self.players.iter().find(|p| p.player_id == pid).map_or(0, |p| p.gold)
        }
    }

    //房主的金币和玩家列表保持同步。
    pub(crate) fn set_player_gold(&mut self, pid: PlayerId, val: u32) {
        if pid == 0 {
            self.gold = val;
        }
        if let Some(p) = self.players.iter_mut().find(|p| p.player_id == pid) {
            p.gold = val;
        }
    }

    //读取对应城镇记录的落旗中心。
    pub fn player_camp(&self, pid: PlayerId) -> Vec3 {
        if pid == 0 {
            self.camp_center
        } else {
            self.players
                .iter()
                .find(|p| p.player_id == pid)
                .map_or(self.camp_center, |p| Vec3::from_array(p.camp_center))
        }
    }

    //单人、房主和独立服务端共用的指令入口。
    pub fn apply_player_command(&mut self, sender: PlayerId, cmd: PlayerCommand) {
        //客机接到首份快照时可能尚未落营，先同步本人城镇的救援偏好。
        let preference = matches!(cmd, PlayerCommand::SetAutoRescue { .. } | PlayerCommand::SetTownPreferences { .. });
        if sender != 0 && !self.players.iter().any(|p| p.player_id == sender && (p.is_camp_placed || preference))
            && !matches!(&cmd, PlayerCommand::PlaceGuestCamp { .. } | PlayerCommand::SendChat { .. }
                | PlayerCommand::SendSignalPing { .. }) {
            return;
        }
        match cmd {
            PlayerCommand::ModAction { id, text, value } => {
                if text.len() <= 4096 && self.resources.native.hooks(sh_assets::native::Point::Action)
                    .iter().any(|h| h.def.id == id && (sender == 0 || h.def.remote)) {
                    self.mod_state.actions.push((sender, id, text, value));
                } else {
                    log::warn!("{}", lang::trf("sim.world_mp_ops.reject_player_modular_commands_sent", &[format_args!("{sender}"), format_args!("{id}")]));
                }
            }
            PlayerCommand::MarkHarvestRect { a, b } => {
                self.mark_harvest_rect(sender, IVec2::from_array(a), IVec2::from_array(b));
            }
            PlayerCommand::MarkHarvestSelection { a, b, node_ids } => {
                self.mark_harvest_selection(sender, IVec2::from_array(a), IVec2::from_array(b), &node_ids);
            }
            PlayerCommand::ForageRect { a, b, floor_y } => {
                self.forage_rect(sender, IVec2::from_array(a), IVec2::from_array(b), floor_y);
            }
            PlayerCommand::CreateStockpileRect { a, b, floor_y } => {
                let zone_id = self.create_owned_stockpile(sender, IVec2::from_array(a), IVec2::from_array(b), floor_y);
                if sender == 0 && zone_id.is_some() { self.advance_tutorial(); }
                self.events.push(SimEvent::StockpileCreated { owner: sender, zone_id });
            }
            PlayerCommand::CreateFarmRect { a, b, floor_y, layout, rotated } => {
                //画框期间可能发生借调或转职，按收到指令时的在职人员复核。
                let zone_id = if self.job_staff_stats(sender, JobId::Farmer).0 > 0 {
                    self.create_farm_layout(sender, IVec2::from_array(a), IVec2::from_array(b), floor_y, layout, rotated)
                } else { None };
                self.events.push(SimEvent::FarmCreated { owner: sender, zone_id });
            }
            PlayerCommand::SetFarmHarvest { zone_id, enabled } => self.set_farm_harvest(sender, zone_id, enabled),
            PlayerCommand::SetFarmFertilizer { zone_id, choice } => self.set_farm_fertilizer(sender, zone_id, choice),
            PlayerCommand::CreateMiningRect { a, b, top_y, depth, is_tunnel } => {
                self.create_mining_rect_owned(sender, IVec2::from_array(a), IVec2::from_array(b), top_y, depth, is_tunnel);
            }
            PlayerCommand::CreateTrappingRect { a, b } => {
                let zone_id = if self.job_staff_stats(sender, JobId::Trapper).0 > 0 {
                    self.create_trapping_rect_owned(sender, IVec2::from_array(a), IVec2::from_array(b))
                } else { None };
                self.events.push(SimEvent::AnimalZoneCreated { owner: sender, zone_id, pasture: false });
            }
            PlayerCommand::CreatePastureRect { a, b } => {
                let zone_id = self.create_pasture_rect(sender, IVec2::from_array(a), IVec2::from_array(b));
                self.events.push(SimEvent::AnimalZoneCreated { owner: sender, zone_id, pasture: true });
            }
            PlayerCommand::PlaceStandaloneLadder { hit_cell, normal_xz } => {
                self.place_standalone_ladder(sender, IVec3::from_array(hit_cell), IVec2::from_array(normal_xz));
            }
            PlayerCommand::LootItemsRect { a, b } => {
                self.loot_items_rect(sender, IVec2::from_array(a), IVec2::from_array(b));
            }
            PlayerCommand::ClearItemsRect { a, b, floor_y, targets } => {
                self.clear_items_rect(sender, IVec2::from_array(a), IVec2::from_array(b), floor_y, targets);
            }
            PlayerCommand::CancelAllTasksRect { a, b } => {
                self.cancel_all_tasks_rect_owned(Some(sender), IVec2::from_array(a), IVec2::from_array(b));
            }
            PlayerCommand::PlaceStoneVoxel { cell } => {
                if sender == 0 || self.mp_settings.game_speed_anarchy {
                    let c = IVec3::from_array(cell);
                    self.set_terrain_voxel(c, VoxelMaterial::Rock4);
                }
            }
            PlayerCommand::PlaceFurniture { uri, cell, yaw, .. } => {
                let _ = self.submit_placement(sender, uri, IVec3::from_array(cell), yaw, false, None);
            }
            PlayerCommand::PromoteCitizen { citizen_id, request } => {
                if let Err(reason) = self.request_promotion(sender, citizen_id, request) {
                    log::info!("{}", lang::trf("sim.world_mp_ops.citizens_transfer_completed", &[format_args!("{citizen_id}"), format_args!("{reason}")]));
                }
            }
            PlayerCommand::CycleArrows { citizen_id, accessory, from } => {
                self.cycle_arrows(sender, citizen_id, accessory, from);
            }
            PlayerCommand::SetCitizenRace { citizen_id, race_idx } => {
                if self.citizens.iter().any(|c| c.id == citizen_id && c.owner == sender && c.golem.is_none())
                    && self.resources.vanilla.as_ref().is_some_and(|v| v.races.playable(CitizenRace::from_index(race_idx)))
                {
                    self.set_citizen_race(citizen_id, CitizenRace::from_index(race_idx));
                }
            }
            PlayerCommand::DeployPavise { citizen_id, deploy } => self.deploy_pavise(sender, citizen_id, deploy),
            PlayerCommand::SetEquipmentRole { citizen_id, role } => self.set_equipment_role(sender, citizen_id, role),
            PlayerCommand::SelectGear { citizen_id, slot, kind } => self.select_gear(sender, citizen_id, slot, kind),
            PlayerCommand::SetCitizenOutfit { citizen_id, outfit_idx } => {
                if self.citizens.iter().any(|c| c.id == citizen_id && c.owner == sender && c.golem.is_none())
                    && let Some(&style) = OutfitStyle::ALL.get(outfit_idx as usize)
                    && !matches!(style, OutfitStyle::Winter | OutfitStyle::Northern)
                {
                    self.set_citizen_outfit(citizen_id, style);
                }
            }
            PlayerCommand::UndeployGolem { citizen_id } => self.undeploy_golem(sender, citizen_id),
            PlayerCommand::TeleportCitizen { citizen_id, cell } => {
                self.begin_teleport(sender, citizen_id, IVec3::from_array(cell));
            }
            PlayerCommand::RenameCitizen { citizen_id, name } => {
                let name = name.trim();
                if !name.is_empty() && name.chars().count() <= 40 && !name.chars().any(char::is_control)
                    && let Some(c) = self.citizens.iter_mut().find(|c| c.owner == sender && c.id == citizen_id)
                {
                    c.name = name.to_owned();
                    self.rev_world_state = self.rev_world_state.wrapping_add(1);
                }
            }
            PlayerCommand::RenameBuilding { site_id, name } => {
                let name = name.trim();
                if !name.is_empty() && name.chars().count() <= 28 && !name.chars().any(char::is_control)
                    && let Some(site) = self.buildings.iter_mut().find(|s| s.owner == sender && s.id == site_id
                        && s.phase != crate::ConstructionPhase::Demolishing)
                {
                    site.name = name.to_owned();
                    self.rev_world_state = self.rev_world_state.wrapping_add(1);
                }
            }
            PlayerCommand::OpenLoot { id } => self.open_loot(sender, id),
            PlayerCommand::SetWorkingFor { citizen_id, employer } => {
                self.change_working_for(sender, citizen_id, employer);
            }
            PlayerCommand::SetTownWorkEnabled { flags } => {
                let restart = flags.job && !self.town(sender).work_enabled.job;
                self.town_mut(sender).work_enabled = flags;
                for i in 0..self.citizens.len() {
                    let c = &self.citizens[i];
                    if c.owner == sender || c.working_for == Some(sender) { self.interrupt_disabled_work(i); }
                }
                if restart {
                    self.reconsider_workshops(sender);
                    self.farm_requests[sender as usize] = true;
                    self.request_job(sender, JobId::Shepherd);
                    self.request_job(sender, JobId::Trapper);
                    self.request_medics(sender);
                }
                self.rev_world_state = self.rev_world_state.wrapping_add(1);
            }
            PlayerCommand::SetCitizenWorkOrders { citizen_id, haul, mine, build, job } => {
                if self.citizens.iter().any(|c| c.id == citizen_id && c.owner == sender) {
                    self.set_citizen_work_orders(citizen_id, WorkOrderFlags { haul, mine, build, job });
                }
            }
            PlayerCommand::EnqueueCraft { job_idx, recipe_id, maintain, count } => {
                if let Some(job) = JobId::from_index(&self.resources, job_idx) {
                    let mode = if maintain { CraftOrderMode::Maintain(count) } else { CraftOrderMode::Make(count) };
                    if let Err(reason) = self.queue_with_supplies(sender, job, recipe_id, mode) {
                        self.push_bulletin_for(sender, BulletinKind::Info, "i18n(sim.world_mp_ops.submission_plan_submitted)".into(), reason, None, Vec::new());
                    }
                }
            }
            PlayerCommand::ConfirmCraftPlan { request, confirmed } => {
                if let Err(reason) = self.confirm_craft_plan(sender, &request, &confirmed) {
                    self.push_bulletin(BulletinKind::Info, "i18n(sim.world_mp_ops.submission_plan_submitted)".into(), reason, None, Vec::new());
                    self.bulletins[0].recipient = Some(sender);
                }
            }
            PlayerCommand::SetCraftOrderPaused { job_idx, order_id, paused } => {
                if let Some(job) = JobId::from_index(&self.resources, job_idx)
                    && self.workshops[job.index()].set_order_paused(sender, order_id, paused) {
                    self.request_workshop(sender, job);
                    self.rev_world_state = self.rev_world_state.wrapping_add(1);
                }
            }
            PlayerCommand::CraftQueueOp { job_idx, op, order_id } => {
                if let Some(job) = JobId::from_index(&self.resources, job_idx) {
                    let q = &mut self.workshops[job.index()];
                    match op {
                        0 => q.toggle_pause(sender),
                        1 | 2 => q.move_order(sender, order_id, op == 1),
                        3 if q.visible_orders(sender).any(|o| o.id == order_id) => crate::work_supplies::cancel_order(self, job, order_id),
                        _ => return,
                    }
                    self.request_workshop(sender, job);
                }
            }
            PlayerCommand::ToggleTownAlert => self.toggle_town_alert(sender),
            PlayerCommand::SetGameSpeed { paused, time_scale } => {
                if sender == 0 || self.mp_settings.game_speed_anarchy {
                    self.paused = paused;
                    let max_spd = if self.players.len() > 1 { 3.0 } else { 100.0 };
                    self.time_scale = time_scale.clamp(1.0, max_spd);
                }
            }
            PlayerCommand::SetTimeOfDay { hour } => {
                if sender == 0 || self.mp_settings.game_speed_anarchy {
                    self.set_time_of_day(hour);
                }
            }
            PlayerCommand::SetSeason { season_idx } => {
                if (sender == 0 || self.mp_settings.game_speed_anarchy)
                    && let Some(&s) = sh_assets::palette::Season::ALL.get(season_idx as usize)
                {
                    self.set_season(s);
                }
            }
            PlayerCommand::SetWeather { weather_idx } => {
                if sender == 0 || self.mp_settings.game_speed_anarchy {
                    self.set_weather(WeatherKind::from_index(weather_idx));
                }
            }
            PlayerCommand::SendChat { text } => self.push_chat(sender, text),
            PlayerCommand::SendSignalPing { pos } => self.push_signal_ping(sender, Vec3::from_array(pos)),
            PlayerCommand::SendTradeOffer {
                to_player,
                offered_items,
                offered_gold,
                requested_items,
                requested_gold,
            } => {
                self.create_player_trade(sender, to_player, offered_items, offered_gold, requested_items, requested_gold);
            }
            PlayerCommand::RespondTradeOffer { trade_id, accept } => {
                self.respond_player_trade(sender, trade_id, accept);
            }
            PlayerCommand::HostManagePlayer { target_player, action } => {
                if sender == 0 {
                    self.host_manage_player(target_player, action);
                }
            }
            PlayerCommand::UpdateMpSettings(mut cfg) => {
                if sender == 0 && !self.mp_settings.dedicated {
                    cfg.dedicated = false;
                    cfg.max_players = cfg.max_players.clamp(2, crate::MAX_MULTIPLAYER_PLAYERS);
                    self.mp_settings = cfg;
                }
            }
            PlayerCommand::AssignPartyMember { citizen_id, party_idx } => {
                self.assign_party_member(sender, citizen_id, party_idx);
            }
            PlayerCommand::SetPartyOrder { party_idx, citizen_id, target_id, order_kind, target_pos } => {
                self.issue_order(sender, party_idx, citizen_id, order_kind, target_pos, target_id);
            }
            PlayerCommand::AttackCamp { party_idx, citizen_id, camp_id, part } => {
                self.issue_siege(sender, party_idx, citizen_id, camp_id, part);
            }
            PlayerCommand::AcceptImmigration { day, accept } => {
                self.resolve_immigration(sender, day, accept);
            }
            PlayerCommand::SetMarketPreference { choice } => self.apply_market_preference(sender, choice),
            PlayerCommand::SetShopOpen { trader_id, open } => {
                self.set_shop_open(sender, trader_id, open);
            }
            PlayerCommand::ShopTransaction { trader_id, is_buy, item_key, count } => {
                let item = crate::shop::decode_sale_key(&item_key).and_then(|(k, _)| self.resources.find(k));
                let trade = self.execute_shop_transaction(sender, trader_id, is_buy, &item_key, count);
                let (units, gold) = trade.unwrap_or_default();
                self.events.push(crate::resources::SimEvent::ShopTraded {
                    owner: sender, bought: is_buy, success: trade.is_some(), trader: trader_id, item, units, gold,
                });
            }
            PlayerCommand::UseCropSeed { item_key, source } => {
                self.use_crop_seed(sender, &item_key, source);
            }
            PlayerCommand::UseRecipeScroll { item_key, source } => {
                self.use_recipe_scroll(sender, &item_key, source);
            }
            PlayerCommand::SearchFind { id, reveal } => {
                self.request_find(sender, id, reveal);
            }
            PlayerCommand::Recycle { id, item } => self.request_recycling(sender, id, item),
            PlayerCommand::Alter { id, order } => self.request_alteration(sender, id, order),
            PlayerCommand::ChangeAppearance { citizen_id } => self.resolve_appearance(sender, citizen_id),
            PlayerCommand::UseTownTonic { item_key, source } => {
                self.use_town_tonic(sender, &item_key, source);
            }
            PlayerCommand::FoundTown { name, path_id } => self.found_town(sender, &name, path_id),
            PlayerCommand::UpgradeTownTier => {
                let _ = self.upgrade_city(sender);
            }
            PlayerCommand::ChooseTownUpgradePath { target_tier, path_id } => {
                self.choose_town_upgrade_path(sender, target_tier, path_id);
            }
            PlayerCommand::Incubate { furniture_id, cancel } => self.request_egg(sender, furniture_id, cancel),
            PlayerCommand::OpenExpedition { furniture_id } => self.open_expedition(sender, furniture_id),
            PlayerCommand::SummonAllies { workers } => self.summon_allies(sender, workers),
            PlayerCommand::GloryChallenge { abandon } => {
                self.glory_challenge(sender, abandon);
            }
            PlayerCommand::DispatchAmberstone { quest_id, citizen_ids } => {
                self.dispatch_amberstone_citizens(sender, quest_id, &citizen_ids);
            }
            PlayerCommand::SetTownPreferences { preferences } => self.apply_town_preferences(sender, preferences),
            PlayerCommand::QuestStorage { quest_id, enabled, empty } => self.toggle_quest_storage(sender, quest_id, enabled, empty),
            PlayerCommand::CompleteQuest { quest_id } => {
                let _ = self.complete_active_quest(sender, quest_id);
            }
            PlayerCommand::AbandonQuest { quest_id } => {
                let _ = self.abandon_active_quest(sender, quest_id);
            }
            PlayerCommand::MarkBulletinShown { bulletin_id } => {
                if let Some(b) = self.bulletins.iter_mut().find(|b| b.id == bulletin_id && b.visible_for(sender)) {
                    b.shown_to.insert(sender);
                }
            }
            PlayerCommand::HandleBulletin { bulletin_id } => self.handle_bulletin(sender, bulletin_id),
            PlayerCommand::ResolveBulletin { bulletin_id, choice_idx } => {
                self.resolve_bulletin(sender, bulletin_id, choice_idx);
            }
            PlayerCommand::SummonRaidWave => {
                if sender == 0 || self.mp_settings.game_speed_anarchy {
                    self.summon_ambient_raid(sender);
                }
            }
            PlayerCommand::SummonTrader { stall_id } => self.call_stall_trader(sender, stall_id),
            PlayerCommand::BuyFromShelf { id, kind, quality, quantity } =>
                self.buy_from_shelf(sender, id, kind, quality, quantity),
            PlayerCommand::SummonTitan { furniture_id } => self.summon_from_furniture(sender, furniture_id),
            PlayerCommand::FireTitanSlayer => self.fire_titan_slayer(sender),
            PlayerCommand::StartBuildingConstruction { site_id, auto_queue } => {
                let _ = self.start_building_construction(sender, site_id, auto_queue);
            }
            PlayerCommand::SubtractMiningVolume { min, max } => {
                self.subtract_mining_volume_owned(Some(sender), IVec3::from_array(min), IVec3::from_array(max));
            }
            PlayerCommand::PlaceBlueprint { replace, bp, origin, mode } => {
                let _ = self.submit_blueprint(sender, replace, &bp.into_compiled(), IVec3::from_array(origin), mode);
            }
            PlayerCommand::PlaceStandaloneFurniture { source, uri, cell, end, yaw, instant } => {
                let _ = self.submit_placement_line(sender, uri, IVec3::from_array(cell), IVec3::from_array(end), yaw, instant, source);
            }
            PlayerCommand::CancelPlacement { furniture_id } => {
                //命令到达时可能已完工，取消操作不能拆走成品。
                if self.furniture.iter().any(|f| f.id == furniture_id && f.owner == sender && !f.built && f.building_id.is_none()) {
                    self.remove_furniture(furniture_id);
                }
            }
            PlayerCommand::PlaceGuestCamp { cell, loadout_key, members, turns } => {
                if let Err(reason) = self.place_guest_camp(sender, IVec3::from_array(cell), &loadout_key, members, turns) {
                    log::warn!("{}", lang::trf("sim.world_mp_ops.player_location_selection_failed", &[format_args!("{sender}"), format_args!("{reason}")]));
                }
            }
            PlayerCommand::PlaceCampBanner { cell, banner_style, turns } => {
                if sender == 0 && !self.is_camp_placed {
                    self.finalize_camp_placement(IVec3::from_array(cell), banner_style, turns);
                }
            }
            PlayerCommand::MoveCampProp { id, cell, turns } => {
                self.move_camp_prop(sender, id, IVec3::from_array(cell), turns);
            }
            PlayerCommand::RotateCampProp { id, left } => {
                //网络快照可能落后于连按的旋转键，按房主当前朝向逐次转动。
                if let Some(prop) = self.props.iter_mut().find(|p| p.id == id && p.owner == sender) {
                    let turns = (prop.turns() + if left { 1 } else { 3 }) % 4;
                    prop.yaw = crate::WorldProp::yaw_for(turns);
                }
            }
            PlayerCommand::BuildingControl { site_id, .. } if !self.buildings.iter().any(|b| b.id == site_id && b.owner == sender) => {},
            PlayerCommand::BuildingControl { site_id, op } => match op {
                1 if !self.ceremony_in_building(site_id) => self.start_demolition(site_id),
                2 | 3 => { let _ = self.restock_building(sender, site_id, op == 3); }
                _ => {}
            },
            PlayerCommand::FurnitureControl { furniture_id, .. }
                if self.furniture.iter().any(|f| f.id == furniture_id && (f.treasure.is_some() || f.fish_trap().is_some())) => {}
            PlayerCommand::FurnitureControl { furniture_id, op: 0 | 1 | 5 | 6, .. }
                if self.furniture.iter().any(|f| f.id == furniture_id && self.device_locked(f))
                    || self.nest_locked(furniture_id) || self.ceremony_monument(furniture_id) || self.summoner_locked(furniture_id) => {}
            PlayerCommand::FurnitureControl { furniture_id, op, .. }
                if !matches!(op, 8 | 9) && !self.furniture.iter().any(|f| f.id == furniture_id && f.owner == sender) => {}
            PlayerCommand::FurnitureControl {
                furniture_id,
                op,
                cell,
                yaw,
                target_id,
            } => match op {
                0 => self.remove_furniture(furniture_id),
                2 => {
                    if let Some(i) = self.furniture.iter().position(|f| f.id == furniture_id && self.can_lock_door(sender, f)) {
                        let f = &mut self.furniture[i];
                        f.locked = !f.locked;
                        f.sync_door(&mut self.terrain, &self.resources, true);
                    }
                }
                3 | 4 | 10 => {
                    if op == 10 && self.resources.sleep_rules().health.special.is_none() { return; }
                    //先验证新床和居民，再解除原来的专床。指派公共床也必须取消旅客专用。
                    let Some(index) = self.furniture.iter().position(|f| f.id == furniture_id
                        && self.bed_change_problem(sender, f).is_none()) else { return; };
                    let guests = op == 4 && !self.furniture[index].for_travelers;
                    let assigned = (op == 3 && target_id != 0).then_some(target_id);
                    if let Some(who) = assigned {
                        if !self.citizens.iter().any(|c| c.id == who && c.owner == sender
                            && c.race != crate::CitizenRace::Construct) { return; }
                        for other in &mut self.furniture {
                            if other.owner == sender && other.is_bed && other.owner_citizen == Some(who) {
                                other.owner_citizen = None;
                            }
                        }
                    }
                    let bed = &mut self.furniture[index];
                    bed.owner_citizen = assigned;
                    bed.for_travelers = guests;
                    bed.priority_care = op == 10;
                }
                1 | 5 => {
                    //所有搬迁都先校验落点，再由工人取件和安装。
                    let _ = self.move_furniture(sender, furniture_id, IVec3::from_array(cell), yaw);
                }
                6 => {
                    //切换收起标记，等待搬运工接单。
                    let _ = self.undeploy_furniture(sender, furniture_id);
                }
                7 => {
                    //火塘由工人点燃，普通灯具可手动切换照明策略。
                    if let Some(f) = self.furniture.iter_mut().find(|f| f.id == furniture_id && f.owner == sender && !f.fire.is_pit()) {
                        use crate::building::LampMode;
                        f.lamp_mode = match f.lamp_mode {
                            LampMode::WhenDark => LampMode::AlwaysOn,
                            LampMode::AlwaysOn => LampMode::ManualOff,
                            LampMode::ManualOff => LampMode::WhenDark,
                            LampMode::None => LampMode::None,
                        };
                    }
                }
                8 => {
                    // 暂停/恢复指定建筑工地施工（furniture_id 复用为 site_id）
                    let _ = self.toggle_building_pause(sender, furniture_id);
                }
                9 => {
                    // 标记独立木梯进入工人逐节拆除状态（furniture_id 复用为 ladder_id）
                    let _ = self.request_ladder_teardown(sender, furniture_id);
                }
                _ => {}
            },
            PlayerCommand::ReleasePet { animal_id } => self.release_pet(sender, animal_id),
            PlayerCommand::AllowTaming { citizen_id, enabled } => {
                if self.trapping_rules().allowed_pets.is_some()
                    && let Some(i) = self.citizens.iter().position(|c| c.id == citizen_id && c.owner == sender
                        && c.job == crate::JobId::Trapper && self.job_benefits(c).tame_chance > 0.0) {
                    self.citizens[i].avoid_taming = !enabled;
                    self.rev_world_state = self.rev_world_state.wrapping_add(1);
                }
            }
            PlayerCommand::Planter { furniture_id, order } => {
                self.configure_planter(sender, furniture_id, order);
            }
            PlayerCommand::ChooseTitle { citizen_id, choice } => self.choose_title(sender, citizen_id, choice),
            PlayerCommand::AllowTraining { citizen_id, enabled } => {
                if let Some(c) = self.citizens.iter_mut().find(|c| c.id == citizen_id && c.owner == sender)
                    && self.resources.activities.training.values().any(|t| t.jobs.contains_key(c.job.alias(&self.resources))) {
                    c.avoid_training = !enabled;
                    self.rev_world_state = self.rev_world_state.wrapping_add(1);
                }
            }
            PlayerCommand::Activity { furniture_id, order } => self.configure_activity(sender, furniture_id, order),
            PlayerCommand::ExtendFixture { furniture_id, axis, length } =>
                self.extend_fixture(sender, furniture_id, axis, length),
            PlayerCommand::RenamePet { animal_id, name } => self.rename_pet(sender, animal_id, &name),
            PlayerCommand::UprootPlant { node_id } => {
                self.request_uproot(sender, node_id, None);
            }
            PlayerCommand::ClearHarvestNode { node_id } => {
                self.request_clear_node(sender, node_id);
            }
            PlayerCommand::MovePlant { node_id, cell, yaw } => {
                let _ = self.move_plant(sender, node_id, IVec3::from_array(cell), yaw);
            }
            PlayerCommand::HarvestNodeControl { node_id, mark } => {
                if mark {
                    self.request_harvest_node(sender, node_id);
                } else {
                    self.cancel_harvest_node(sender, node_id);
                }
            }
            PlayerCommand::LinkStorage { anchor, members } => self.link_storage(sender, anchor, members),
            PlayerCommand::SetZoneConfig {
                zone_kind,
                zone_id,
                mask,
                sub_opt,
                crop_key,
                delete,
            } => match zone_kind {
                0 if self.stockpile_zones.iter().any(|z| z.id == zone_id && z.owner == sender) => {
                    if delete {
                        self.remove_stockpile_zone(zone_id);
                    } else {
                        let filter = crate::resources::StockpileFilter { mask };
                        self.update_stockpile_filter(zone_id, filter);
                    }
                }
                1 => {
                    if let Err(reason) = self.configure_farm(sender, zone_id, crop_key.as_deref(), delete) {
                        self.events.push(SimEvent::FarmChangeRejected { owner: sender, zone_id, reason });
                        return;
                    }
                }
                2 if self.pasture_zones.iter().any(|z| z.id == zone_id && z.owner == sender) => {
                    if delete {
                        self.release_pasture_livestock(zone_id);
                        self.pasture_zones.retain(|z| z.id != zone_id);
                    } else if sub_opt == 99 {
                        if let Ok(animal_id) = u32::try_from(mask) {
                            self.mark_slaughter(sender, zone_id, animal_id);
                        }
                    } else if usize::from(sub_opt) < self.resources.habitats.species.len() {
                        let next_kind = LivestockKind::from_u8(sub_opt as u8);
                        if !next_kind.can_introduce(self, sender) { return; }
                        let Some(index) = self.pasture_zones.iter().position(|p| p.id == zone_id
                            && p.owner == sender && p.animal_kind != Some(next_kind)) else { return; };
                        //先核对新畜种，定义缺失时不能释放旧畜群或清除饲料。
                        let Some(capacity) = self.pasture_zones[index].capacity_for(&self.resources, next_kind) else {
                            log::warn!("{}", lang::trf("sim.world_mp_ops.pasture_missing_definition_animal_species", &[format_args!("{zone_id}"), format_args!("{:?}", next_kind)]));
                            return;
                        };
                        self.release_pasture_livestock(zone_id);
                        let pz = &mut self.pasture_zones[index];
                        pz.animal_kind = Some(next_kind);
                        pz.max_animals = capacity;
                        pz.breeding = None;
                        pz.stray_timer = self.resources.herding.stray_check_hours;
                        pz.feed_piles.clear();
                        self.request_job(sender, JobId::Shepherd);
                    }
                }
                3 if delete => {
                    if let Some(i) = self.trapping_zones.iter().position(|z| z.id == zone_id && z.owner == sender) {
                        self.remove_trapping_zone(i);
                    }
                }
                3 => {
                    let target = match sub_opt {
                        0 => crate::TrapTarget::Critters,
                        1 => crate::TrapTarget::Bugs,
                        _ => return,
                    };
                    let required = self.trapping_options(sender)[target as usize].level;
                    let level = self.trapping_level(sender);
                    if level >= required
                        && let Some(z) = self.trapping_zones.iter_mut().find(|z| z.id == zone_id && z.owner == sender)
                        && z.target != Some(target)
                    {
                        //切换目标只影响下一次引诱，原来的巡查和已捕获猎物保留。
                        z.target = Some(target);
                        self.rev_world_state = self.rev_world_state.wrapping_add(1);
                        self.request_job(sender, JobId::Trapper);
                    }
                }
                4 => {
                    if let Some(idx) = self.mining_zones.iter().position(|z| z.id == zone_id && z.owner == sender) {
                        //立即释放该矿区的预约，保留全部尚未开采的格子。
                        if delete || sub_opt != 0 {
                            for i in 0..self.citizens.len() {
                                if matches!(self.citizens[i].task, CitizenTask::MineWork { zone_id: id, .. } if id == zone_id) {
                                    crate::scheduler::interrupt_citizen_task(self, i, false);
                                }
                            }
                        }
                        if delete {
                            self.mining_zones.remove(idx);
                        } else {
                            if sub_opt == 0 && self.mining_zones[idx].paused {
                                self.labor_requests[sender as usize].mine += self.resources.construction_rules().miners_per_zone;
                            }
                            self.mining_zones[idx].paused = sub_opt != 0;
                        }
                        self.rev_world_state = self.rev_world_state.wrapping_add(1);
                    }
                }
                5 => self.set_storage_filter(sender, zone_id, mask, sub_opt),
                _ => {}
            },
            PlayerCommand::CraftQueuePlaceAt {
                job_idx,
                order_id,
                target_id,
            } => {
                if let Some(job) = JobId::from_index(&self.resources, job_idx) {
                    self.workshops[job.index()].place_at(sender, order_id, target_id);
                    self.request_workshop(sender, job);
                }
            }
            PlayerCommand::SetRescue { citizen_id, requested } => {
                crate::survival_tasks::request_rescue(self, sender, citizen_id, requested);
            }
            PlayerCommand::SetAutoRescue { enabled } => self.town_mut(sender).auto_rescue = enabled,
        }
        self.rev_world_state = self.rev_world_state.wrapping_add(1);
        self.ledger.mark_dirty();
    }

    //仅在联机服务端运行时积累待发送的地形变化。
    pub fn record_voxel_diff(&mut self, cell: IVec3, mat: VoxelMaterial) {
        self.voxel_diffs.insert(cell, mat);
        if self.net_broadcast_active {
            self.pending_net_voxel_diffs.push((cell, mat));
        }
        if mat == VoxelMaterial::Air { crate::hydrology::notify_air_opened(self, cell); }
    }
}

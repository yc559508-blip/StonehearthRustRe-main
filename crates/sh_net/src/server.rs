use sh_assets::i18n as lang;
mod inputs;
mod mail;
mod frame;
mod outbound;
mod sync;

use outbound::{Broadcast, Outbox};
use std::collections::{HashMap, VecDeque};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use glam::Vec3;
use sh_sim::{GameWorld, KingdomKind, PlayerCommand, PlayerId, PlayerSet};

use crate::protocol::{
    ClientPacket, CompactCitizenPose, NET_PROTOCOL_VERSION, NetCitizenMeta, ServerPacket,
    TickDeltaPacket, TickUpdates, TownSyncPacket, WorldSnapshotPacket, read_packet,
};

//每个客机使用独立的读线程和写通道。
struct PeerSlot {
    tx_out: Outbox,
    connection: u64,
    camera_focus: Vec3,
    last_chat_id: u32,
    frames: VecDeque<(u32, Instant)>,
    inputs: inputs::Inputs,
    events: Vec<sh_sim::SimEvent>,
    pending: sync::Pending,
}

enum PeerInbound {
    Connected {
        stream_tx: Outbox,
        connection: u64,
        catalog: Box<crate::SessionCatalog>,
        player_name: String,
        town_name: String,
        kingdom_idx: u8,
    },
    Packet {
        player_id: PlayerId,
        connection: u64,
        packet: ClientPacket,
    },
}

//房主直开和独立服务端共用的权威同步。
pub struct HostNetworkServer {
    port: u16,
    listener_stop: Sender<()>,
    rx_in: Receiver<PeerInbound>,
    peers: HashMap<PlayerId, PeerSlot>,
    server_tick: u32,
    sync_accum: f32,
    town_dirty: bool,
    citizen_ids: Vec<u32>,
    domains: Vec<sync::DomainGroup>,
    last_players: Vec<sh_sim::ConnectedPlayer>,
    roster_dirty: bool,
    pub total_bytes_sent: u64,
    pub running: bool,
}

impl HostNetworkServer {
    // 绑定指定端口并启动后台接入监听线程（支持 LAN 与公网直连）
    pub fn bind(port: u16) -> Result<Self, String> {
        let addr = format!("0.0.0.0:{port}");
        let listener = TcpListener::bind(&addr).map_err(|e| lang::trf("net.server.listen_port_failed", &[format_args!("{addr}"), format_args!("{e}")]))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| lang::trf("net.server.setup_non_stop_listening_failed", &[format_args!("{e}")]))?;

        let (tx_in, rx_in) = mpsc::channel::<PeerInbound>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        thread::spawn(move || {
            let mut connection = 0;
            loop {
                if stop_rx.try_recv().is_ok() {
                    break;
                }
                match listener.accept() {
                    Ok((stream, _peer_addr)) => {
                        let _ = stream.set_nodelay(true);
                        let _ = stream.set_nonblocking(false);
                        connection += 1;
                        spawn_peer_io(stream, tx_in.clone(), connection);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(std::time::Duration::from_millis(12));
                    }
                    Err(_) => {
                        thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
            }
        });

        Ok(Self {
            port,
            listener_stop: stop_tx,
            rx_in,
            peers: HashMap::new(),
            server_tick: 0,
            sync_accum: 0.0,
            town_dirty: false,
            citizen_ids: Vec::new(),
            domains: Vec::new(),
            last_players: Vec::new(),
            roster_dirty: false,
            total_bytes_sent: 0,
            running: true,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn peer_count(&self) -> usize {
        self.peers.len()
    }

    //先收取客机命令，与本地输入一起交给本次模拟和脚本结算。
    pub fn poll_commands(&mut self, world: &mut GameWorld) {
        if !self.running {
            world.net_broadcast_active = false;
            return;
        }
        world.net_broadcast_active = !self.peers.is_empty();
        let mut command_received = false;
        let mut orders_changed = [false; sh_sim::MAX_TOWNS];
        while let Ok(msg) = self.rx_in.try_recv() {
            //同名重连复用城镇编号，旧连接的迟到指令和断开通知不能影响新会话。
            if let PeerInbound::Packet { player_id, connection, .. } = &msg
                && self.peers.get(player_id).is_none_or(|peer| peer.connection != *connection) {
                continue;
            }
            if let PeerInbound::Packet { player_id, packet: ClientPacket::Command(seq, cmd), .. } = &msg {
                let Some(peer) = self.peers.get_mut(player_id) else { continue };
                if *seq == 0 { continue; }
                peer.inputs.record(*seq, cmd);
                command_received = true;
                //可独立确认的操作不触发整幅地图比对，连续编辑只发最后的状态。
                match cmd {
                    PlayerCommand::SetPartyOrder { .. } | PlayerCommand::AttackCamp { .. }
                    | PlayerCommand::AssignPartyMember { .. } => orders_changed[*player_id as usize] = true,
                    PlayerCommand::ToggleTownAlert => self.town_dirty = true,
                    PlayerCommand::DeployPavise { .. } | PlayerCommand::SelectGear { .. } | PlayerCommand::SetEquipmentRole { .. } => self.roster_dirty = true,
                    PlayerCommand::SetCitizenWorkOrders { .. } | PlayerCommand::RenameCitizen { .. }
                    | PlayerCommand::SetCitizenRace { .. } | PlayerCommand::SetCitizenOutfit { .. }
                    | PlayerCommand::SetAutoRescue { .. } | PlayerCommand::SetTownWorkEnabled { .. }
                    | PlayerCommand::AllowTaming { .. } | PlayerCommand::AllowTraining { .. }
                    | PlayerCommand::SetWorkingFor { .. } | PlayerCommand::SetGameSpeed { .. }
                    | PlayerCommand::SendSignalPing { .. } | PlayerCommand::SendChat { .. } => {}
                    PlayerCommand::CraftQueueOp { .. } | PlayerCommand::CraftQueuePlaceAt { .. }
                    | PlayerCommand::SetCraftOrderPaused { .. }
                    | PlayerCommand::CreateMiningRect { .. } | PlayerCommand::SubtractMiningVolume { .. }
                    | PlayerCommand::MarkHarvestRect { .. } | PlayerCommand::MarkHarvestSelection { .. }
                    | PlayerCommand::CreateStockpileRect { .. }
                    | PlayerCommand::CreateFarmRect { .. } | PlayerCommand::SetZoneConfig { .. }
                    | PlayerCommand::LinkStorage { .. }
                    | PlayerCommand::CancelPlacement { .. }
                    | PlayerCommand::PlaceStandaloneFurniture { .. } => peer.inputs.after_map = true,
                    _ => {
                        peer.inputs.after_map = true;
                        self.town_dirty = true;
                    }
                }
            }
            match msg {
                PeerInbound::Connected {
                    stream_tx,
                    connection,
                    catalog,
                    player_name,
                    town_name,
                    kingdom_idx,
                } => {
                    let Some((kingdom, profile)) = KingdomKind::resolve(kingdom_idx, world.resources.vanilla.as_deref()) else {
                        let _ = stream_tx.send(ServerPacket::Kicked(lang::tr("net.server.royal_number_entered_room_invalid").into()));
                        continue;
                    };
                    if !world.mp_settings.allow_remote_connections {
                        let _ = stream_tx.send(ServerPacket::Kicked(lang::tr("net.server.owner_currently_opening_allow_remote").into()));
                        continue;
                    }
                    if let Err(reason) = catalog.check(&world.resources, &world.crops) {
                        let _ = stream_tx.send(ServerPacket::Kicked(lang::trf("net.server.online_verification_passed", &[format_args!("{reason}")])));
                        continue;
                    }
                    let Some(pid) = world.add_remote_player(player_name, town_name, kingdom, profile) else {
                        let reason = if world.players.len() == sh_sim::MAX_TOWNS {
                            "net.server.no_town_slots"
                        } else {
                            "net.server.rooms_full"
                        };
                        let _ = stream_tx.send(ServerPacket::Kicked(lang::tr(reason).into()));
                        continue;
                    };
                    let _ = stream_tx.send(ServerPacket::Welcome {
                        assigned_player_id: pid,
                        room_name: world.mp_settings.room_name.clone(),
                    });
                    //入房基准必须与发给该玩家的快照相同，下一轮同步后再并入其他连接。
                    let mut snap = build_full_snapshot(world);
                    let mail = mail::Mailbox::prepare(pid, &mut snap);
                    if self.peers.is_empty() {
                        self.citizen_ids.clear();
                        self.citizen_ids.extend(world.citizens.iter().map(|c| c.id));
                    }
                    self.domains.push(sync::DomainGroup::new(pid, snap.domain.change_baseline()));
                    world.net_broadcast_active = true;
                    let _ = stream_tx.send(ServerPacket::WorldSnapshot(Box::new(snap)));
                    //补发档案只发给原城镇的连接，不经过广播，也不重复触发队伍离场。
                    if let Some(crew) = world.remote_crew(pid)
                        && stream_tx.send(ServerPacket::ExportedCrew(Ok(crew.clone()))).is_err() {
                        log::warn!("{}", lang::trf("net.server.client_expedition_files_failed_reissued", &[format_args!("{pid}")]));
                    }

                    let last_chat_id = world.chat_log.last().map(|c| c.id).unwrap_or(0);
                    let camp = world
                        .players
                        .iter()
                        .find(|p| p.player_id == pid)
                        .map(|p| Vec3::from_array(p.camp_center))
                        .unwrap_or(world.camp_center);
                    self.peers.insert(
                        pid,
                        PeerSlot {
                            tx_out: stream_tx,
                            connection,
                            camera_focus: camp,
                            last_chat_id,
                            frames: VecDeque::new(),
                            inputs: inputs::Inputs::default(),
                            events: Vec::new(),
                            pending: sync::Pending::new(world, self.server_tick, mail),
                        },
                    );
                }
                PeerInbound::Packet { player_id, packet, .. } => match packet {
                    ClientPacket::ExportCrew { citizens, items } => {
                        self.town_dirty = true;
                        if let Some(peer) = self.peers.get(&player_id) {
                            let result = sh_sim::reembark::prepare_crew(world, player_id, &citizens, items);
                            if peer.tx_out.send(ServerPacket::ExportedCrew(result)).is_err() {
                                log::warn!("{}", lang::trf("net.server.client_expedition_failed", &[format_args!("{player_id}")]));
                                self.disconnect_peer(world, player_id);
                            }
                        }
                    }
                    ClientPacket::Command(_, sh_sim::PlayerCommand::PlaceGuestCamp { cell, loadout_key, members, turns }) => {
                        if let Some(peer) = self.peers.get(&player_id)
                            && let Err(reason) = world.place_guest_camp(player_id, glam::IVec3::from_array(cell), &loadout_key, members, turns)
                            && peer.tx_out.send(ServerPacket::CampDeclined(reason.into())).is_err()
                        {
                            log::warn!("{}", lang::trf("net.server.could_initialise_bonobo_sending_reason", &[format_args!("{player_id}")]));
                        }
                    }
                    ClientPacket::Command(_, sh_sim::PlayerCommand::PromoteCitizen { citizen_id, request }) => {
                        let result = world.request_promotion(player_id, citizen_id, request);
                        if let Err(reason) = result && let Some(peer) = self.peers.get(&player_id) {
                            let _ = peer.tx_out.send(ServerPacket::PromotionDeclined { citizen_id, reason });
                        }
                    }
                    ClientPacket::Command(seq, PlayerCommand::PlaceStandaloneFurniture { uri, cell, end, yaw, instant, source }) => {
                        if let Some(peer) = self.peers.get_mut(&player_id) {
                            let placed = world.submit_placement_line(player_id, uri, glam::IVec3::from_array(cell), glam::IVec3::from_array(end), yaw, instant, source);
                            peer.inputs.placements.push((seq, placed));
                        }
                    }
                    ClientPacket::Command(seq, PlayerCommand::MovePlant { node_id, cell, yaw }) => {
                        if let Some(peer) = self.peers.get_mut(&player_id) {
                            let placed = world.move_plant(player_id, node_id, glam::IVec3::from_array(cell), yaw);
                            peer.inputs.placements.push((seq, placed));
                        }
                    }
                    ClientPacket::Command(seq, PlayerCommand::FurnitureControl { furniture_id, op: 1 | 5, cell, yaw, .. }) => {
                        if let Some(peer) = self.peers.get_mut(&player_id) {
                            let placed = world.move_furniture(player_id, furniture_id, glam::IVec3::from_array(cell), yaw);
                            peer.inputs.placements.push((seq, placed));
                        }
                    }
                    ClientPacket::Command(_, sh_sim::PlayerCommand::PlaceBlueprint { replace, bp, origin, mode }) => {
                        if let Some(peer) = self.peers.get(&player_id) {
                            let result = world.submit_blueprint(player_id, replace, &bp.into_compiled(), glam::IVec3::from_array(origin), mode);
                            let _ = peer.tx_out.send(ServerPacket::BlueprintPlaced(result.map_err(str::to_owned)));
                        }
                    }
                    ClientPacket::Command(_, sh_sim::PlayerCommand::StartBuildingConstruction { site_id, auto_queue }) => {
                        if let Some(peer) = self.peers.get(&player_id) {
                            let result = world.start_building_construction(player_id, site_id, auto_queue);
                            let _ = peer.tx_out.send(ServerPacket::BlueprintPlaced(result.map_err(str::to_owned)));
                        }
                    }
                    //工地编号由房主复核，实际排单结果只发给本次请求的玩家。
                    ClientPacket::Command(_, sh_sim::PlayerCommand::BuildingControl { site_id, op: op @ (2 | 3) }) => {
                        if let Some(peer) = self.peers.get(&player_id) {
                            let result = world.restock_building(player_id, site_id, op == 3);
                            if peer.tx_out.send(ServerPacket::BuildingRestocked { site_id, result }).is_err() {
                                log::warn!("{}", lang::trf("net.server.client_site_could_close_temporary", &[format_args!("{player_id}"), format_args!("{site_id}")]));
                                self.disconnect_peer(world, player_id);
                            }
                        }
                    }
                    ClientPacket::Command(_, cmd) => {
                        world.apply_player_command(player_id, cmd);
                    }
                    ClientPacket::FrameSeen { tick, focus, walk } => {
                        //确认最新画面时一起释放在收发端合并掉的旧帧。用实际画面往返计时。
                        if let Some(peer) = self.peers.get_mut(&player_id)
                            && let Some(i) = peer.frames.iter().position(|&(sent, _)| sent == tick)
                            && let Some(player) = world.players.iter_mut().find(|p| p.player_id == player_id)
                        {
                            let elapsed = peer.frames[i].1.elapsed().as_millis();
                            peer.frames.drain(..=i);
                            //首帧包含载入地图的时间。之后按实测往返补足在途帧，限制弱网积压。
                            let frames = elapsed / (crate::protocol::SNAPSHOT_SECS * 1000.0) as u128 + 2;
                            peer.pending.window = if peer.pending.window == 1 { 3 } else { frames.clamp(3, 6) as usize };
                            player.rtt_ms = elapsed.clamp(1, u16::MAX as u128) as u16;
                            if let Some(camera) = focus.map(Vec3::from_array).filter(|p| p.is_finite()) {
                                peer.camera_focus = camera;
                            }
                            //客机只能更新自己的幽灵，未落营和越界的姿态不转发。
                            let walk = walk.filter(|_| player.is_camp_placed);
                            world.set_walker(player_id, walk.and_then(|pose| pose.validated(world)));
                        }
                    }
                    ClientPacket::Disconnect => {
                        self.disconnect_peer(world, player_id);
                    }
                    ClientPacket::Hello { .. } => {}
                },
            }
        }

        //队令和工单直接回传。地形或人口同时变化时，等本轮地图、名册和经营同步完再撤销预览。
        if command_received && !self.peers.is_empty() {
            for (i, changed) in orders_changed.into_iter().enumerate() {
                if !changed { continue; }
                let town = &world.towns[i];
                let packet = ServerPacket::Orders {
                    owner: town.owner,
                    parties: Box::new(town.parties.clone()),
                    orders: Box::new(town.orders.clone()),
                };
                self.send_shared(world, PlayerSet::ALL, packet);
            }
            //地图操作合并到下一次网络节拍，一帧内多次下令也只扫描一次世界。
            self.confirm_inputs(world, PlayerSet::default());
        }
        //清退已被房主移出的玩家。
        let kicked: Vec<PlayerId> = self
            .peers
            .keys()
            .copied()
            .filter(|pid| {
                !world
                    .players
                    .iter()
                    .any(|p| p.player_id == *pid && p.online)
            })
            .collect();
        for pid in kicked {
            if let Some(peer) = self.remove_peer(pid) {
                let _ = peer.tx_out.send(ServerPacket::Kicked(lang::tr("net.server.ve_moved_out_room_owner").into()));
            }
        }
    }

    //模拟与模组提交后再累计可见事件，按网络频率广播增量。
    pub fn broadcast(&mut self, world: &mut GameWorld, dt: f32) {
        if !self.running { return; }
        world.advance_remote_reactions(dt);
        self.roster_dirty |= world.events.iter().any(|e| matches!(e,
            sh_sim::SimEvent::CitizenPromoted { .. } | sh_sim::SimEvent::TownTierUp { .. }
            | sh_sim::SimEvent::HearthBlessed { .. }));
        let mut dead_peers = Vec::new();
        for (&pid, peer) in &mut self.peers {
            //聊天不等下一次画面刷新，已在入房快照中的记录不再发送。
            if let Some(last) = world.chat_log.last().filter(|m| m.id > peer.last_chat_id) {
                let first = world.chat_log.partition_point(|m| m.id <= peer.last_chat_id);
                if peer.tx_out.send(ServerPacket::Chat(world.chat_log[first..].to_vec())).is_err() {
                    dead_peers.push(pid);
                    continue;
                }
                peer.last_chat_id = last.id;
            }
            peer.events.extend(world.events.iter().copied().filter(|e| {
                e.position().is_none_or(|pos| pos.distance_squared(peer.camera_focus) <= 160.0 * 160.0)
            }));
        }
        for pid in dead_peers { self.disconnect_peer(world, pid); }

        //按实际时间广播姿态，暂停和加速都不改变网络节拍。
        self.sync_accum += dt;
        if self.sync_accum >= crate::protocol::SNAPSHOT_SECS {
            self.sync_accum %= crate::protocol::SNAPSHOT_SECS;
            self.server_tick = self.server_tick.wrapping_add(1);
            self.sync_frame(world);
        }
    }

    //相同的经营和地形数据只压缩一次，发送失败的连接不再接收后续增量。
    fn send_shared(&mut self, world: &mut GameWorld, recipients: PlayerSet, packet: ServerPacket) {
        let update = Broadcast::new(packet);
        let disconnected: Vec<_> = self.peers.iter().filter_map(|(&id, p)| {
            (recipients.contains(id) && p.tx_out.broadcast(&update).is_err()).then_some(id)
        }).collect();
        for id in disconnected { self.disconnect_peer(world, id); }
    }

    //移除连接并在城镇列表更新在线状态。
    fn disconnect_peer(&mut self, world: &mut GameWorld, pid: PlayerId) {
        if self.remove_peer(pid).is_none() { return; }
        world.set_walker(pid, None);
        if let Some(p) = world.players.iter_mut().find(|p| p.player_id == pid) {
            p.online = false;
            let name = p.display_name.clone();
            world.push_chat(0, lang::trf("net.server.disconnected", &[format_args!("{name}")]));
        }
    }

    //连接移除时一并释放它保留的同步基准。
    fn remove_peer(&mut self, pid: PlayerId) -> Option<PeerSlot> {
        self.domains.retain_mut(|group| {
            group.peers.remove(pid);
            !group.peers.is_empty()
        });
        self.peers.remove(&pid)
    }

    //停止接入并释放连接和地图基准。
    pub fn shutdown(&mut self) {
        self.running = false;
        let _ = self.listener_stop.send(());
        self.peers.clear();
        self.domains.clear();
    }
}

impl Drop for HostNetworkServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

//接收首个入房请求，校验通过后将连接交给房主分配玩家编号。
fn spawn_peer_io(mut read_stream: TcpStream, tx_in: Sender<PeerInbound>, connection: u64) {
    if let Err(err) = read_stream.set_write_timeout(Some(Duration::from_secs(90))) {
        log::warn!("设置联机写入超时失败，{err}");
        return;
    }
    let write_stream = match read_stream.try_clone() {
        Ok(stream) => stream,
        Err(err) => {
            log::warn!("{}", lang::trf("net.server.cannot_create_online_delivery_channel", &[format_args!("{err}")]));
            return;
        }
    };
    let (tx_pid, rx_pid) = mpsc::channel::<PlayerId>();
    let tx_out = Outbox::start(write_stream, tx_pid);

    //只限制首包读取时间，避免没有发送入房请求的空连接占用线程。
    thread::spawn(move || {
        let _ = read_stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let request = match read_packet::<ClientPacket>(&mut read_stream) {
            Ok(packet) => packet,
            Err(err) => {
                use std::io::ErrorKind;
                log::warn!("{}", lang::trf("net.server.failed_read_line_entry_request", &[format_args!("{err}")]));
                let reason = match err.kind() {
                    ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset => return,
                    ErrorKind::TimedOut | ErrorKind::WouldBlock => lang::tr("net.server.owner_waiting_request_stay_late"),
                    _ => lang::tr("net.server.owner_unable_resolve_request_please"),
                };
                let _ = tx_out.send(ServerPacket::Kicked(reason.into()));
                return;
            }
        };
        let ClientPacket::Hello { protocol_version, catalog, player_name, town_name, kingdom_idx } = request else {
            let _ = tx_out.send(ServerPacket::Kicked(lang::tr("net.server.online_first_pack_request").into()));
            return;
        };
        let _ = read_stream.set_read_timeout(None);
        if protocol_version != NET_PROTOCOL_VERSION {
            let _ = tx_out.send(ServerPacket::Kicked(lang::trf("net.server.s_consistent_online_protocol_owner", &[format_args!("{NET_PROTOCOL_VERSION}"), format_args!("{protocol_version}")])));
            return;
        }
        log::info!("{}", lang::tr("net.server.line_house_entry_requests_validation"));
        if tx_in
            .send(PeerInbound::Connected {
                stream_tx: tx_out,
                connection,
                catalog,
                player_name,
                town_name,
                kingdom_idx,
            })
            .is_err()
        {
            return;
        }
        //写线程在发送欢迎包后通知编号，拒绝或停服时通道关闭，不提前放弃仍在处理的请求。
        let Ok(assigned_pid) = rx_pid.recv() else {
            return;
        };
        log::info!("{}", lang::trf("net.server.allowed_players_joining_sending_initial", &[format_args!("{assigned_pid}")]));

        loop {
            let packet = match read_packet::<ClientPacket>(&mut read_stream) {
                Ok(packet) => packet,
                Err(err) => {
                    log::info!("联机玩家 {assigned_pid} 的读取连接关闭，{err}");
                    ClientPacket::Disconnect
                }
            };
            let closing = matches!(packet, ClientPacket::Disconnect);
            if tx_in.send(PeerInbound::Packet { player_id: assigned_pid, connection, packet }).is_err() || closing {
                break;
            }
        }
    });
}

//打包新玩家进房所需的初始种子和全量快照。
pub fn build_full_snapshot(world: &GameWorld) -> WorldSnapshotPacket {
    WorldSnapshotPacket {
        weather: world.weather_events.view(),
        towns: world.towns.clone(),
        tick_count: world.tick_count,
        world_seed: world.world_seed,
        sim_time: world.sim_time,
        biome_idx: world.biome.slot,
        kingdom_idx: world.kingdom as u8,
        game_mode_idx: world.game_mode as u8,
        date: crate::protocol::NetDate::capture(world),
        town_name: world.town_name.clone(),
        gold: world.gold,
        landing_norm: world.landing_norm,
        map_options: world.map_options.clone(),
        is_camp_placed: world.is_camp_placed,
        calendar_hour: world.calendar.hour_f32(),
        domain_rev: world.rev_world_state,
        domain: world.capture_domain_snapshot(),
        paused: world.paused,
        time_scale: world.time_scale,
        mp_settings: world.mp_settings.clone(),
        players: world.players.clone(),
        voxel_diffs: world
            .voxel_diffs
            .iter()
            .map(|(c, m)| (c.to_array(), *m as u8, if m.is_water() { sh_sim::hydrology::stored_mass(world, *c) } else { 0 },
                world.terrain.landmark_color(*c)))
            .collect(),
        citizens: world.citizens.iter().map(|c| {
            let mut meta = NetCitizenMeta::from_citizen(c, world.resources.max_guts());
            meta.journal_page = c.journal.latest.clone();
            meta
        }).collect(),
        hostiles: world.hostiles.clone(),
        projectiles: world.projectiles.clone(),
        enemy_camps: world.enemy_camps.clone(),
        campaigns: world.campaigns.clone(),
        wild_critters: world.wild_critters.clone(),
        travelers: frame::travelers(world),
        traders: world.traders.clone(),
        town_progression: world.town_progression.clone(),
        bulletins: world.bulletins.clone(),
        chat_log: world.chat_log.clone(),
        pending_trades: world.pending_trades.clone(),
    }
}

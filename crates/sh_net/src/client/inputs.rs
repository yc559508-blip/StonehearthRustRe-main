use sh_assets::i18n as lang;
use std::collections::VecDeque;

use sh_sim::{ConnectionState, GameWorld, PlayerCommand, WorkOrderFlags};

use super::{ClientPacket, RemoteClientSession};
use crate::protocol::InputReceipt;

//只保留可直接显示的操作。地图、背包、资源和派工仍由房主结算。
#[derive(Default)]
pub(super) struct Inputs {
    next: u64,
    pending: VecDeque<(u64, Preview)>,
}

//开关记住点击时的目标状态，收到旧快照时不能再反转一次。
enum Preview {
    Alert(bool),
    Setting(PlayerCommand),
    Mark(PlayerCommand),
}

impl Preview {
    //只复制小型操作，蓝图和交易等命令不进入预览队列。
    fn capture(world: &GameWorld, cmd: &PlayerCommand) -> Option<Self> {
        use PlayerCommand::*;
        Some(match cmd {
            ToggleTownAlert => Self::Alert(!world.town(world.viewer).town_alert),
            SetTownWorkEnabled { .. } | SetAutoRescue { .. } | SetGameSpeed { .. }
            | SetCitizenWorkOrders { .. } | RenameCitizen { .. } | AssignPartyMember { .. }
            | AllowTraining { .. } | AllowTaming { .. } | SetWorkingFor { .. } => Self::Setting(cmd.clone()),
            CreateMiningRect { .. } | SubtractMiningVolume { .. } | CreateStockpileRect { .. }
            | CreateFarmRect { .. } | CreatePastureRect { .. } | CreateTrappingRect { .. }
            | MarkHarvestRect { .. } | MarkHarvestSelection { .. } | LootItemsRect { .. } | ClearItemsRect { .. }
            | CancelAllTasksRect { .. } | ForageRect { .. } | SetPartyOrder { .. } => Self::Mark(cmd.clone()),
            _ => return None,
        })
    }

    //只更新显示值，避免在客机上运行中断任务、返还物资等副作用。
    fn show(&self, world: &mut GameWorld) {
        use PlayerCommand::*;
        let owner = world.viewer;
        let cmd = match self {
            Self::Alert(on) => { world.town_mut(owner).town_alert = *on; return; }
            Self::Setting(cmd) => cmd,
            Self::Mark(_) => return,
        };
        match *cmd {
            SetTownWorkEnabled { flags } => world.town_mut(owner).work_enabled = flags,
            SetAutoRescue { enabled } => world.town_mut(owner).auto_rescue = enabled,
            SetGameSpeed { paused, time_scale } if world.mp_settings.game_speed_anarchy => {
                world.paused = paused;
                world.time_scale = time_scale.clamp(1.0, 3.0);
            }
            SetWorkingFor { citizen_id, employer } => {
                for c in &mut world.citizens {
                    if c.owner == owner && c.race != sh_sim::CitizenRace::Construct && citizen_id.is_none_or(|id| id == c.id) {
                        c.working_for = (employer != owner).then_some(employer);
                    }
                }
            }
            SetCitizenWorkOrders { citizen_id, .. } | RenameCitizen { citizen_id, .. }
            | AssignPartyMember { citizen_id, .. } | AllowTraining { citizen_id, .. } | AllowTaming { citizen_id, .. } => {
                let Some(c) = world.citizens.iter_mut().find(|c| c.id == citizen_id && c.owner == owner) else { return };
                match *cmd {
                    SetCitizenWorkOrders { haul, mine, build, job, .. } => c.work_orders = WorkOrderFlags { haul, mine, build, job },
                    RenameCitizen { ref name, .. } => c.name.clone_from(name),
                    AssignPartyMember { party_idx, .. } => c.party = party_idx,
                    AllowTraining { enabled, .. } => c.avoid_training = !enabled,
                    AllowTaming { enabled, .. } => c.avoid_taming = !enabled,
                    _ => unreachable!(),
                }
            }
            _ => {}
        }
    }
}

impl RemoteClientSession {
    //一条连接内的所有操作按同一顺序编号，连续摆放也能逐件匹配结果。
    pub fn send_command(&mut self, cmd: PlayerCommand) -> Result<u64, String> {
        if self.state != ConnectionState::Connected { return Err(lang::tr("net.client.yet_connected_owner").into()); }
        self.inputs.next += 1;
        let seq = self.inputs.next;
        self.tx_out.send(ClientPacket::Command(seq, cmd)).map_err(|_| lang::tr("net.client.connection_host_closed").to_owned())?;
        Ok(seq)
    }

    //只有已排入发送通道的操作才显示预览。
    pub fn submit_input(&mut self, world: &mut GameWorld, cmd: PlayerCommand) {
        let preview = Preview::capture(world, &cmd);
        let seq = match self.send_command(cmd) {
            Ok(seq) => seq,
            Err(reason) => {
                self.last_error = Some(reason);
                self.disconnect();
                return;
            }
        };
        if let Some(preview) = preview {
            //同一队伍或同一居民连续改派时，只显示最后的目标，发给房主的命令仍按序处理。
            if let Preview::Mark(PlayerCommand::SetPartyOrder { party_idx, citizen_id, .. }) = &preview {
                self.inputs.pending.retain(|(_, old)| !matches!(old,
                    Preview::Mark(PlayerCommand::SetPartyOrder { party_idx: party, citizen_id: id, .. })
                    if id == citizen_id && (id.is_some() || party == party_idx)));
            }
            preview.show(world);
            self.inputs.pending.push_back((seq, preview));
        }
    }

    //地图工具可以继续接收下一次操作，先前的选区保留到对应回执到达。
    pub fn pending_marks(&self) -> impl Iterator<Item = &PlayerCommand> {
        self.inputs.pending.iter().filter_map(|(_, p)| match p { Preview::Mark(cmd) => Some(cmd), _ => None })
    }

    //先接收权威值，再在本帧所有网络包之后重放尚未确认的选择。
    pub(super) fn accept_input(&mut self, world: &mut GameWorld, receipt: InputReceipt) {
        while self.inputs.pending.front().is_some_and(|(seq, _)| *seq <= receipt.through) {
            self.inputs.pending.pop_front();
        }
        let owner = self.local_player_id;
        self.furniture_results.extend(receipt.placements);
        let town = world.town_mut(owner);
        town.work_enabled = receipt.town_work;
        town.town_alert = receipt.town_alert;
        town.auto_rescue = receipt.auto_rescue;
        world.paused = receipt.paused;
        world.time_scale = receipt.time_scale;
        for settings in receipt.residents {
            let Some(i) = self.citizen_index.get(settings.id) else { continue };
            let c = &mut world.citizens[i];
            if c.owner != owner { continue; }
            c.name = settings.name;
            c.work_orders = settings.work;
            c.working_for = settings.employer;
            c.party = settings.party;
            c.avoid_training = settings.avoid_training;
            c.avoid_taming = settings.avoid_taming;
            c.race = settings.race;
            c.outfit_style = settings.outfit;
        }
    }
}

impl Inputs {
    //过期回执或周期名册不能覆盖同一项的后续点击。
    pub(super) fn replay(&self, world: &mut GameWorld) {
        for (_, preview) in &self.pending { preview.show(world); }
    }
}

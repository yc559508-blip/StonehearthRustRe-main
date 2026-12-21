use glam::{IVec2, IVec3, Vec3};
use sh_sim::{GameWorld, PlayerCommand};

use super::{FARM, MapMarks, PASTURE, Paint, STOCK, TRAP, mining_preview};

impl MapMarks {
    //鼠标松开后保留半透明轮廓。正式区域及交互目标只从房主的地图更新产生。
    pub(crate) fn pending(&mut self, world: &GameWorld, cmd: &PlayerCommand, clip: Option<i32>) {
        use PlayerCommand::*;
        let (a, b, y, color) = match *cmd {
            CreateMiningRect { a, b, top_y, depth, is_tunnel } => {
                let min = IVec3::new(a[0].min(b[0]), top_y - depth + 1, a[1].min(b[1]));
                let max = IVec3::new(a[0].max(b[0]), top_y, a[1].max(b[1]));
                return mining_preview(self, min, max, clip, !is_tunnel, false);
            }
            SubtractMiningVolume { min, max } => {
                return mining_preview(self, min.into(), max.into(), clip, true, true);
            }
            SetPartyOrder { order_kind, target_pos, .. } => {
                let pos = Vec3::from_array(target_pos);
                let center = IVec2::new(pos.x.floor() as i32, pos.z.floor() as i32);
                let radius = IVec2::splat(match order_kind {
                    1 => world.defense_radius(), 2 => 3, 3 | 4 => 2, _ => return,
                });
                let color = if order_kind == 2 { [255, 96, 52] } else { [255, 212, 68] };
                self.ground(center - radius, center + radius, pos.y + 0.04, 15, Paint::new(color, 50, 230, 0.18));
                return;
            }
            CreateFarmRect { a, b, floor_y, .. } => (a, b, Some(floor_y), FARM),
            CreateStockpileRect { a, b, floor_y } => (a, b, Some(floor_y), STOCK),
            ForageRect { a, b, floor_y } => (a, b, Some(floor_y), [224, 224, 0]),
            CreatePastureRect { a, b } => (a, b, None, PASTURE),
            CreateTrappingRect { a, b } => (a, b, None, TRAP),
            MarkHarvestRect { a, b } | MarkHarvestSelection { a, b, .. } => (a, b, None, [0, 255, 0]),
            LootItemsRect { a, b } => (a, b, None, [255, 235, 0]),
            ClearItemsRect { a, b, floor_y, .. } => (a, b, Some(floor_y), [188, 52, 43]),
            CancelAllTasksRect { a, b } => (a, b, None, [180, 180, 180]),
            _ => return,
        };
        let (a, b) = (IVec2::from_array(a), IVec2::from_array(b));
        let Some(height) = y.or_else(|| world.terrain.surface_y(a.x, a.y).map(|h| h + 1)) else { return };
        if clip.is_none_or(|h| height <= h + 1) {
            self.ground(a.min(b), a.max(b), height as f32 + 0.004, 15, Paint::designation(color, 164));
        }
    }
}

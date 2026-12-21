use super::{RunningState, clamped_marquee_end};
use crate::map_marks::DragRuler;
use crate::ui::ToolMode;
use glam::{IVec2, IVec3};

//地图工具最终覆盖的体素区间，包含首尾格并保留拖动方向。
#[derive(Clone, Copy)]
pub(super) struct MapArea {
    pub min: IVec3,
    pub max: IVec3,
    pub start: IVec2,
    pub end: IVec2,
}

impl MapArea {
    //转换两轴的方向和读数，供屏幕上的量尺绘制。
    pub fn ruler(self, tool: ToolMode) -> DragRuler {
        DragRuler {
            start: self.start,
            end: self.end,
            height: (self.max.y + 1) as f32,
            min_side: if matches!(tool, ToolMode::ZoneTrapping | ToolMode::ZonePasture) {
                10
            } else {
                1
            },
            depth: (tool == ToolMode::MineCustom && self.max.y > self.min.y)
                .then_some(self.max.y - self.min.y + 1),
        }
    }
}

impl RunningState {
    //拖动中使用固定起点，悬停时显示单个刷印。
    pub(super) fn active_area(&self) -> Option<MapArea> {
        if matches!(self.tool, ToolMode::BuildPaint | ToolMode::BuildEraser | ToolMode::BuildRemove) { return None; }
        let (start, end, normal) = if let Some(cell) = self.drag_start_cell {
            (cell, self.drag_current_xz?, self.drag_start_normal)
        } else if self.tool.is_building_draft_tool() && self.ui_state.active_draft.base_ground_y.is_some() {
            let cell = super::draft_brush_cell(self)?;
            (cell, IVec2::new(cell.x, cell.z), IVec3::Y)
        } else {
            let hit = self.hover_hit?;
            if !matches!(self.tool, ToolMode::MineTunnel | ToolMode::MineCustom)
                && hit.normal != IVec3::Y
            {
                return None;
            }
            (hit.cell, IVec2::new(hit.cell.x, hit.cell.z), hit.normal)
        };
        let a = IVec2::new(start.x, start.z);
        let b = clamped_marquee_end(self, a, end);
        let b = match self.tool {
            ToolMode::Farm => self.world.farm_layout_endpoint(start + IVec3::Y, b,
                self.ui_state.farm_layout, self.ui_state.farm_rotated)?,
            ToolMode::Stockpile => self.world.stockpile_endpoint(start + IVec3::Y, b)?,
            _ => b,
        };
        let mut min = a.min(b);
        let mut max = a.max(b);
        let mut low = start.y;
        let mut high = start.y;
        if self.tool == ToolMode::MineTunnel {
            //与矿脉共用整层的高度。只有从对齐的层顶向下挖时才移除顶板。
            let rules = self.world.resources.construction_rules();
            let width = rules.mine_cell_width;
            let height = rules.mine_cell_height;
            let span = IVec2::splat(rules.mine_max_length / width - 1);
            let cell = a.div_euclid(IVec2::splat(width));
            let last = b.div_euclid(IVec2::splat(width)).clamp(cell - span, cell + span);
            min = cell.min(last) * width;
            max = cell.max(last) * width + IVec2::splat(width - 1);
            low = start.y.div_euclid(height) * height;
            high = low + height - 1;
            if normal.y == 0 || start.y != high { high -= 1; }
            //隧道的默认落点是整层顶面；Alt+滚轮按单格移动整层，避免只能四格一跳。
            low += self.mine_vertical_offset;
            high += self.mine_vertical_offset;
        } else if self.tool == ToolMode::MineCustom {
            let limit = self.world.resources.construction_rules().mine_max_length;
            let width = self.mine_brush_width.min(limit);
            let depth = self.ui_state.mine_custom_depth;
            high += if normal.y == 0 { (depth - 1) / 2 } else { 0 };
            high += self.mine_vertical_offset;
            low = high - depth + 1;
            for (axis, face) in [normal.x, normal.z].into_iter().enumerate() {
                let n = ((max[axis] - min[axis] + width) / width).min(limit / width) * width;
                let ascending = b[axis] >= a[axis];
                let offset = match face {
                    1 if ascending => width - 1,
                    -1 if !ascending => width - 1,
                    0 => width / 2,
                    _ => 0,
                };
                if ascending {
                    min[axis] = a[axis] - offset;
                    max[axis] = min[axis] + n - 1;
                } else {
                    max[axis] = a[axis] + if face == 0 { (width - 1) / 2 } else { offset };
                    min[axis] = max[axis] - n + 1;
                }
            }
        }
        if matches!(self.tool, ToolMode::MineTunnel | ToolMode::MineCustom) {
            let last = IVec2::new(
                self.world.terrain.size_x() - 2,
                self.world.terrain.size_z() - 2,
            );
            min = min.max(IVec2::ONE);
            max = max.min(last);
            low = low.max(1);
            high = high.min(self.world.terrain.size_y() - 2);
            if let Some(clip) = self.renderer.mining_cut.clip_height() {
                high = high.min(clip);
            }
            if min.cmpgt(max).any() || high < low {
                return None;
            }
        } else if matches!(self.tool, ToolMode::Stockpile | ToolMode::Farm) {
            //沿初始支撑面拖动，楼板和矿洞不借用地表高度。
            for z in min.y..=max.y {
                for x in min.x..=max.x {
                    let support = IVec3::new(x, start.y, z);
                    if !self.renderer.mining_cut.supports_zone_mark(support)
                        || self.renderer.building_cut.hidden(&self.world, support) { return None; }
                }
            }
        } else if matches!(
            self.tool,
            ToolMode::ZoneTrapping | ToolMode::ZonePasture
        ) {
            //这些分区落在真实地表。剖开后无法用同一选框点选隐藏的上层地面。
            let cut = &self.renderer.mining_cut;
            for z in min.y..=max.y {
                for x in min.x..=max.x {
                    if let Some(y) = self.world.terrain.surface_y(x, z)
                        && !cut.supports_zone_mark(IVec3::new(x, y, z))
                    {
                        return None;
                    }
                }
            }
        }
        //采集框只覆盖当前被点中的那层实体地面，越过崖沿的空白格不参与框选。
        if self.tool == ToolMode::Harvest {
            let plane = start.y;
            let mut lo = IVec2::MAX;
            let mut hi = IVec2::MIN;
            for z in min.y..=max.y {
                for x in min.x..=max.x {
                    if self.world.terrain.surface_y(x, z) == Some(plane) {
                        lo = lo.min(IVec2::new(x, z));
                        hi = hi.max(IVec2::new(x, z));
                    }
                }
            }
            if lo.cmpgt(hi).any() { return None; }
            min = lo;
            max = hi;
        }
        let forward = a.cmple(b);
        Some(MapArea {
            min: IVec3::new(min.x, low, min.y),
            max: IVec3::new(max.x, high, max.y),
            start: IVec2::select(forward, min, max),
            end: IVec2::select(forward, max, min),
        })
    }
}

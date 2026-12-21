use super::{RunningState, begin_left_action, finish_left_drag, pick_marquee_xz};
use crate::audio::SfxKind;
use crate::stress_bench::StressBenchPhase;
use crate::ui::{ScreenState, SelectedTarget, ToolMode};
use glam::{IVec2, IVec3, Vec2, Vec3};
use sh_assets::AssetDatabase;
use std::collections::HashSet;
use winit::event::{ElementState, MouseButton, MouseScrollDelta};
use crate::settings::hotkeys::{Hold, held};

//一次鼠标手势只由界面或地图中的一方接收。
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum PointerOwner {
    #[default]
    Ui,
    Map,
}

//同时按住的鼠标键沿用第一键的归属，直到最后一个键松开。
#[derive(Default)]
pub(super) struct PointerGesture {
    buttons: HashSet<MouseButton>,
    owner: PointerOwner,
    right_attack: Option<SelectedTarget>,
}

//模态窗口独占操作，普通面板只占用自己的屏幕区域。
impl RunningState {
    //判断局内是否允许操作地图。
    pub(super) fn world_input_enabled(&self) -> bool {
        self.screen == ScreenState::InGame
            && !self.ui_state.show_esc_menu
            && !self.ui_state.show_settings_panel
            && !self.ui_state.show_clock_popup
            && !self.ui_state.show_mods_panel
            && !self.ui_state.show_save_panel
            && !self.ui_state.show_mp_menu
            && self.ui_state.trade_target_player.is_none()
            && self.ui_state.quit_request.is_none()
            && self.ui_state.promotion_citizen_id.is_none()
            && self.ui_state.custom_build.expanded_drawer.is_none()
            && self.stress_bench.phase != StressBenchPhase::ReportOpen
            && !self.egui_ctx.memory(|m| m.top_modal_layer().is_some())
    }

    //右键菜单和普通弹出框在 egui 中分别存储。
    pub(super) fn popup_open(&self) -> bool {
        self.egui_ctx.is_context_menu_open() || self.egui_ctx.memory(|m| m.any_popup_open())
    }

    //在按下时决定归属，松开时仍交还给收到按下事件的一方。
    pub(super) fn button_owner(&mut self, button: MouseButton, edge: ElementState) -> Option<PointerOwner> {
        match edge {
            ElementState::Pressed => {
                if self.pointer_gesture.buttons.is_empty() {
                    self.pointer_gesture.owner = if self.pointer_in_world() { PointerOwner::Map } else { PointerOwner::Ui };
                }
                self.pointer_gesture.buttons.insert(button);
                if self.pointer_gesture.owner == PointerOwner::Map && matches!(button, MouseButton::Left | MouseButton::Right) {
                    self.egui_ctx.memory_mut(|m| m.stop_text_input());
                }
                Some(self.pointer_gesture.owner)
            }
            ElementState::Released => self.pointer_gesture.buttons.remove(&button).then_some(self.pointer_gesture.owner),
        }
    }

    //读取最后一次窗口事件记录的物理像素位置。
    pub(super) fn cursor_pixels(&self) -> Option<Vec2> {
        self.last_cursor.map(|(_, pos)| Vec2::new(pos.x as f32, pos.y as f32))
    }

    //按当前系统事件的鼠标位置检测界面，避免快速点选时沿用上一帧的位置。
    pub(super) fn pointer_in_world(&self) -> bool {
        let Some(cursor) = self.cursor_pixels() else {
            return false;
        };
        if self.walk.is_some() || !self.world_input_enabled()
            || (!self.pointer_gesture.buttons.is_empty() && self.pointer_gesture.owner == PointerOwner::Ui)
            || self.popup_open()
        {
            return false;
        }
        let points = cursor / egui_winit::pixels_per_point(&self.egui_ctx, &self.window);
        let pos = egui::pos2(points.x, points.y);
        self.world_input_rect.contains(pos)
            && self
                .egui_ctx
                .layer_id_at(pos)
                .is_none_or(|layer| layer == egui::LayerId::background())
    }

    //把当前窗口物理像素坐标投射到世界。
    pub(super) fn cursor_ray(&self) -> Option<(Vec3, Vec3)> {
        let size = &self.renderer.config;
        let viewport = Vec2::new(size.width as f32, size.height as f32);
        Some(self.camera.screen_ray(self.cursor_pixels()?, viewport))
    }

    //按住矿区移除键时从既有矿区减去体积。
    pub(super) fn subtracting_mine(&self) -> bool {
        matches!(self.tool, ToolMode::MineTunnel | ToolMode::MineCustom) && held(&self.keys_down, Hold::SubtractMine)
    }

    //悬停、按下与松开鼠标共用地形及建筑的遮挡规则。
    pub(super) fn pointer_terrain_hit(&self, origin: Vec3, dir: Vec3) -> Option<sh_sim::VoxelRayHit> {
        let subtract = self.subtracting_mine();
        let mining = matches!(self.tool, ToolMode::MineTunnel | ToolMode::MineCustom);
        self.world.terrain.raycast_visible(origin, dir, self.camera.far,
            |cell| self.renderer.mining_cut.hidden_for_pointer(cell, subtract)
                || mining && self.world.terrain.get(cell.x, cell.y, cell.z).is_water(),
            |cell| self.renderer.building_cut.hidden(&self.world, cell))
    }

    //丢弃尚未提交的框选。
    pub(super) fn clear_marquee(&mut self) {
        self.drag_start_cell = None;
        self.drag_current_xz = None;
        self.paint_cells.clear();
        self.last_paint_cell = None;
        self.draft_drag = None;
        self.furniture_drag = None;
        if self.ui_state.draft_preview.take().is_some() {
            self.ui_state.active_draft.mesh_dirty = true;
        }
    }

    //指针离窗时撤销地图拖动，界面拖动仍由原控件接收松开事件。
    pub(super) fn pointer_left_window(&mut self) {
        self.last_cursor = None;
        self.hover_hit = None;
        if self.pointer_gesture.owner == PointerOwner::Map {
            self.pointer_gesture = PointerGesture::default();
            self.right_dragging = false;
            self.middle_dragging = false;
            self.clear_marquee();
        }
    }

    //切换窗口或打开模态界面时终止地图手势和按键。
    pub(super) fn reset_world_input(&mut self) {
        self.keys_down.clear();
        self.right_dragging = false;
        self.middle_dragging = false;
        self.clear_marquee();
        self.hover_hit = None;
        self.camera.stop_keyboard_motion();
    }

    //当前窗口的拖动阈值以逻辑像素计。
    pub(super) fn drag_threshold(&self) -> f32 {
        5.0 * self.window.scale_factor() as f32
    }

    //地图上的滚轮控制镜头或矿刷，列表上的滚轮交给界面。
    pub(super) fn scroll_world(&mut self, delta: MouseScrollDelta) {
        let scroll = match delta {
            MouseScrollDelta::LineDelta(_, y) => y,
            MouseScrollDelta::PixelDelta(pos) => pos.y as f32 * 0.02,
        };
        if matches!(self.tool, ToolMode::MineTunnel | ToolMode::MineCustom)
            && scroll != 0.0
            && held(&self.keys_down, Hold::MineDepth)
        {
            let step = scroll.signum() as i32;
            if self.tool == ToolMode::MineCustom && held(&self.keys_down, Hold::MineWidth) {
                self.ui_state.mine_custom_depth = (self.ui_state.mine_custom_depth + step).clamp(1, 8);
            } else {
                self.mine_vertical_offset = (self.mine_vertical_offset + step).clamp(-128, 128);
            }
        } else if self.tool == ToolMode::MineCustom && scroll != 0.0 && held(&self.keys_down, Hold::MineWidth) {
            let step = scroll.signum() as i32;
            self.mine_brush_width = (self.mine_brush_width + step).clamp(1, 8);
        } else {
            self.camera.zoom(scroll);
        }
    }

    //右键越过阈值后旋转，按住平移键或中键时移动视野。
    pub(super) fn camera_mouse_motion(&mut self, dx: f32, dy: f32) {
        if self.walk.is_some() {
            self.walk_mouse(dx, dy);
            return;
        }
        if !self.world_input_enabled() || self.popup_open() || self.last_cursor.is_none() {
            return;
        }
        if self.right_dragging {
            self.right_drag_dist += dx.hypot(dy);
            if self.right_drag_dist >= self.drag_threshold() {
                self.camera.rotate_mouse(dx, dy);
            }
        } else if self.middle_dragging || (held(&self.keys_down, Hold::Drag) && self.pointer_in_world()) {
            self.camera.pan_mouse(dx, dy);
        }
    }

    //在绘制和鼠标释放时使用相同的射线、起点水平面和拖动阈值。
    pub(super) fn update_world_pointer(&mut self) {
        if !self.pointer_in_world()
            || self.right_dragging
            || self.middle_dragging
            || held(&self.keys_down, Hold::Drag)
        {
            self.hover_hit = None;
            self.drag_current_xz = None;
            self.furniture_drag = None;
            return;
        }
        let Some((origin, dir)) = self.cursor_ray() else {
            return;
        };
        self.hover_hit = self.pointer_terrain_hit(origin, dir);
        if let Some(start) = self.drag_start_cell {
            if self.tool == ToolMode::BuildRemove { return; }
            if matches!(self.tool, ToolMode::BuildPaint | ToolMode::BuildEraser) {
                if self.tool == ToolMode::BuildPaint
                    && let Some(cell) = self.draft_cell(origin, dir)
                {
                    self.add_paint_cell(cell);
                }
                self.drag_current_xz = Some(IVec2::new(start.x, start.z));
                return;
            }
            self.drag_current_xz = if self
                .cursor_pixels()
                .is_some_and(|p| p.distance(self.drag_start_cursor) < self.drag_threshold())
            {
                Some(IVec2::new(start.x, start.z))
            } else {
                pick_marquee_xz(&self.world, origin, dir, (start.y + 1) as f32)
            };
        }
    }

    //按下时确定手势归属，释放到面板、窗口外或无效位置时撤销框选。
    pub(super) fn game_mouse_button(&mut self, assets: &AssetDatabase, button: MouseButton, edge: ElementState) {
        let in_world = self.pointer_in_world();
        match (button, edge) {
            (MouseButton::Right, ElementState::Pressed) if in_world => {
                self.clear_marquee();
                if self.tool == ToolMode::PlaceFurniture || (self.tool == ToolMode::Select && self.ui_state.show_furniture_panel) {
                    self.update_world_pointer();
                    self.begin_furniture_drag(assets);
                    return;
                }
                //按下时记住正在瞄准的敌人，松开时再区分点选和旋转镜头。
                self.pointer_gesture.right_attack = if self.combat_selection().is_some() {
                    self.update_world_pointer();
                    self.cursor_ray().and_then(|(origin, dir)| self.aim_attack(assets, origin, dir))
                } else { None };
                self.right_dragging = true;
                self.right_drag_dist = 0.0;
            }
            (MouseButton::Right, ElementState::Released) => {
                if self.furniture_drag.is_some() {
                    self.update_world_pointer();
                    self.update_furniture_drag(assets);
                    self.finish_furniture_drag();
                    return;
                }
                let was_down = std::mem::take(&mut self.right_dragging);
                let click = self.right_drag_dist < self.drag_threshold();
                if !was_down || !in_world || !click {
                    return;
                }
                if self.ui_state.mod_picker.take().is_some() { return; }
                if self.ui_state.storage_links.take().is_some() {
                    self.audio.play_ui(SfxKind::UiCancel);
                    return;
                }
                if self.tool != ToolMode::Select && self.tool != ToolMode::PlaceCampBanner {
                    self.cancel_map_tool();
                } else if let Some((party, citizen)) = self.combat_selection() {
                    let enemy = self.pointer_gesture.right_attack.take();
                    let mode = if enemy.is_some() { ToolMode::PartyAttack } else { ToolMode::PartyMove };
                    self.update_world_pointer();
                    self.issue_order(party, citizen, mode, enemy);
                } else if let Some(SelectedTarget::Citizen(id)) = self.selected
                    && self.world.citizens.iter().any(|c| c.id == id && c.owner == self.world.viewer) {
                    self.update_world_pointer();
                    if let Some(hit) = self.hover_hit
                        && self.world.command_move_citizen(id, hit.cell + IVec3::Y)
                    {
                        self.audio.play_ui(SfxKind::UiConfirm);
                    }
                }
            }
            (MouseButton::Middle, ElementState::Pressed) if in_world => {
                self.clear_marquee();
                self.middle_dragging = true;
            }
            (MouseButton::Middle, ElementState::Released) => self.middle_dragging = false,
            (MouseButton::Left, ElementState::Pressed)
                if in_world
                    && self.furniture_drag.is_none()
                    && !self.right_dragging
                    && !self.middle_dragging
                    && !held(&self.keys_down, Hold::Drag) =>
            {
                if !self.draft_drag.as_ref().is_some_and(|d| d.waiting_for_end) {
                    begin_left_action(self, assets);
                }
            }
            (MouseButton::Left, ElementState::Released) if self.drag_start_cell.is_some() => {
                self.update_world_pointer();
                if self.tool == ToolMode::BuildRemove {
                    if in_world { self.finish_removal(assets); } else { self.clear_marquee(); }
                } else if self.tool == ToolMode::BuildStairs && in_world {
                    self.place_stair(assets);
                } else if self.draft_drag.is_some() {
                    self.finish_draft_drag(assets);
                } else if self.drag_current_xz.is_some() {
                    finish_left_drag(self, assets);
                } else {
                    self.clear_marquee();
                }
            }
            _ => {}
        }
    }

    //区分水平平移、水平旋转和俯仰的组合键。
    pub(super) fn update_camera_input(&mut self, dt: f32) {
        if !self.world_input_enabled() {
            self.reset_world_input();
            return;
        }
        if self.egui_ctx.wants_keyboard_input() || self.popup_open() {
            self.keys_down.clear();
            self.camera.stop_keyboard_motion();
            return;
        }
        let axis = |a, b| (i8::from(held(&self.keys_down, a)) - i8::from(held(&self.keys_down, b))) as f32;
        self.camera.pan_keyboard(axis(Hold::Forward, Hold::Back), axis(Hold::Right, Hold::Left), dt);
        self.camera.rotate_keyboard(axis(Hold::TurnRight, Hold::TurnLeft), axis(Hold::LookUp, Hold::LookDown), dt);
    }
}

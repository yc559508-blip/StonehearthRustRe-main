use sh_assets::i18n as lang;
use super::RunningState;
use crate::audio::SfxKind;
use crate::settings::hotkeys::{BUILD, CAMERA, GLOBAL, MAP, SYSTEM, TIME, BuildKey, Command, Hold, combination};
use crate::stress_bench::StressBenchPhase;
use crate::ui::{ManagementPanel, ScreenState, StartSubMenu, ToolMode, UiState};
use sh_assets::AssetDatabase;
use winit::keyboard::KeyCode;

//键盘、菜单与鼠标使用同一套工具和播放状态。
impl RunningState {
    //文本编辑和下拉框优先使用 Esc，其余局内退回操作只交给一层处理。
    pub(super) fn handles_escape(&self) -> bool {
        if self.screen != ScreenState::InGame
            || self.popup_open()
            || self.ui_state.show_save_panel
            || self.ui_state.show_mp_menu
            || self.ui_state.trade_target_player.is_some()
            || self.egui_ctx.memory(|m| m.top_modal_layer().is_some())
        {
            return false;
        }
        let focused = self.egui_ctx.memory(|m| m.focused());
        !focused.is_some_and(|id| egui::TextEdit::load_state(&self.egui_ctx, id).is_some())
    }

    //按工具、面板、选择、系统菜单的层次退回。
    pub(super) fn dismiss_top_layer(&mut self) {
        if self.ui_state.mod_picker.take().is_some() { return; }
        if self.draft_drag.is_some() {
            self.clear_marquee();
            self.audio.play_ui(SfxKind::UiCancel);
            return;
        }
        let ui = &mut self.ui_state;
        let sound = if self.stress_bench.phase == StressBenchPhase::ReportOpen {
            self.stress_bench.phase = StressBenchPhase::FreeRoam;
            self.world.paused = false;
            SfxKind::UiMenuClose
        } else if ui.quit_request.take().is_some() {
            ui.quit_saving = false;
            SfxKind::UiMenuClose
        } else if ui.show_mods_panel {
            ui.show_mods_panel = false;
            ui.mod_draft_config = None;
            ui.mod_reload_error = None;
            SfxKind::UiMenuClose
        } else if ui.show_profiler {
            ui.show_profiler = false;
            SfxKind::UiMenuClose
        } else if ui.show_dev_log {
            ui.show_dev_log = false;
            SfxKind::UiMenuClose
        } else if ui.mod_panel_open {
            ui.mod_panel_open = false;
            SfxKind::UiMenuClose
        } else if ui.show_dev_actions {
            ui.show_dev_actions = false;
            SfxKind::UiMenuClose
        } else if ui.show_dev_inspector {
            ui.show_dev_inspector = false;
            SfxKind::UiMenuClose
        } else if ui.show_clock_popup {
            ui.show_clock_popup = false;
            SfxKind::UiMenuClose
        } else if ui.show_settings_panel {
            ui.show_settings_panel = false;
            ui.settings_draft = None;
            sh_assets::i18n::set_language(&self.settings.language);
            self.audio.apply_settings(&self.settings);
            SfxKind::UiMenuClose
        } else if ui.show_esc_menu {
            ui.show_esc_menu = false;
            SfxKind::UiMenuClose
        } else if ui.bed_picker_open_for.take().is_some() {
            SfxKind::UiMenuClose
        } else if ui.storage_links.take().is_some() {
            SfxKind::UiCancel
        } else if ui.promotion_citizen_id.take().is_some() {
            ui.promotion_stamp_anim = None;
            SfxKind::BulletinPageDown
        } else if ui.character_sheet_citizen_id.take().is_some() || ui.show_crop_palette_for.take().is_some() {
            SfxKind::UiMenuClose
        } else if let Some(drawer) = ui.custom_build.expanded_drawer.take() {
            drawer.sound()
        } else if self.tool != ToolMode::Select && self.tool != ToolMode::PlaceCampBanner {
            self.cancel_map_tool();
            return;
        } else if ui.show_build_panel && let Some(drawer) = ui.custom_build.drawers.pop() {
            drawer.sound()
        } else if ui.open_submenu.take().is_some() || close_front_window(&self.egui_ctx, ui) {
            SfxKind::UiMenuClose
        } else if ui.show_build_panel {
            ui.show_build_panel = false;
            SfxKind::UiMenuClose
        } else if self.selected.take().is_some() {
            SfxKind::UiClick
        } else {
            ui.show_esc_menu = true;
            self.reset_world_input();
            SfxKind::UiMenuOpen
        };
        self.audio.play_ui(sound);
    }

    //吸管是临时工具，取消时回到取色前的操作。
    pub(super) fn cancel_map_tool(&mut self) {
        self.clear_marquee();
        if matches!(self.tool, ToolMode::MineTunnel | ToolMode::MineCustom) {
            self.mine_vertical_offset = 0;
        }
        if self.tool.is_building_draft_tool() && self.tool != ToolMode::BuildEyedropper {
            self.ui_state.custom_build.close_drawer(crate::ui_build::BuildDrawer::Materials);
        }
        if self.tool == ToolMode::PlaceFurniture {
            self.ui_state.selected_furniture_source = None;
            self.ui_state.placement_notice = None;
        }
        self.tool = if self.tool == ToolMode::BuildEyedropper {
            self.ui_state.custom_build.before_eyedropper
        } else { ToolMode::Select };
        self.ui_state.open_submenu = None;
        self.audio.play_ui(SfxKind::UiCancel);
    }

    //暂停不改变倍率，任一正数档位会恢复模拟。
    pub(super) fn set_playback_speed(&mut self, speed: f32) {
        let was_paused = self.world.paused;
        let paused = speed == 0.0;
        let next_scale = if paused { self.world.time_scale } else { speed };
        super::dispatch_player_command(
            self,
            sh_sim::PlayerCommand::SetGameSpeed {
                paused,
                time_scale: next_scale,
            },
        );
        if paused {
            if !was_paused {
                self.audio.play_ui(SfxKind::UiPause);
            }
        } else {
            self.audio.play_ui(if was_paused {
                SfxKind::UiResume
            } else {
                SfxKind::UiClick
            });
        }
    }

    //通过快捷键或工具栏切换同一个城镇警戒状态（警戒音效由模拟事件统一播报，避免双响）。
    pub(super) fn toggle_town_alert(&mut self) {
        super::dispatch_player_command(self, sh_sim::PlayerCommand::ToggleTownAlert);
    }

    //快捷键的菜单状态、地图工具和声音与工具栏一致。
    fn command_menu(&mut self, menu: StartSubMenu) {
        self.clear_marquee();
        let opened = self.ui_state.toggle_command_menu(menu, &mut self.tool);
        if opened {
            self.world_input_rect = egui::Rect::NOTHING;
        }
        let sfx = match (menu, opened) {
            (StartSubMenu::Bulletins, true) => SfxKind::BulletinPopup,
            (StartSubMenu::Bulletins, false) => SfxKind::BulletinPageUp,
            (StartSubMenu::Fight, true) => SfxKind::DefendOpen,
            (StartSubMenu::Fight, false) => SfxKind::DefendClose,
            (_, true) => SfxKind::UiMenuOpen,
            (_, false) => SfxKind::UiMenuClose,
        };
        self.audio.play_ui(sfx);
    }

    //打开管理面板时结束正在绘制的选区。
    fn management_panel(&mut self, panel: ManagementPanel) {
        self.clear_marquee();
        let opened = self.ui_state.toggle_management(panel, &mut self.tool);
        if opened {
            self.world_input_rect = egui::Rect::NOTHING;
        }
        self.audio.play_ui(if opened {
            SfxKind::UiMenuOpen
        } else {
            SfxKind::UiMenuClose
        });
    }

    //从键盘选取地图指令。
    fn map_tool(&mut self, mode: ToolMode) {
        self.clear_marquee();
        if !matches!(mode, ToolMode::MineTunnel | ToolMode::MineCustom) {
            self.mine_vertical_offset = 0;
        }
        self.ui_state.activate_tool(&mut self.tool, mode);
        self.audio.play_ui(SfxKind::UiSubmenuSelect);
    }

    //摆放时先处理物理旋转键，防止同一次按键在搜索框里留下标点。
    fn rotation_shortcut(&mut self, combo: &str, repeat: bool, assets: &AssetDatabase) -> bool {
        let prop = match (self.tool, self.selected) {
            (ToolMode::Select, Some(crate::ui::SelectedTarget::CampProp(id))) if !self.ui_state.designing(self.tool) => Some(id),
            _ => None,
        };
        let active = match self.tool {
            ToolMode::PlaceFurniture | ToolMode::MoveFurniture(_) | ToolMode::MovePlant(_)
            | ToolMode::PlaceCampBanner | ToolMode::MoveCampProp(_) | ToolMode::PlaceTemplate
            | ToolMode::BuildPortal | ToolMode::BuildFixture | ToolMode::BuildStairs => true,
            ToolMode::Select => prop.is_some() || self.ui_state.editing_draft(self.tool, self.selected)
                && self.ui_state.active_draft.selection_count() > 0,
            _ => false,
        };
        if !active || !self.world_input_enabled() { return false; }
        let Some(step) = BUILD.iter().find_map(|&row| match row.3 {
            Command::Designer(BuildKey::Rotate(step)) if self.settings.matches_key(row, combo) => Some(step),
            _ => None,
        }) else { return false };
        if let Some(id) = self.egui_ctx.memory(|m| m.focused()) {
            let search = id == crate::ui_build::placement_search_id()
                || self.ui_state.custom_build.drawers.iter().any(|&drawer| {
                    drawer != crate::ui_build::BuildDrawer::Costs && id == crate::ui_build_designer::search::id(drawer)
                });
            if !search { return false; }
            self.egui_ctx.memory_mut(|m| m.surrender_focus(id));
        }
        if !repeat {
            if let Some(id) = prop { self.rotate_camp_prop(id, step); }
            else { self.rotate_building(step, assets); }
        }
        true
    }

    //同一组合键在不同工具下可以有不同含义，当前显示的参数栏优先。
    fn designer_shortcut(&mut self, combo: &str) -> bool {
        if self.ui_state.designing(self.tool) {
            let mut best = None;
            for &row in BUILD {
                if !self.settings.matches_key(row, combo) { continue; }
                let Command::Designer(key) = row.3 else { continue };
                let draft = &self.ui_state.active_draft;
                let editing = self.ui_state.editing_draft(self.tool, self.selected);
                let selection = editing && self.tool == ToolMode::Select;
                let priority = match key {
                    BuildKey::Undo | BuildKey::Redo if !editing => continue,
                    BuildKey::DeleteFixture if !selection || draft.selected_fixtures.is_empty() => continue,
                    BuildKey::Search if self.ui_state.custom_build.drawers.is_empty() => continue,
                    BuildKey::Rotate(_) => continue,
                    BuildKey::Foundation(_) => {
                        if self.tool != ToolMode::PlaceTemplate
                            || !self.template_preview.as_ref().is_some_and(|p| p.has_foundation()) { continue; }
                        2
                    }
                    BuildKey::Slope(_) | BuildKey::DropWalls => {
                        if self.tool != ToolMode::BuildRoof && !(selection && draft.selected_roof().is_some()) { continue; }
                        2
                    }
                    BuildKey::Blocks(_) | BuildKey::CycleWall => {
                        if self.tool != ToolMode::BuildBlocks && !(selection && draft.selected_blocks().is_some()) { continue; }
                        2
                    }
                    BuildKey::Remove if self.tool != ToolMode::BuildRemove && (!editing || draft.is_empty()) => continue,
                    BuildKey::Level(_) if !editing => continue,
                    _ => 1,
                };
                if best.is_none_or(|(rank, _)| priority > rank) { best = Some((priority, key)); }
            }
            if let Some((_, key)) = best {
                match key {
                    BuildKey::Undo | BuildKey::Redo => {
                        let draft = &mut self.ui_state.active_draft;
                        let changed = if key == BuildKey::Undo { draft.undo() } else { draft.redo() };
                        if changed { self.audio.play_ui(SfxKind::BuildHistory); }
                    }
                    BuildKey::DeleteFixture => {
                        self.clear_marquee();
                        let draft = &mut self.ui_state.active_draft;
                        let result = if draft.mixed_fixture_selection() {
                            Err(lang::tr("client.app.could_close_temporary_folder_s"))
                        } else {
                            draft.remove_selected_fixtures(&self.world.resources).map(|_| SfxKind::BuildErase)
                        };
                        match result {
                            Ok(sound) => self.audio.play_ui(sound),
                            Err(reason) => {
                                draft.feedback = Some(reason.into());
                                self.audio.play_ui(SfxKind::BuildError);
                            }
                        }
                    }
                    BuildKey::Foundation(sunk) => {
                        self.ui_state.template_sunk = Some(sunk);
                        self.audio.play_ui(SfxKind::BuildRotate);
                    }
                    _ => {
                        if !matches!(key, BuildKey::Fixtures(_) | BuildKey::Templates) { self.clear_marquee(); }
                        self.ui_state.custom_build.shortcut = Some(key);
                    }
                }
                return true;
            }
        }
        false
    }

    //系统指令优先处理，输入文字和录制按键时不抢占焦点。
    pub(super) fn system_shortcut(&mut self, code: KeyCode, repeat: bool, assets: &AssetDatabase) -> bool {
        if self.ui_state.show_settings_panel || self.popup_open() { return false; }
        let combo = combination(code, self.modifiers);
        if self.rotation_shortcut(&combo, repeat, assets) { return true; }
        if self.ui_state.show_furniture_panel && self.world_input_enabled()
            && BUILD.iter().any(|&r| r.3 == Command::Designer(BuildKey::Search) && self.settings.matches_key(r, &combo)) {
            let id = crate::ui_build::placement_search_id();
            if self.egui_ctx.memory(|m| m.focused().is_none_or(|f| f == id)) {
                if !repeat { crate::ui_build_templates::focus_search(&self.egui_ctx, id, &self.ui_state.furniture_search); }
                return true;
            }
        }
        if self.ui_state.custom_build.expanded_drawer.is_some() && self.ui_state.build_confirmation.is_none()
            && !self.egui_ctx.wants_keyboard_input()
            && BUILD.iter().any(|&r| r.3 == Command::Designer(BuildKey::Search) && self.settings.matches_key(r, &combo)) {
            if !repeat { self.ui_state.custom_build.shortcut = Some(BuildKey::Search); }
            return true;
        }
        let Some(row) = SYSTEM.iter().find(|&&r| self.settings.matches_key(r, &combo)) else { return false; };
        if row.3 == Command::Back {
            //先退出搜索，保留筛选结果和手中的家具，不把同一次退回传给摆放工具。
            let id = crate::ui_build::placement_search_id();
            if self.ui_state.show_furniture_panel && self.egui_ctx.memory(|m| m.has_focus(id)) {
                self.egui_ctx.memory_mut(|m| m.surrender_focus(id));
                return true;
            }
            if !self.handles_escape() { return false; }
            if !repeat { self.dismiss_top_layer(); }
            return true;
        }
        if self.egui_ctx.wants_keyboard_input() || self.egui_ctx.memory(|m| m.top_modal_layer().is_some()) { return false; }
        if repeat { return true; }
        let open = match row.3 {
            Command::Profiler => {
                self.ui_state.show_profiler = !self.ui_state.show_profiler;
                self.ui_state.show_profiler
            }
            Command::Log => {
                self.ui_state.show_dev_log = !self.ui_state.show_dev_log;
                self.ui_state.show_dev_log
            }
            Command::Developer => {
                self.settings.dev_mode = self.ui_state.dev_toolbar_hidden || !self.settings.dev_mode;
                self.ui_state.dev_toolbar_hidden = false;
                self.settings.save(&self.project_root);
                self.settings.dev_mode
            }
            _ => unreachable!(),
        };
        self.audio.play_ui(if open { SfxKind::UiMenuOpen } else { SfxKind::UiMenuClose });
        true
    }

    //场景限定的指令只在对应目标有效时占用按键。
    fn target_shortcut(&mut self, combo: &str) -> bool {
        let matches = |command| MAP.iter().any(|&r| r.3 == command && self.settings.matches_key(r, combo));
        if let Some(picker) = &mut self.ui_state.mod_picker {
            if matches(Command::PickerUndo) { picker.undo(); return true; }
            if matches(Command::PickerFinish) {
                if picker.can_finish() {
                    let cmd = self.ui_state.mod_picker.take().unwrap().finish();
                    super::dispatch_player_command(self, cmd);
                }
                return true;
            }
        }
        if self.tool != ToolMode::Select { return false; }
        let owner = self.world.viewer;
        match self.selected {
            Some(crate::ui::SelectedTarget::Mount(id)) if id == owner
                && crate::settings::hotkeys::WALKING.iter()
                    .any(|&r| r.3 == Command::Interact && self.settings.matches_key(r, combo)) => {
                self.enter_saddle();
                return true;
            }
            Some(crate::ui::SelectedTarget::Citizen(id)) if matches(Command::PackGolem)
                && self.world.citizens.iter().any(|c| c.id == id && c.owner == owner && c.golem.is_some()) => {
                super::dispatch_player_command(self, sh_sim::PlayerCommand::UndeployGolem { citizen_id: id });
                self.selected = None;
            }
            Some(crate::ui::SelectedTarget::HarvestNode(id)) if matches(Command::ClearNode)
                && self.world.harvest_node(id).is_some_and(|n| n.can_clear(owner) && !n.clear_permanently && !n.uproot) => {
                super::dispatch_player_command(self, sh_sim::PlayerCommand::ClearHarvestNode { node_id: id });
            }
            _ => return false,
        }
        self.audio.play_ui(SfxKind::UiSmallClick);
        true
    }

    //地图动作只响应一次按下，镜头和鼠标修饰键持续到对应物理键松开。
    pub(super) fn press_game_key(&mut self, code: KeyCode, consumed: bool) {
        if (consumed && code != KeyCode::Tab) || !self.world_input_enabled() || self.popup_open()
            || self.egui_ctx.wants_keyboard_input() { return; }
        let combo = combination(code, self.modifiers);
        if self.designer_shortcut(&combo) || self.target_shortcut(&combo) { return; }
        let placing = self.tool == ToolMode::PlaceCampBanner;
        let row = GLOBAL.iter().chain(TIME).chain(CAMERA).chain(MAP).find(|&&r| {
            !matches!(r.3, Command::Held(_) | Command::PickerUndo | Command::PickerFinish | Command::PackGolem | Command::ClearNode)
                && (!placing || matches!(r.3, Command::Center | Command::Zoom(_) | Command::Chat))
                && self.settings.matches_key(r, &combo)
        });
        let Some(row) = row else {
            let actions = self.settings.held_actions(code, self.modifiers, false);
            if actions.contains(&Hold::Drag) {
                if !self.pointer_in_world() { return; }
                self.clear_marquee();
            }
            self.keys_down.insert(code, actions);
            return;
        };
        match row.3 {
            Command::Panel(ManagementPanel::Party(party)) => {
                if self.ui_state.mod_picker.is_some() || self.ui_state.editing_draft(self.tool, self.selected) { return; }
                self.map_tool(ToolMode::Select);
                self.ui_state.selected_party_idx = party;
                self.ui_state.ordering_citizen = None;
                self.selected = Some(crate::ui::SelectedTarget::Party(party));
            }
            Command::Panel(panel) => self.management_panel(panel),
            Command::Map(mode) => {
                let job = match mode {
                    ToolMode::Farm => Some(sh_sim::JobId::Farmer),
                    ToolMode::ZoneTrapping => Some(sh_sim::JobId::Trapper),
                    ToolMode::ZonePasture => Some(sh_sim::JobId::Shepherd),
                    ToolMode::Forage if self.world.resources.activities.gathering.is_none() => return,
                    _ => None,
                };
                if !self.ui_state.dev_god_mode && job.is_some_and(|job| self.world.job_staff_stats(self.world.viewer, job).0 == 0) { return; }
                self.map_tool(mode);
            }
            Command::Menu(menu) => self.command_menu(menu),
            Command::Alert => self.toggle_town_alert(),
            Command::Walk => self.enter_walk(),
            Command::Speed(speed) => self.set_playback_speed(f32::from(speed)),
            Command::BuildingView => self.ui_state.vision.cycle_buildings(),
            Command::Underground => self.ui_state.vision.toggle_underground(None),
            Command::Slice => self.ui_state.vision.toggle_slice(self.world.terrain.size_y()),
            Command::Center => self.camera.reset(self.world.camp_center),
            Command::Zoom(step) => self.camera.zoom(f32::from(step)),
            Command::Height(up, fine) => {
                if !fine && self.tool == ToolMode::MineCustom {
                    let step = if up { 1 } else { -1 };
                    self.ui_state.mine_custom_depth = (self.ui_state.mine_custom_depth + step).clamp(1, 8);
                } else {
                    self.ui_state.vision.change_height(up, fine, self.world.terrain.size_y());
                }
                self.audio.play_ui(SfxKind::UiSmallClick);
            }
            Command::Chat => {
                if self.world.players.len() > 1 || self.host_server.is_some() || self.remote_client.is_some() {
                    self.ui_state.show_chat_window = !self.ui_state.show_chat_window;
                    self.audio.play_ui(SfxKind::UiClick);
                }
            }
            _ => unreachable!(),
        }
    }
}
//叠放的管理窗口按画面前后顺序响应 Esc，聊天框保留自己的输入焦点。
fn close_front_window(ctx: &egui::Context, state: &mut UiState) -> bool {
    let top = ctx.memory(|m| m.layer_ids()
        .filter(|layer| layer.order == egui::Order::Middle && m.areas().visible_last_frame(layer))
        .last());
    let Some(layer) = top else { return false };
    for (id, open) in [
        ("stonehearth_team_workshop", &mut state.show_workshop_panel),
        ("stonehearth_citizens_manager", &mut state.show_citizens_panel),
        ("stonehearth_town_overview", &mut state.show_town_panel),
        ("sh_compendium", &mut state.compendium.open),
        ("stonehearth_reembark", &mut state.crew_picker.open),
        ("stonehearth_furniture_catalog", &mut state.show_furniture_panel),
        ("sh_party_editor", &mut state.show_party_editor),
        ("sh_dev_log_window", &mut state.show_dev_log),
        ("sh_profiler", &mut state.show_profiler),
        ("sh_dev_actions_palette", &mut state.show_dev_actions),
        ("sh_dev_inspector", &mut state.show_dev_inspector),
        ("sh_native_panel", &mut state.mod_panel_open),
        ("sh_immigration_dialog", &mut state.show_immigration_dialog),
        ("sh_city_tier_dialog", &mut state.show_city_tier_dialog),
    ] {
        if layer.id == egui::Id::new(id) {
            return std::mem::take(open);
        }
    }
    if layer.id == egui::Id::new("sh_shop_dialog") {
        return state.active_shop_trader_id.take().is_some();
    }
    if layer.id == egui::Id::new("sh_generic_bulletin_dialog") || layer.id == egui::Id::new("sh_rpg_story_dialog") {
        return state.active_bulletin_id.take().is_some();
    }
    if layer.id == egui::Id::new("sh_active_quest_dialog") {
        return state.active_quest_id.take().is_some();
    }
    if layer.id == egui::Id::new("sh_city_tier_success") {
        return state.town_tier_success_tier.take().is_some();
    }
    false
}
